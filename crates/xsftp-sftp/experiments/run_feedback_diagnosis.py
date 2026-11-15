#!/usr/bin/env python3
"""Interleave controller ablations on one private loopback OpenSSH/proxy lab."""
import argparse
import asyncio
import contextlib
import getpass
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
import socket
import subprocess
import tempfile
import time

from run_parameter_lab import free_port, shaped_pipe


def host_load():
    return {"load_average": list(os.getloadavg()),
            "cpu_ticks": [int(value) for value in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]}


async def run(args):
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    binaries = dict(item.split("=", 1) for item in args.binary)
    binaries = {key: Path(value).resolve() for key, value in binaries.items()}
    plan = json.loads(args.plan.read_text())
    assert plan and args.repeats > 0
    assert all(item["engine"] in binaries for item in plan)
    manifest = {"plan": plan, "repeats": args.repeats, "ordering_seed": 2810,
                "rtt_ms": args.rtt_ms, "rate_mib_per_direction": args.rate_mib,
                "binaries": {key: {"path": str(path), "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
                             for key, path in binaries.items()}, "executed": []}
    with tempfile.TemporaryDirectory(prefix="xsftp-regression-lab-") as temporary:
        root = Path(temporary)
        for name in ("host", "client"):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(root / name)], check=True)
        fingerprint = subprocess.check_output(["ssh-keygen", "-lf", str(root / "host.pub"), "-E", "sha256"], text=True).split()[1]
        seed_binary = binaries.get("current", next(iter(binaries.values())))
        for size in sorted({item.get("mib", 64) for item in plan}):
            result = subprocess.run([str(seed_binary), "seed", str(root / f"seed-{size}")],
                                    env={**os.environ, "XSFTP_SWEEP_MIB": str(size)}, check=True, capture_output=True, text=True)
            manifest.setdefault("seeds", {})[str(size)] = json.loads(result.stdout)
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
        connections = set()
        stats = {"bytes": 0, "peak_queued_chunks": 0}
        active_case = {}
        active_label = "setup"
        links = []

        async def accept(client_read, client_write):
            owner = asyncio.current_task()
            connections.add(owner)
            remote_write = None
            tasks = []
            case = active_case
            link = {"label": active_label, "wire_bytes": 0, "events": []}
            links.append(link)

            def settings(length):
                # Both directions of one fresh SSH connection share a byte
                # clock. Changes affect future intake; already queued bytes
                # keep their service/propagation deadlines and FIFO order.
                link["wire_bytes"] += length
                selected = {"rtt_ms": case.get("rtt_ms", args.rtt_ms),
                            "rate_mib": case.get("rate_mib", args.rate_mib)}
                phase = -1
                for index, candidate in enumerate(case.get("link_phases", [])):
                    if link["wire_bytes"] >= candidate["after_mib"] * 1048576:
                        selected = candidate
                        phase = index
                if not link["events"] or link["events"][-1]["phase"] != phase:
                    link["events"].append({"phase": phase, "wire_bytes": link["wire_bytes"],
                                           "monotonic_seconds": time.monotonic(), **selected})
                return selected["rtt_ms"] / 2000, selected["rate_mib"] * 1048576

            try:
                remote_read, remote_write = await asyncio.open_connection("127.0.0.1", port)
                tasks = [asyncio.create_task(shaped_pipe(client_read, remote_write, args.rtt_ms / 2000, args.rate_mib * 1048576, stats, settings)),
                         asyncio.create_task(shaped_pipe(remote_read, client_write, args.rtt_ms / 2000, args.rate_mib * 1048576, stats, settings))]
                await asyncio.gather(*tasks)
            except (OSError, asyncio.IncompleteReadError):
                pass
            finally:
                for task in tasks:
                    task.cancel()
                await asyncio.gather(*tasks, return_exceptions=True)
                for writer in (client_write, remote_write):
                    if writer is not None:
                        writer.close()
                        with contextlib.suppress(OSError):
                            await writer.wait_closed()
                connections.discard(owner)

        proxy = None
        with (output / "sshd.log").open("w") as log:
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
                proxy = await asyncio.start_server(accept, "127.0.0.1", 0)
                proxy_port = proxy.sockets[0].getsockname()[1]
                rng = random.Random(2810)
                with (output / "results.jsonl").open("w") as records:
                    for repeat in range(args.repeats):
                        order = list(plan)
                        rng.shuffle(order)
                        for index, case in enumerate(order):
                            active_case = case
                            size = case.get("mib", 64)
                            direction = case.get("direction", "both")
                            env = {**os.environ, "XSFTP_BENCH_KEY_PATH": str(root / "client"),
                                   "XSFTP_BENCH_HOST_KEY": fingerprint, "XSFTP_SWEEP_PORT": str(proxy_port),
                                   "XSFTP_SWEEP_MIB": str(size), "XSFTP_SWEEP_ROUNDS": "1",
                                   "XSFTP_SWEEP_WINDOWS_KIB": str(case.get("requests", 16) * 64),
                                   "XSFTP_SWEEP_BLOCKS_KIB": "64", "XSFTP_SWEEP_BUDGET_KIB": "8192",
                                   "XSFTP_SWEEP_DIRECTIONS": "upload,download" if direction == "both" else direction,
                                   "XSFTP_SWEEP_THREADS": "0", "XSFTP_SWEEP_MODE": case.get("mode", "adaptive"),
                                   "XSFTP_SWEEP_LABEL": case["name"], "XSFTP_SWEEP_SEED_PATH": str(root / f"seed-{size}"),
                                   "XSFTP_SWEEP_SAMPLES_KIB": "1024",
                                   "XSFTP_SWEEP_PAUSE_AT_MIB": str(case.get("pause_at_mib", 0)),
                                   "XSFTP_SWEEP_PAUSE_MS": str(case.get("pause_ms", 0)),
                                   "XSFTP_BENCH_SSH_WINDOW_KIB": str(case.get("ssh_window_kib", 2048))}
                            env.pop("XSFTP_BENCH_PASSWORD", None)
                            label = f"r{repeat}-{index}-{case['name']}"
                            active_label = label
                            started = time.monotonic()
                            load_before = host_load()
                            print(f"starting {label}", flush=True)
                            with (output / f"{label}.log").open("w") as errors:
                                process = await asyncio.create_subprocess_exec(str(binaries[case["engine"]]), "127.0.0.1", getpass.getuser(), env=env,
                                                                               stdout=asyncio.subprocess.PIPE, stderr=errors)
                                try:
                                    stdout, _ = await asyncio.wait_for(process.communicate(), 180)
                                except BaseException:
                                    process.kill()
                                    await process.wait()
                                    raise
                            rows = [json.loads(line) for line in stdout.splitlines()]
                            assert process.returncode == 0, f"{label}: inspect its log"
                            assert len(rows) == (2 if direction == "both" else 1)
                            for row in rows:
                                assert row.get("content_verified") and "error" not in row, label
                                row.update(diagnosis_case=case, repeat=repeat, order=index)
                                records.write(json.dumps(row) + "\n")
                            records.flush()
                            entry = {"label": label, "records": len(rows), "elapsed_seconds": time.monotonic() - started,
                                     "host_before": load_before, "host_after": host_load()}
                            manifest["executed"].append(entry)
                            (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
                            print(f"finished {label}: " + ", ".join(f"{row['direction']} {row['mib_per_second']:.2f} MiB/s" for row in rows), flush=True)
            finally:
                if proxy:
                    proxy.close()
                    await proxy.wait_closed()
                for task in list(connections):
                    task.cancel()
                await asyncio.gather(*list(connections), return_exceptions=True)
                daemon.terminate()
                daemon.wait(timeout=5)
        manifest["temporary_keys_seed_and_daemon_cleaned"] = True
    manifest["proxy"] = stats
    manifest["links"] = links
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", action="append", required=True, help="NAME=EXECUTABLE")
    parser.add_argument("--plan", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--rtt-ms", type=int, default=100)
    parser.add_argument("--rate-mib", type=int, default=32)
    asyncio.run(run(parser.parse_args()))
