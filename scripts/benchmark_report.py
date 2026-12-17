"""Compare Criterion means from two runs on the same machine."""

import argparse
import html
import json
import math
from pathlib import Path
from typing import NamedTuple

THRESHOLD = 0.05


class Estimate(NamedTuple):
    mean: float
    low: float
    high: float


def load(root: Path) -> dict[str, Estimate]:
    rows = {}
    for report in root.glob("**/new/estimates.json"):
        metadata = json.loads(report.with_name("benchmark.json").read_text())
        name = metadata["full_id"]
        mean = json.loads(report.read_text())["mean"]
        ci = mean["confidence_interval"]
        row = Estimate(mean["point_estimate"], ci["lower_bound"], ci["upper_bound"])
        if not all(math.isfinite(x) for x in row) or not 0 < row.low <= row.mean <= row.high:
            raise ValueError(f"Invalid timings for {name} in {report}")
        if name in rows:
            raise ValueError(f"Duplicate benchmark {name} in {root}")
        rows[name] = row
    if not rows:
        raise ValueError(f"No Criterion reports in {root}")
    return rows


def duration(row: Estimate | None) -> str:
    if row is None:
        return "—"
    if row.mean >= 1e6:
        return f"{row.mean / 1e6:.3g} ms"
    if row.mean >= 1e3:
        return f"{row.mean / 1e3:.3g} µs"
    return f"{row.mean:.3g} ns"


def compare(before: Estimate | None, after: Estimate | None) -> tuple[str, str]:
    if before is None:
        return "—", "Added"
    if after is None:
        return "—", "Removed"
    delta = (after.mean - before.mean) / before.mean
    label = "Within threshold"
    if abs(delta) >= THRESHOLD:
        if after.low > before.high:
            label = "**Slower**"
        elif after.high < before.low:
            label = "Faster"
        else:
            label = "Intervals overlap"
    return f"{delta:+.1%}", label


def report(base: Path, head: Path) -> str:
    baseline, current = load(base), load(head)
    lines = [
        "## Render benchmarks",
        "",
        f"Mean time per iteration. Changes of at least {THRESHOLD:.0%} are flagged "
        "when the two Criterion confidence intervals do not overlap. "
        "Recheck on quiet hardware before drawing conclusions.",
        "",
        "| Benchmark | Base | Candidate | Change | Result |",
        "| --- | ---: | ---: | ---: | --- |",
    ]
    for name in sorted(baseline.keys() | current.keys()):
        a, b = baseline.get(name), current.get(name)
        delta, status = compare(a, b)
        safe = html.escape(name).replace("|", "&#124;").replace("\n", " ")
        lines.append(f"| <code>{safe}</code> | {duration(a)} | {duration(b)} | {delta} | {status} |")
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    print(report(args.base, args.candidate))
