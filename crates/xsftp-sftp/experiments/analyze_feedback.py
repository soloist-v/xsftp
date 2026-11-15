#!/usr/bin/env python3
"""Compare recorded feedback-controller experiments; no third-party packages."""
import argparse
import json
from pathlib import Path
from statistics import median


def records(path):
    return [json.loads(line) for line in path.read_text().splitlines() if line]


def summarize(root):
    old = records(root / "legacy-model.jsonl")
    new = records(root / "feedback-model.jsonl")
    key = lambda row: (row["case"], row["direction"], row["mode"])
    before = {key(row): row for row in old}
    after = {key(row): row for row in new}
    assert before.keys() == after.keys() and len(before) == 36
    assert all(row["content_verified"] for row in old + new)
    model = []
    for point, row in after.items():
        if not row["mode"].startswith("Adaptive"):
            continue
        baseline = before[point]
        fixed = max(
            candidate["mib_per_second"]
            for candidate in new
            if candidate["case"] == row["case"]
            and candidate["direction"] == row["direction"]
            and candidate["mode"].startswith("Fixed")
        )
        assert row["peak_requests"] <= 128
        model.append({
            "case": row["case"], "direction": row["direction"],
            "legacy_mib_per_second": baseline["mib_per_second"],
            "feedback_mib_per_second": row["mib_per_second"],
            "relative_change": row["mib_per_second"] / baseline["mib_per_second"] - 1,
            "best_of_fixed16_fixed64": fixed,
            "feedback_window_changes": row["window_changes"],
        })
    real = []
    real_count = 0
    for engine in ("legacy", "feedback"):
        folder = root / f"real-{engine}"
        manifest = json.loads((folder / "lab-manifest.json").read_text())
        assert manifest["temporary_keys_and_daemon_cleaned"]
        for path in sorted(folder.glob("*.jsonl")):
            rows = records(path)
            real_count += len(rows)
            assert all(row.get("content_verified") and "error" not in row for row in rows)
            for direction in ("upload", "download"):
                group = [row for row in rows if row["direction"] == direction]
                assert len(group) == 3
                rates = [row["mib_per_second"] for row in group]
                real.append({
                    "engine": engine, "environment": group[0]["environment"],
                    "direction": direction, "repeats": len(group),
                    "median_mib_per_second": median(rates),
                    "min_mib_per_second": min(rates), "max_mib_per_second": max(rates),
                    "median_client_cpu_ms_per_mib": median(
                        row["client_cpu_seconds"] * 1000 / (row["bytes"] / 1048576)
                        for row in group
                    ),
                })
    return {"model_verified_transfers": len(old) + len(new),
            "real_verified_transfers": real_count, "model": model, "real": real,
            "limitations": ["Virtual model excludes TCP, SSH, CPU and disk costs.",
                            "Proxy shaping includes real SSH but not end-to-end TCP congestion/loss.",
                            "Three repeats describe observed ranges, not confidence intervals.",
                            "Legacy peak_requests counted unreaped tasks; do not compare it with live RPC counts."]}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    output = args.directory / "summary.json"
    output.write_text(json.dumps(summarize(args.directory), indent=2) + "\n")
    print(output)
