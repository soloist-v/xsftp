#!/usr/bin/env python3
"""Summarize equal-inflight measurements without claiming convexity or optimality.

Per group: compare the spread of configuration medians with the variability of
repeats of an unchanged configuration. No universal significance threshold is
assumed. Partial/error records are retained separately rather than timed as wins.
"""
import argparse
from collections import defaultdict
import json
from pathlib import Path
from statistics import median


def summarize(root):
    rows = []
    for path in sorted(root.rglob("*.jsonl")):
        for line in path.read_text().splitlines():
            if line.strip():
                item = json.loads(line)
                item["source_file"] = path.name
                rows.append(item)
    groups = defaultdict(lambda: defaultdict(list))
    failures = []
    for row in rows:
        if row.get("error") or not row.get("content_verified"):
            failures.append(row)
        else:
            groups[row["environment"], row["direction"], row["window_bytes"]][row["block_bytes"]].append(row)
    output = []
    for (environment, direction, window), blocks in sorted(groups.items()):
        configurations = []
        for block, samples in sorted(blocks.items()):
            speeds = [r["mib_per_second"] for r in samples]
            center = median(speeds)
            item = {"block_bytes": block, "requests": window // block, "repeats": len(samples),
                    "median_mib_per_second": center, "min_mib_per_second": min(speeds), "max_mib_per_second": max(speeds),
                    "relative_mad": median(abs(v - center) for v in speeds) / center,
                    "repeat_max_over_min": max(speeds) / min(speeds),
                    "all_reached_request_window": all(r["peak_requests"] == r["configured_requests"] for r in samples)}
            for source, target in [("middle_mib_per_second", "median_middle_mib_per_second"), ("ack_p95_ms", "median_ack_p95_ms"),
                                   ("data_ack_mib_per_second", "median_data_ack_mib_per_second"), ("data_ack_seconds", "median_data_ack_seconds"),
                                   ("finalize_seconds", "median_finalize_seconds"),
                                   ("client_cpu_seconds", "median_client_cpu_seconds"), ("client_rss_kib", "median_client_rss_kib")]:
                values = [r[source] for r in samples if source in r]
                if values:
                    item[target] = median(values)
                    if source == "data_ack_mib_per_second":
                        item["min_data_ack_mib_per_second"] = min(values)
                        item["max_data_ack_mib_per_second"] = max(values)
            if "median_client_cpu_seconds" in item:
                item["median_client_cpu_seconds_per_mib"] = median(r["client_cpu_seconds"] / (r["bytes"] / 1048576) for r in samples)
            configurations.append(item)
        centers = [c["median_mib_per_second"] for c in configurations]
        # Even the best single prediction g(W) has at least this worst-case
        # relative error on these measured configuration medians. The optimal
        # scalar under |prediction/value - 1| is their harmonic midrange.
        best = 2 * min(centers) * max(centers) / (min(centers) + max(centers))
        group = {"environment": environment, "direction": direction, "window_bytes": window,
                       "configuration_median_max_over_min": max(centers) / min(centers),
                       "best_single_g_minimax_relative_error_on_medians": (max(centers) - min(centers)) / (max(centers) + min(centers)),
                       "best_single_g_value": best, "configurations": configurations}
        if all("median_data_ack_mib_per_second" in c for c in configurations):
            phase_speeds = [c["median_data_ack_mib_per_second"] for c in configurations]
            group["data_ack_configuration_median_max_over_min"] = max(phase_speeds) / min(phase_speeds)
            group["data_ack_best_single_g_minimax_relative_error_on_medians"] = (max(phase_speeds) - min(phase_speeds)) / (max(phase_speeds) + min(phase_speeds))
        output.append(group)
    return {"records": len(rows), "verified": len(rows) - len(failures), "failures": failures, "groups": output,
            "interpretation": "Residual bounds apply to observed configuration medians only; repeat noise and changing conditions remain. Finite samples cannot prove global concavity or optimality."}


def plot(summary, path):
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    environments = ["byte_service_high_latency", "request_cost_high_latency", "openssh_loopback", "openssh_proxy_rtt100ms_32MiBps"]
    names = ["Byte-only model: 100 ms", "Model: +2 ms/request", "OpenSSH: loopback, 1 thread", "OpenSSH: shaped 100 ms, 1 thread"]
    fig, axes = plt.subplots(2, 4, figsize=(16, 7), constrained_layout=True)
    colors = {16384: "#4169b1", 32768: "#149881", 65536: "#e59a2c", 131072: "#b75a88"}
    for column, (environment, name) in enumerate(zip(environments, names)):
        for row, direction in enumerate(("upload", "download")):
            ax = axes[row, column]
            selected = [g for g in summary["groups"] if g["environment"] == environment and g["direction"] == direction]
            for block, color in colors.items():
                points = sorted((g["window_bytes"] / 1048576, c) for g in selected for c in g["configurations"] if c["block_bytes"] == block)
                if not points:
                    continue
                xs = [x for x, _ in points]
                ys = [c["median_mib_per_second"] for _, c in points]
                errors = [[c["median_mib_per_second"] - c["min_mib_per_second"] for _, c in points],
                          [c["max_mib_per_second"] - c["median_mib_per_second"] for _, c in points]]
                ax.errorbar(xs, ys, yerr=errors, marker="o", markersize=4, capsize=3, linewidth=1.5, color=color, label=f"{block//1024} KiB")
            ax.set_xscale("log", base=2)
            ax.set_xticks([0.5, 1, 2, 4], ["0.5", "1", "2", "4"])
            ax.grid(alpha=0.2)
            ax.set_title(f"{name}\n{direction}", fontsize=10)
            ax.set_xlabel("Inflight budget W (MiB)")
            ax.set_ylabel("Whole-transfer MiB/s")
    axes[0, 0].legend(title="Effective payload", fontsize=8)
    fig.suptitle("Equal W = requests × payload does not always give equal throughput\nModels are synthetic; OpenSSH points are medians with min/max repeat ranges", fontsize=13)
    fig.savefig(path, dpi=160)
    fig.savefig(path.with_suffix(".svg"))
    plt.close(fig)

    large = [g for g in summary["groups"] if "512MiB_threads0" in g["environment"] and g["direction"] == "upload"]
    if large:
        fig, axes = plt.subplots(1, 3, figsize=(13, 4), constrained_layout=True)
        metrics = [("median_mib_per_second", "Whole transfer", "MiB/s"),
                   ("median_data_ack_mib_per_second", "Data to final WRITE acknowledgement", "MiB/s"),
                   ("median_finalize_seconds", "After data acknowledgement", "Milliseconds")]
        for group in sorted(large, key=lambda g: g["window_bytes"]):
            points = sorted(group["configurations"], key=lambda c: c["block_bytes"])
            xs = [c["block_bytes"] / 1024 for c in points]
            for ax, (metric, title, unit) in zip(axes, metrics):
                ys = [c[metric] * (1000 if unit == "Milliseconds" else 1) for c in points]
                if metric in ("median_mib_per_second", "median_data_ack_mib_per_second"):
                    low_key = "min_mib_per_second" if metric == "median_mib_per_second" else "min_data_ack_mib_per_second"
                    high_key = "max_mib_per_second" if metric == "median_mib_per_second" else "max_data_ack_mib_per_second"
                    errors = [[c[metric] - c[low_key] for c in points], [c[high_key] - c[metric] for c in points]]
                    ax.errorbar(xs, ys, yerr=errors, marker="o", capsize=3, label=f"W={group['window_bytes']/1048576:g} MiB")
                else:
                    ax.plot(xs, ys, marker="o", label=f"W={group['window_bytes']/1048576:g} MiB")
                ax.set_xscale("log", base=2)
                ax.set_xticks([16, 32, 64, 128], ["16", "32", "64", "128"])
                ax.set_xlabel("Effective payload S (KiB)")
                ax.set_ylabel(unit)
                ax.set_title(title, fontsize=10)
                ax.grid(alpha=0.2)
        axes[0].legend()
        axes[2].set_ylim(0, 1200 * max(c["median_finalize_seconds"] for g in large for c in g["configurations"]))
        fig.suptitle("512 MiB uploads, application-default Tokio runtime, fixed 8 MiB buffer cap\nMedians of three runs; N is adjusted to keep N × S = W on each line", fontsize=12)
        fig.savefig(path.with_name("large-file-phases.png"), dpi=160)
        fig.savefig(path.with_name("large-file-phases.svg"))
        plt.close(fig)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--plot", action="store_true")
    args = parser.parse_args()
    result = summarize(args.directory)
    (args.directory / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({"records": result["records"], "verified": result["verified"], "failures": len(result["failures"])}))
    if args.plot:
        plot(result, args.directory / "equal-inflight.png")
