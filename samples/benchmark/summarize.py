"""Markdown distribution summary helpers for comparative benchmark JSONL results."""

from __future__ import annotations

import statistics
from typing import Any

HEADER = (
    "| Arm | Trials | Accepted | False Completion | Escaped Regressions | Mutation Score | "
    "Input Tokens | Output Tokens | Cost (USD) | Wall Clock | Hookah Overhead | "
    "Fix Iterations | Scoped/Full CI Capture |"
)
SEPARATOR = "| --- | ---: | ---: | ---: | --- | --- | --- | --- | --- | --- | --- | --- | --- |"


def fmt_dist(values: list[float], suffix: str = "", prefix: str = "", digits: int = 2) -> str:
    if not values:
        return "n/a"
    med, lo, hi = statistics.median(values), min(values), max(values)
    out = f"{prefix}{med:.{digits}f}{suffix} ({prefix}{lo:.{digits}f}-{prefix}{hi:.{digits}f}{suffix})"
    if len(values) >= 4:
        qs = statistics.quantiles(values, n=4)
        out += f", IQR {prefix}{qs[2] - qs[0]:.{digits}f}{suffix}"
    return out


def nums(rows: list[dict[str, Any]], key: str) -> list[float]:
    return [float(r[key]) for r in rows if r[key] is not None]


def capture_ratio(rows: list[dict[str, Any]]) -> str:
    paired = [
        (r["change_scoped_defects_caught"], r["full_ci_defects_caught"])
        for r in rows
        if r["change_scoped_defects_caught"] is not None and r["full_ci_defects_caught"] is not None
    ]
    total_full = sum(full for _, full in paired)
    if not total_full:
        return "n/a"
    total_scoped = sum(scoped for scoped, _ in paired)
    return f"{total_scoped / total_full * 100:.1f}% ({total_scoped}/{total_full})"


def summarize_arm(arm: str, rows: list[dict[str, Any]]) -> str:
    if not rows:
        return f"| {arm} | 0 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | n/a | n/a | n/a | n/a |"
    n = len(rows)
    acc = f"{sum(1 for r in rows if r['accepted']) / n * 100:.1f}%"
    fc = f"{sum(1 for r in rows if r['false_completion']) / n * 100:.1f}%"
    cells = [
        arm, str(n), acc, fc,
        fmt_dist(nums(rows, "escaped_regressions"), digits=1),
        fmt_dist(nums(rows, "mutation_score_pct"), suffix="%", digits=1),
        fmt_dist(nums(rows, "input_tokens"), digits=0),
        fmt_dist(nums(rows, "output_tokens"), digits=0),
        fmt_dist(nums(rows, "cost_usd"), prefix="$", digits=4),
        fmt_dist(nums(rows, "wall_clock_sec"), suffix="s", digits=2),
        fmt_dist(nums(rows, "hookah_overhead_sec"), suffix="s", digits=2),
        fmt_dist(nums(rows, "fix_iterations"), digits=1),
        capture_ratio(rows),
    ]
    return "| " + " | ".join(cells) + " |"


def render_summary(
    manifest: dict[str, Any] | None,
    trials: list[dict[str, Any]],
    arms: tuple[str, ...],
) -> str:
    lines: list[str] = []
    if manifest:
        lines.append(
            f"Manifest: model={manifest['model']}, harness={manifest['harness']} {manifest['harness_version']}, "
            f"base_commit={manifest['base_commit']}, cache={manifest['cache_condition']}, "
            f"trials_per_arm={manifest['trials_per_arm']}"
        )
        lines.append("")
    lines.extend([HEADER, SEPARATOR])
    lines.extend(summarize_arm(arm, [r for r in trials if r["arm"] == arm]) for arm in arms)
    return "\n".join(lines)
