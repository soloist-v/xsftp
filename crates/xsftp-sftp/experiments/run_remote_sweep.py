#!/usr/bin/env python3
"""Sequential small WAN cross-check. Pass HOST=SHA256:... pins as arguments.

The password comes only from XSFTP_BENCH_PASSWORD. This intentionally small
check is not a steady-state bandwidth ranking on these highly variable links.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pins", nargs="+")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--executable", type=Path, default=Path("target/release/examples/parameter_sweep"))
    args = parser.parse_args()
    if not os.environ.get("XSFTP_BENCH_PASSWORD"):
        parser.error("set XSFTP_BENCH_PASSWORD")
    args.output.mkdir(parents=True, exist_ok=True)
    manifest = {"binary_sha256": hashlib.sha256(args.executable.read_bytes()).hexdigest(), "hosts": [],
                "limitation": "1 MiB per trial, four 256 KiB windows; two order-balanced repeats. WAN variance can exceed configuration effects."}
    for pin in args.pins:
        host, key = pin.split("=", 1)
        env = os.environ.copy()
        env.update(XSFTP_BENCH_HOST_KEY=key, XSFTP_SWEEP_LABEL=f"wan_{host}", XSFTP_SWEEP_MIB="1",
                   XSFTP_SWEEP_WINDOWS_KIB="256", XSFTP_SWEEP_BLOCKS_KIB="16,64",
                   XSFTP_SWEEP_ROUNDS="2", XSFTP_SWEEP_DIRECTIONS="upload", XSFTP_SWEEP_TIMEOUT="180")
        env.pop("XSFTP_BENCH_KEY_PATH", None)
        env.pop("XSFTP_SWEEP_PORT", None)
        started = time.monotonic()
        records = []
        print(f"starting WAN {host}", flush=True)
        with open(args.output / f"wan-{host}.jsonl", "w") as out, open(args.output / f"wan-{host}.log", "w") as err:
            process = subprocess.Popen([str(args.executable.resolve()), host, "ubuntu"], stdout=subprocess.PIPE, stderr=err, env=env, text=True)
            for line in process.stdout:
                row = json.loads(line)
                records.append(row)
                out.write(line)
                out.flush()
                print(f"{host}: trial {len(records)} block={row['block_bytes']//1024} KiB, " + (row.get("error") or f"{row['mib_per_second']:.3f} MiB/s"), flush=True)
            status = process.wait()
        log_rows = [json.loads(line) for line in (args.output / f"wan-{host}.log").read_text().splitlines() if line.startswith("{")]
        manifest["hosts"].append({"host": host, "host_key": key, "exit": status, "records": len(records),
                                  "elapsed_seconds": time.monotonic() - started, "scratch_records": log_rows})
        (args.output / "wan-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    if any(item["exit"] for item in manifest["hosts"]):
        raise SystemExit("one or more WAN checks failed; raw failures retained")


if __name__ == "__main__":
    main()
