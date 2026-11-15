#!/usr/bin/env python3
"""Summarize the fixed-window, actuator, lock and SSH-credit interventions."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
from statistics import median


def read_rows(path):
    return [json.loads(line) for line in path.read_text().splitlines() if line]


def summarize(root):
    groups = defaultdict(list)
    verified = 0
    for suite in ("main", "ablation", "trace", "trace-pinned", "ssh-window"):
        manifest = json.loads((root / suite / "manifest.json").read_text())
        assert manifest["temporary_keys_seed_and_daemon_cleaned"]
        for row in read_rows(root / suite / "results.jsonl"):
            assert row["content_verified"] and "error" not in row
            groups[(suite, row["diagnosis_case"]["name"], row["direction"])].append(row)
            verified += 1
    summary = []
    for (suite, name, direction), rows in sorted(groups.items()):
        rates = [row["mib_per_second"] for row in rows]
        summary.append({"suite": suite, "case": name, "direction": direction,
                        "repeats": len(rows), "median_rate": median(rates),
                        "min_rate": min(rates), "max_rate": max(rates),
                        "median_seconds": median(row["seconds"] for row in rows),
                        "median_middle_rate": median(row["middle_mib_per_second"] for row in rows),
                        "median_client_cpu_seconds": median(row["client_cpu_seconds"] for row in rows)})
    factorial = []
    for direction in ("upload", "download"):
        cases = {}
        for name in ("current-auto16", "current-auto32", "no-down-auto16", "no-down-auto32"):
            cases[name] = {row["repeat"]: row["seconds"] for row in groups[("ablation", name, direction)]}
        repeats = set(cases["current-auto16"])
        assert len(repeats) == 3 and all(set(group) == repeats for group in cases.values())
        factorial.append({"direction": direction,
                          "median_down_probe_cost_at_initial16_seconds": median(
                              cases["current-auto16"][r] - cases["no-down-auto16"][r] for r in repeats),
                          "median_initial16_vs32_cost_without_down_probes_seconds": median(
                              cases["no-down-auto16"][r] - cases["no-down-auto32"][r] for r in repeats),
                          "median_down_probe_cost_at_initial32_seconds": median(
                              cases["current-auto32"][r] - cases["no-down-auto32"][r] for r in repeats)})
    profile = []
    for suite in ("trace", "trace-pinned"):
        for path in sorted((root / suite).glob("r*.log")):
            section = []
            direction = iter(("upload", "download"))
            for line in path.read_text().splitlines():
                if not line.startswith("XSFTP_DIAG "):
                    continue
                event = json.loads(line[len("XSFTP_DIAG "):])
                section.append(event)
                if event["kind"] == "lock_totals":
                    if event["completed"]:
                        profile.append({"file": str(path.relative_to(root)), "direction": next(direction),
                                        "lock_calls": event["calls"], "lock_acquisition_ms": event["wait_ns"] / 1e6,
                                        "events": section})
                    section = []
    cost = read_rows(root / "controller-cost.jsonl")
    fixed = {row["round"]: row["ns_per_request"] for row in cost if not row["adaptive_pinned"]}
    pinned = {row["round"]: row["ns_per_request"] for row in cost if row["adaptive_pinned"]}
    cpu = {"fixed_ns_per_request": median(fixed.values()),
           "pinned_ns_per_request": median(pinned.values()),
           "paired_median_extra_ns_per_request": median(pinned[r] - fixed[r] for r in fixed),
           "scope": "One producer; real controller send/completion/waiting path; excludes I/O, task spawning and contention."}
    return {"verified_transfers": verified, "groups": summary, "factorial": factorial,
            "controller_cost": cpu, "profiles": profile,
            "limitations": ["Ranges are observed repeats, not confidence intervals.",
                            "Pinned adaptive readers and fixed readers have different soft prefetch budgets.",
                            "Lock timing uses an isolated instrumented copy and includes uncontended lock/clock overhead.",
                            "User-space link shaping is not an end-to-end TCP congestion/loss emulator."]}


def plot(root, data):
    import matplotlib.pyplot as plt
    from matplotlib.ticker import MaxNLocator

    colors = ["#dc5b45", "#eaac36", "#4796ba", "#329079"]
    fig, axes = plt.subplots(2, 2, figsize=(12, 7.8), constrained_layout=True)
    for column, direction in enumerate(("upload", "download")):
        ax = axes[0, column]
        for case, label, color in [("legacy-auto16", "Previous adaptive", "#69718a"),
                                   ("current-auto16", "Current adaptive", colors[0])]:
            rows = [row for row in read_rows(root / "main/results.jsonl")
                    if row["direction"] == direction and row["diagnosis_case"]["name"] == case]
            row = sorted(rows, key=lambda x: x["mib_per_second"])[1]
            points = row["window_trace"]
            ax.step([p["offset"] / 1048576 for p in points] + [64],
                    [p["window"] for p in points] + [points[-1]["window"]],
                    where="post", label=label, color=color, linewidth=1.7)
        ax.set(title=f"{direction.capitalize()}: observed request limit", xlabel="Confirmed / consumed MiB", ylabel="Request limit", xlim=(0, 64), ylim=(0, 70))
        ax.yaxis.set_major_locator(MaxNLocator(integer=True))
        ax.grid(axis="y", alpha=.2)
        ax.legend(fontsize=9)
        ax = axes[1, column]
        labels = ["Initial 16\nDown probes", "Initial 16\nNo down probes", "Initial 32\nDown probes", "Initial 32\nNo down probes"]
        names = ["current-auto16", "no-down-auto16", "current-auto32", "no-down-auto32"]
        values = [next(r for r in data["groups"] if r["suite"] == "ablation" and r["case"] == name and r["direction"] == direction) for name in names]
        rates = [r["median_rate"] for r in values]
        errors = [[r["median_rate"] - r["min_rate"] for r in values], [r["max_rate"] - r["median_rate"] for r in values]]
        ax.bar(range(4), rates, color=colors, yerr=errors, capsize=4)
        for i, rate in enumerate(rates):
            ax.text(i, rate + max(rates) * .025, f"{rate:.2f}", ha="center", fontsize=10)
        legacy = next(r for r in data["groups"] if r["suite"] == "main" and r["case"] == "legacy-auto16" and r["direction"] == direction)
        ax.axhline(legacy["median_rate"], color="#69718a", linestyle="--", linewidth=1, label="Previous adaptive median")
        ax.set(title=f"{direction.capitalize()}: controlled interventions", ylabel="Whole-file MiB/s", ylim=(0, max(rates) * 1.2))
        ax.set_xticks(range(4), labels, fontsize=8)
        ax.legend(fontsize=8, loc="upper left")
        ax.grid(axis="y", alpha=.2)
        ax.set_axisbelow(True)
    fig.suptitle("64 MiB transfers over real OpenSSH + 100 ms / 32 MiB/s proxy\nBars: medians; error bars: observed min/max of three interleaved repeats", fontsize=12)
    fig.savefig(root / "probe-costs.png", dpi=170)
    fig.savefig(root / "probe-costs.svg")
    plt.close(fig)

    values = [next(r for r in data["groups"] if r["suite"] == "ssh-window" and r["case"] == name)
              for name in ("current-fixed64-ssh2M", "current-fixed64-ssh8M", "current-auto16-ssh8M")]
    fig, ax = plt.subplots(figsize=(7, 4.2), constrained_layout=True)
    rates = [r["median_rate"] for r in values]
    ax.bar(range(3), rates, color=["#69718a", colors[3], colors[2]])
    for i, value in enumerate(rates):
        ax.text(i, value + .5, f"{value:.2f}", ha="center")
    ax.set_xticks(range(3), ["Fixed 64\nSSH receive 2 MiB", "Fixed 64\nSSH receive 8 MiB", "Adaptive from 16\nSSH receive 8 MiB"])
    ax.axhline(32, color="#888888", linestyle="--", linewidth=1, label="Proxy byte-service ceiling")
    ax.set(title="Download: independent SSH receive-credit intervention", ylabel="Whole-file MiB/s", ylim=(0, 35))
    ax.grid(axis="y", alpha=.2)
    ax.set_axisbelow(True)
    ax.legend(fontsize=9)
    fig.savefig(root / "ssh-credit.png", dpi=170)
    fig.savefig(root / "ssh-credit.svg")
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
    print(f"{result['verified_transfers']} transfers verified")
