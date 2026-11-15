#!/usr/bin/env python3
"""Verify and summarize the targeted feedback-controller refinement experiment."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
from statistics import median


def read_rows(path):
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def summarize(root):
    groups = defaultdict(list)
    real_count = 0
    host_samples = []
    for suite in ("steady", "transitions"):
        folder = root / suite
        manifest = json.loads((folder / "manifest.json").read_text())
        assert manifest["temporary_keys_seed_and_daemon_cleaned"]
        rows = read_rows(folder / "results.jsonl")
        expected = manifest["repeats"] * sum(2 if case.get("direction", "both") == "both" else 1
                                             for case in manifest["plan"])
        assert len(rows) == expected, (suite, len(rows), expected)
        for entry in manifest["executed"]:
            objects = [json.loads(line) for line in (folder / f"{entry['label']}.log").read_text().splitlines()
                       if line.startswith("{")]
            assert sum(obj.get("scratch_cleaned", False) for obj in objects) == 1, entry
            assert not any(Path(obj["scratch"]).exists() for obj in objects if "scratch" in obj)
            before, after = entry["host_before"]["cpu_ticks"], entry["host_after"]["cpu_ticks"]
            ticks = [b - a for a, b in zip(before, after)]
            host_samples.append({"suite": suite, "label": entry["label"],
                                 "aggregate_cpu_busy_percent": 100 * (1 - (ticks[3] + ticks[4]) / sum(ticks)),
                                 "load_average_before": entry["host_before"]["load_average"]})
        for row in rows:
            assert row["content_verified"] and "error" not in row
            assert all(4 <= point["window"] <= 128 for point in row["window_trace"])
            for key in ("peak_buffered_span", "sampled_peak_buffered_span"):
                if key in row:
                    assert row[key] <= 8 * 1048576
            name = row["diagnosis_case"]["name"]
            engine, scenario = name.split("-", 1)
            groups[(suite, scenario, row["direction"], engine)].append(row)
            if "pause_ms" in row["diagnosis_case"]:
                pause = row["caller_pause"]
                assert pause["requested_ms"] == row["diagnosis_case"]["pause_ms"]
                assert pause["offset"] >= row["diagnosis_case"]["pause_at_mib"] * 1048576
            real_count += 1
        # Dynamic link changes must actually have been exercised by each data
        # connection, independently of content integrity and client feedback.
        for entry in manifest["executed"]:
            case = next(case for case in manifest["plan"] if entry["label"].endswith("-" + case["name"]))
            phases = case.get("link_phases", [])
            if phases:
                exercised = [link for link in manifest["links"] if link["label"] == entry["label"]
                             and len(link["events"]) == len(phases) + 1]
                assert len(exercised) == entry["records"], (entry, exercised)

    results = []
    for (suite, case, direction, engine), rows in sorted(groups.items()):
        rates = [row["mib_per_second"] for row in rows]
        results.append({"suite": suite, "case": case, "direction": direction, "engine": engine,
                        "repeats": len(rows), "median_mib_per_second": median(rates),
                        "min_mib_per_second": min(rates), "max_mib_per_second": max(rates),
                        "median_seconds": median(row["seconds"] for row in rows),
                        "median_window_changes": median(len(row["window_trace"]) - 1 for row in rows)})
    comparisons = []
    for suite, case, direction, engine in sorted(groups):
        if engine != "baseline":
            continue
        before = {row["repeat"]: row for row in groups[(suite, case, direction, "baseline")]}
        after = {row["repeat"]: row for row in groups[(suite, case, direction, "refined")]}
        assert set(before) == set(after)
        comparisons.append({"suite": suite, "case": case, "direction": direction,
                            "ratio_of_median_rates_percent": 100 * (
                                median(row["mib_per_second"] for row in after.values()) /
                                median(row["mib_per_second"] for row in before.values()) - 1),
                            "paired_median_saved_seconds": median(before[r]["seconds"] - after[r]["seconds"] for r in before)})

    models = {engine: {(row["case"], row["direction"], row["mode"]): row
                       for row in read_rows(root / f"{engine}-model.jsonl")}
              for engine in ("baseline", "refined")}
    assert len(models["baseline"]) == len(models["refined"]) == 48
    assert models["baseline"].keys() == models["refined"].keys()
    model_comparisons = []
    fixed_model_deltas = []
    for key, before in models["baseline"].items():
        after = models["refined"][key]
        assert before["content_verified"] and after["content_verified"]
        if key[2].startswith("Fixed"):
            fixed_model_deltas.append(100 * (after["mib_per_second"] / before["mib_per_second"] - 1))
        if key[2].startswith("Adaptive"):
            model_comparisons.append({"case": key[0], "direction": key[1],
                                      "baseline_rate": before["mib_per_second"],
                                      "refined_rate": after["mib_per_second"],
                                      "change_percent": 100 * (after["mib_per_second"] / before["mib_per_second"] - 1)})
    return {"verified_real_transfers": real_count, "verified_model_transfers": 96,
            "groups": results, "comparisons": comparisons, "models": model_comparisons,
            "host_load_samples": host_samples,
            "max_absolute_fixed_model_change_percent": max(map(abs, fixed_model_deltas)),
            "limitations": ["Three interleaved repeats; ranges are observations, not confidence intervals.",
                            "Other host workloads were not isolated; aggregate CPU counters are recorded per run.",
                            "User-space FIFO byte service/propagation does not emulate TCP loss or fairness.",
                            "Link phase markers count combined encrypted bytes of each fresh SSH connection, including setup.",
                            "Receive credit remains at 2 MiB; initial adaptive concurrency remains 16.",
                            "Virtual-time protocol models exclude SSH, encryption and real disk costs; sub-percent changes also occur in unchanged fixed controls."]}


def plot(root, data):
    import matplotlib.pyplot as plt
    import numpy as np

    fig, axes = plt.subplots(1, 2, figsize=(10, 4.3), constrained_layout=True)
    colors = ["#69718a", "#329079", "#4796ba"]
    series = [("baseline", "Before"), ("refined", "Revised")]
    if any(row["engine"] == "fixed32" and row["suite"] == "steady" for row in data["groups"]):
        series.append(("fixed32", "Fixed 32"))
    cases = sorted({row["case"] for row in data["groups"] if row["suite"] == "steady"},
                   key=lambda case: int(case.removesuffix("MiB")))
    for ax, direction in zip(axes, ("upload", "download")):
        for index, (engine, label) in enumerate(series):
            values = [next(row for row in data["groups"] if row["suite"] == "steady"
                           and row["case"] == case and row["engine"] == engine and row["direction"] == direction)
                      for case in cases]
            rates = [row["median_mib_per_second"] for row in values]
            errors = [[row["median_mib_per_second"] - row["min_mib_per_second"] for row in values],
                      [row["max_mib_per_second"] - row["median_mib_per_second"] for row in values]]
            xs = np.arange(len(cases)) + (index - (len(series) - 1) / 2) * .25
            ax.bar(xs, rates, .23, label=label, color=colors[index], yerr=errors, capsize=3)
            for x, rate in zip(xs, rates):
                ax.text(x, rate + .16, f"{rate:.2f}", ha="center", fontsize=9)
        ax.set(title=direction.capitalize(), ylabel="Whole-file MiB/s", ylim=(0, ax.get_ylim()[1] * 1.12))
        ax.set_xticks(range(len(cases)), [case.replace("MiB", " MiB") for case in cases])
        ax.grid(axis="y", alpha=.2)
        ax.set_axisbelow(True)
        ax.legend(fontsize=9)
    fig.suptitle("Targeted feedback fixes: real OpenSSH + 100 ms / 32 MiB/s proxy\nMedians and observed min/max of three interleaved repeats", fontsize=11)
    fig.savefig(root / "steady-comparison.png", dpi=170)
    fig.savefig(root / "steady-comparison.svg")
    plt.close(fig)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--plot", action="store_true")
    args = parser.parse_args()
    result = summarize(args.directory)
    (args.directory / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
    if args.plot:
        plot(args.directory, result)
    print(json.dumps({key: value for key, value in result.items() if key.startswith("verified_")}))
