#!/usr/bin/env python3
"""Private loopback OpenSSH experiment with optional userspace link shaping.

No system sshd, firewall, traffic-control, user keys, or passwords are modified.
The proxy models propagation and byte service; it does not emulate end-to-end
TCP congestion/loss. All keys, daemons and scratch files are temporary.
"""
import argparse
import asyncio
import contextlib
import getpass
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


async def shaped_pipe(reader, writer, latency, rate, stats, policy=None):
    # Separate intake/scheduled delivery preserves pipelining: sleeping once
    # per read in a single loop would accidentally serialize propagation delay.
    queue = asyncio.Queue(maxsize=64)
    loop = asyncio.get_running_loop()

    async def intake():
        finish = loop.time()
        while data := await reader.read(65536):
            delay, speed = policy(len(data)) if policy else (latency, rate)
            finish = max(finish, loop.time()) + len(data) / speed
            await queue.put((finish + delay, data))
            stats["bytes"] += len(data)
            stats["peak_queued_chunks"] = max(stats["peak_queued_chunks"], queue.qsize())
        await queue.put(None)

    async def deliver():
        while True:
            item = await queue.get()
            if item is None:
                with contextlib.suppress(OSError, AttributeError):
                    writer.write_eof()
                return
            due, data = item
            await asyncio.sleep(max(0.0, due - loop.time()))
            writer.write(data)
            await writer.drain()

    tasks = [asyncio.create_task(intake()), asyncio.create_task(deliver())]
    try:
        await asyncio.gather(*tasks)
    finally:
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)


async def run(args):
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    executable = args.executable.resolve()
    manifest = {"kind": "private_loopback_openssh", "binary_sha256": hashlib.sha256(executable.read_bytes()).hexdigest(), "scenarios": []}
    with tempfile.TemporaryDirectory(prefix="xsftp-parameter-lab-") as temporary:
        root = Path(temporary)
        for name in ("host", "client"):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(root / name)], check=True)
        fingerprint = subprocess.check_output(["ssh-keygen", "-lf", str(root / "host.pub"), "-E", "sha256"], text=True).split()[1]
        port = free_port()
        config = root / "sshd_config"
        config.write_text(f"""Port {port}
ListenAddress 127.0.0.1
HostKey {root}/host
PidFile {root}/pid
AuthorizedKeysFile {root}/client.pub
StrictModes no
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
PermitRootLogin no
AllowUsers {getpass.getuser()}
Subsystem sftp internal-sftp
LogLevel ERROR
""")
        with open(output / "sshd.log", "w") as log:
            daemon = subprocess.Popen([shutil.which("sshd") or "/usr/sbin/sshd", "-D", "-e", "-f", str(config)], stdout=log, stderr=log)
            try:
                for _ in range(50):
                    if daemon.poll() is not None:
                        raise RuntimeError("private sshd failed")
                    try:
                        with socket.create_connection(("127.0.0.1", port), timeout=0.1):
                            break
                    except OSError:
                        await asyncio.sleep(0.1)
                for label, rtt, rate, mib in [
                    ("openssh_loopback", 0, 0, 64),
                    ("openssh_proxy_rtt100ms_32MiBps", 0.1, 32 * 1024 * 1024, 32),
                ]:
                    if args.loopback_only and rate:
                        continue
                    if args.mib:
                        mib = args.mib
                    if args.budget_kib:
                        label += f"_fixed{args.budget_kib}KiB_cap"
                    if args.mib:
                        label += f"_{mib}MiB"
                    if args.threads != 1:
                        label += f"_threads{args.threads}"
                    if args.adaptive:
                        label += "_adaptive"
                    stats = {"bytes": 0, "peak_queued_chunks": 0}
                    connections = set()

                    async def accept(client_read, client_write):
                        task = asyncio.current_task()
                        connections.add(task)
                        remote_write = None
                        tasks = []
                        try:
                            remote_read, remote_write = await asyncio.open_connection("127.0.0.1", port)
                            tasks = [asyncio.create_task(shaped_pipe(client_read, remote_write, rtt / 2, rate, stats)), asyncio.create_task(shaped_pipe(remote_read, client_write, rtt / 2, rate, stats))]
                            await asyncio.gather(*tasks)
                        except (OSError, asyncio.IncompleteReadError):
                            pass
                        finally:
                            for pending in tasks:
                                pending.cancel()
                            await asyncio.gather(*tasks, return_exceptions=True)
                            for writer in (client_write, remote_write):
                                if writer is not None:
                                    writer.close()
                                    with contextlib.suppress(OSError):
                                        await writer.wait_closed()
                            connections.discard(task)

                    proxy = await asyncio.start_server(accept, "127.0.0.1", 0) if rate else None
                    selected_port = proxy.sockets[0].getsockname()[1] if proxy else port
                    env = os.environ.copy()
                    env.update(XSFTP_BENCH_KEY_PATH=str(root / "client"), XSFTP_BENCH_HOST_KEY=fingerprint,
                               XSFTP_SWEEP_PORT=str(selected_port), XSFTP_SWEEP_LABEL=label, XSFTP_SWEEP_MIB=str(mib),
                               XSFTP_SWEEP_ROUNDS=str(args.rounds), XSFTP_SWEEP_WINDOWS_KIB=args.windows_kib,
                               XSFTP_SWEEP_BLOCKS_KIB=args.blocks_kib, XSFTP_SWEEP_DIRECTIONS="upload" if args.upload_only else "upload,download",
                               XSFTP_SWEEP_THREADS=str(args.threads), XSFTP_SWEEP_MODE="adaptive" if args.adaptive else "fixed")
                    if args.budget_kib:
                        env["XSFTP_SWEEP_BUDGET_KIB"] = str(args.budget_kib)
                    else:
                        env.pop("XSFTP_SWEEP_BUDGET_KIB", None)
                    env.pop("XSFTP_BENCH_PASSWORD", None)
                    started = time.monotonic()
                    records = 0
                    print(f"starting {label}", flush=True)
                    try:
                        with open(output / f"{label}.jsonl", "w") as out, open(output / f"{label}.log", "w") as err:
                            process = await asyncio.create_subprocess_exec(str(executable), "127.0.0.1", getpass.getuser(), stdout=asyncio.subprocess.PIPE, stderr=err, env=env)
                            async for line in process.stdout:
                                record = json.loads(line)
                                out.write(line.decode())
                                out.flush()
                                records += 1
                                if records % 11 == 0:
                                    print(f"{label}: {records} trials, last {record['direction']} {record['mib_per_second']:.2f} MiB/s", flush=True)
                            status = await process.wait()
                        if status:
                            raise RuntimeError(f"{label} failed ({status}); inspect its log")
                    finally:
                        if proxy:
                            proxy.close()
                            await proxy.wait_closed()
                        for task in list(connections):
                            task.cancel()
                        await asyncio.gather(*list(connections), return_exceptions=True)
                    item = {"label": label, "modeled_rtt_seconds": rtt, "modeled_bytes_per_second_per_direction": rate,
                            "payload_mib": mib, "rounds": args.rounds, "records": records,
                            "buffer_budget_kib": args.budget_kib,
                            "runtime_threads_config": args.threads,
                            "elapsed_seconds": time.monotonic() - started, "proxy": stats,
                            "limitation": "userspace shaping includes SSH, but not end-to-end TCP congestion/loss" if rate else "warm cached filesystem on loopback; not durable disk throughput"}
                    manifest["scenarios"].append(item)
                    (output / "lab-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
                    print(f"finished {label}: {records} trials", flush=True)
            finally:
                daemon.terminate()
                daemon.wait(timeout=5)
        manifest["temporary_keys_and_daemon_cleaned"] = True
    (output / "lab-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--executable", type=Path, default=Path("target/release/examples/parameter_sweep"))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--loopback-only", action="store_true")
    parser.add_argument("--upload-only", action="store_true")
    parser.add_argument("--windows-kib", default="512,2048,4096")
    parser.add_argument("--blocks-kib", default="16,32,64,128")
    parser.add_argument("--adaptive", action="store_true")
    parser.add_argument("--budget-kib", type=int)
    parser.add_argument("--mib", type=int)
    parser.add_argument("--threads", type=int, default=1, help="1=current-thread; 0=application-default multi-thread runtime")
    asyncio.run(run(parser.parse_args()))
