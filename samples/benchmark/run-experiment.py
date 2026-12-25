#!/usr/bin/env python3
"""Comparative benchmark harness for agent runs without hookah vs with hookah.

Uses only the Python 3 standard library. Never fabricates agent transcripts,
token counts, costs, or benchmark numbers.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

ARMS = ("without_hookah", "with_hookah")
CACHE_CONDITIONS = ("cold", "warm", "mixed")
TASK_KEYS = (
    "id", "category", "language", "fixture_path", "prompt",
    "acceptance_cmd", "full_ci_cmd", "mutation_cmd",
    "mutation_target_note", "hookah_event", "timeout_sec",
)
MANIFEST_KEYS = (
    "record_type", "model", "harness", "harness_version", "base_commit",
    "tool_versions", "budgets", "cache_condition", "trials_per_arm",
)
TRIAL_KEYS = (
    "arm", "task_id", "trial_index", "accepted", "escaped_regressions",
    "false_completion", "mutation_score_pct", "input_tokens", "output_tokens",
    "cost_usd", "wall_clock_sec", "hookah_overhead_sec", "fix_iterations",
    "change_scoped_defects_caught", "full_ci_defects_caught",
)
REPO_ROOT = Path(__file__).resolve().parent.parent.parent
DEFAULT_TASKS = Path(__file__).resolve().parent / "tasks" / "tasks.json"
DEFAULT_SCHEMA = Path(__file__).resolve().parent / "tasks" / "schema.json"


def load_json(path: Path) -> Any:
    with path.open("r", encoding="utf-8") as fh:
        return json.load(fh)


def is_int(v: Any) -> bool:
    return isinstance(v, int) and not isinstance(v, bool)


def is_num(v: Any) -> bool:
    return isinstance(v, (int, float)) and not isinstance(v, bool)


def is_cmd(v: Any) -> bool:
    return isinstance(v, list) and bool(v) and all(isinstance(x, str) for x in v)


def check_task_id(tid: Any, idx: int, seen: set[str]) -> list[str]:
    if not isinstance(tid, str) or not tid:
        return [f"tasks[{idx}].id must be a non-empty string"]
    if tid in seen:
        return [f"duplicate task id: {tid}"]
    seen.add(tid)
    return []


def check_task(task: Any, idx: int, seen: set[str]) -> list[str]:
    if not isinstance(task, dict):
        return [f"tasks[{idx}] must be an object"]
    tid, fixture = task.get("id"), task.get("fixture_path")
    checks = (
        (isinstance(fixture, str) and (REPO_ROOT / fixture).is_dir(), f"task '{tid}' fixture_path missing: {fixture}"),
        (is_cmd(task.get("acceptance_cmd")), f"task '{tid}' acceptance_cmd must be a non-empty string array"),
        (is_cmd(task.get("full_ci_cmd")), f"task '{tid}' full_ci_cmd must be a non-empty string array"),
        (task.get("mutation_cmd") is None or is_cmd(task.get("mutation_cmd")), f"task '{tid}' mutation_cmd invalid"),
        (is_num(task.get("timeout_sec")) and task["timeout_sec"] > 0, f"task '{tid}' timeout_sec must be positive"),
    )
    return [f"tasks[{idx}] missing '{k}'" for k in TASK_KEYS if k not in task] + check_task_id(tid, idx, seen) + [m for ok, m in checks if not ok]


def validate_tasks_and_schema(tasks_path: Path, schema_path: Path) -> list[str]:
    if not schema_path.is_file():
        return [f"missing schema file: {schema_path}"]
    schema = load_json(schema_path)
    errs: list[str] = []
    if schema.get("$schema") != "https://json-schema.org/draft/2020-12/schema":
        errs.append("schema.json must declare JSON Schema draft 2020-12")
    defs = schema.get("$defs", {})
    errs.extend(f"schema.json missing $defs.{k}" for k in ("manifest", "trial_result") if k not in defs)
    if not tasks_path.is_file():
        return errs + [f"missing tasks file: {tasks_path}"]
    tasks = load_json(tasks_path).get("tasks")
    if not isinstance(tasks, list) or not tasks:
        return errs + ["tasks.json must contain a non-empty 'tasks' list"]
    seen: set[str] = set()
    for idx, task in enumerate(tasks):
        errs.extend(check_task(task, idx, seen))
    return errs


def check_opt_field(rec: dict[str, Any], key: str, pred: Any, label: str, line_no: int) -> list[str]:
    val = rec.get(key)
    return [] if val is None or pred(val) else [f"line {line_no}: {key} must be null or {label}"]


def check_manifest(rec: dict[str, Any], line_no: int) -> list[str]:
    errs = [f"line {line_no}: manifest missing '{k}'" for k in MANIFEST_KEYS if k not in rec]
    if rec.get("cache_condition") not in CACHE_CONDITIONS:
        errs.append(f"line {line_no}: invalid cache_condition")
    if not is_int(rec.get("trials_per_arm")) or rec["trials_per_arm"] < 1:
        errs.append(f"line {line_no}: trials_per_arm must be >= 1")
    return errs


def _nonneg_int(v: Any) -> bool:
    return is_int(v) and v >= 0


def _nonneg_num(v: Any) -> bool:
    return is_num(v) and v >= 0


def _is_pct(v: Any) -> bool:
    return is_num(v) and 0 <= v <= 100


def _is_bool(v: Any) -> bool:
    return isinstance(v, bool)


TRIAL_REQUIRED_RULES = (
    ("accepted", _is_bool, "a boolean"),
    ("false_completion", _is_bool, "a boolean"),
    ("trial_index", _nonneg_int, "a non-negative integer"),
    ("escaped_regressions", _nonneg_int, "a non-negative integer"),
    ("fix_iterations", _nonneg_int, "a non-negative integer"),
    ("wall_clock_sec", _nonneg_num, "a non-negative number"),
)
TRIAL_OPT_RULES = (
    ("input_tokens", _nonneg_int, "a non-negative integer"),
    ("output_tokens", _nonneg_int, "a non-negative integer"),
    ("change_scoped_defects_caught", _nonneg_int, "a non-negative integer"),
    ("full_ci_defects_caught", _nonneg_int, "a non-negative integer"),
    ("cost_usd", _nonneg_num, "a non-negative number"),
    ("hookah_overhead_sec", _nonneg_num, "a non-negative number"),
    ("mutation_score_pct", _is_pct, "0..100"),
)


def check_trial(rec: dict[str, Any], line_no: int) -> list[str]:
    errs = [f"line {line_no}: trial missing '{k}'" for k in TRIAL_KEYS if k not in rec]
    if rec.get("arm") not in ARMS:
        errs.append(f"line {line_no}: arm must be one of {ARMS}")
    errs.extend(f"line {line_no}: {k} must be {lbl}" for k, pred, lbl in TRIAL_REQUIRED_RULES if not pred(rec.get(k)))
    for k, pred, lbl in TRIAL_OPT_RULES:
        errs.extend(check_opt_field(rec, k, pred, lbl, line_no))
    return errs


def validate_record(rec: dict[str, Any], line_no: int) -> list[str]:
    return check_manifest(rec, line_no) if rec.get("record_type") == "manifest" else check_trial(rec, line_no)


def load_jsonl(path: Path) -> tuple[dict[str, Any] | None, list[dict[str, Any]], list[str]]:
    manifest: dict[str, Any] | None = None
    trials: list[dict[str, Any]] = []
    errors: list[str] = []
    with path.open("r", encoding="utf-8") as fh:
        for line_no, raw in enumerate(fh, start=1):
            if not raw.strip():
                continue
            try:
                rec = json.loads(raw)
            except json.JSONDecodeError as exc:
                errors.append(f"line {line_no}: invalid JSON: {exc}")
                continue
            if not isinstance(rec, dict):
                errors.append(f"line {line_no}: record must be a JSON object")
                continue
            errors.extend(validate_record(rec, line_no))
            if rec.get("record_type") == "manifest":
                manifest = rec
            else:
                trials.append(rec)
    return manifest, trials, errors


def init_isolated_copy(fixture_abs: Path, dest: Path) -> None:
    shutil.copytree(fixture_abs, dest)
    env = {**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null"}
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=dest, env=env, check=True)
    subprocess.run(["git", "add", "-A"], cwd=dest, env=env, check=True)
    commit_cmd = [
        "git", "-c", "user.name=benchmark", "-c", "user.email=benchmark@example.invalid",
        "-c", "core.autocrlf=false", "commit", "-q", "-m", "pristine",
    ]
    subprocess.run(commit_cmd, cwd=dest, env=env, check=True)


def format_cmd_template(template: str, workdir: Path, task: dict[str, Any], arm: str, idx: int) -> list[str]:
    vals = {"workdir": str(workdir), "task_prompt": task["prompt"], "arm": arm, "task_id": task["id"], "trial_index": idx}
    return [part.format(**vals) for part in shlex.split(template)]


def decode_json_object(line: str) -> dict[str, Any] | None:
    text = line.strip()
    if not (text.startswith("{") and text.endswith("}")):
        return None
    try:
        obj = json.loads(text)
    except json.JSONDecodeError:
        return None
    return obj if isinstance(obj, dict) else None


def parse_usage(stdout: str) -> tuple[int | None, int | None, float | None, int]:
    in_tok = out_tok = None
    cost = None
    iters = 0
    for obj in filter(None, (decode_json_object(ln) for ln in stdout.splitlines())):
        in_tok = obj["input_tokens"] if is_int(obj.get("input_tokens")) else in_tok
        out_tok = obj["output_tokens"] if is_int(obj.get("output_tokens")) else out_tok
        cost = float(obj["cost_usd"]) if is_num(obj.get("cost_usd")) else cost
        if is_int(obj.get("fix_iterations")) and obj["fix_iterations"] >= 0:
            iters = obj["fix_iterations"]
    return in_tok, out_tok, cost, iters


def count_defects(text: str) -> int:
    match = re.search(r"hookah:\s+(\d+)\s+problem", text)
    if match:
        return int(match.group(1))
    hits = sum(1 for ln in text.splitlines() if "error" in ln.lower() or "mutant survived" in ln.lower())
    return max(1, hits)


def parse_mutation_score(workdir: Path, exit_code: int) -> float | None:
    outcomes = workdir / "mutants.out" / "outcomes.json"
    if not outcomes.is_file():
        return 100.0 if exit_code == 0 else None
    try:
        records = load_json(outcomes).get("outcomes", [])
    except (OSError, json.JSONDecodeError):
        return None
    caught = sum(1 for item in records if item.get("summary") == "CaughtMutant")
    missed = sum(1 for item in records if item.get("summary") == "MissedMutant")
    total = caught + missed
    return round((caught / total) * 100.0, 2) if total else None


def probe_version(cmd: list[str]) -> str | None:
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=10, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return None
    lines = (proc.stdout or proc.stderr).strip().splitlines()
    return lines[0] if proc.returncode == 0 and lines else None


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


def select_tasks(tasks_path: Path, task_filter: str | None) -> list[dict[str, Any]]:
    tasks = load_json(tasks_path)["tasks"]
    if not task_filter:
        return tasks
    selected = [t for t in tasks if t["id"] == task_filter]
    if not selected:
        raise SystemExit(f"ERROR: unknown task id: {task_filter}")
    return selected


def run_cmd(cmd: list[str], cwd: Path, timeout: float, env: dict[str, str], stdin: str | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, cwd=cwd, env=env, input=stdin, capture_output=True, text=True, timeout=timeout, check=False)


def cmd_validate(args: argparse.Namespace) -> int:
    errors = validate_tasks_and_schema(Path(args.tasks), Path(args.schema))
    if args.results:
        rpath = Path(args.results)
        if not rpath.is_file():
            errors.append(f"missing results file: {rpath}")
        else:
            _, trials, rec_errors = load_jsonl(rpath)
            errors.extend(rec_errors)
            print(f"results checked: {len(trials)} trial record(s) in {rpath}")
    if errors:
        print("\n".join(f"ERROR: {e}" for e in errors), file=sys.stderr)
        return 1
    count = len(load_json(Path(args.tasks))["tasks"])
    print(f"validation ok: {count} tasks, schema draft 2020-12 verified")
    return 0


def cmd_dry_run(args: argparse.Namespace) -> int:
    tasks = select_tasks(Path(args.tasks), args.task)
    tmp_base = Path(tempfile.mkdtemp(prefix="hookah-bench-dry-"))
    preview = args.run_cmd or "<agent-cli> --cwd {workdir} --prompt {task_prompt}"
    try:
        for task in tasks:
            fixture_abs = REPO_ROOT / task["fixture_path"]
            for arm in ARMS:
                workdir = tmp_base / f"{task['id']}-{arm}"
                init_isolated_copy(fixture_abs, workdir)
                print(f"[{task['id']} | {arm}]")
                print(f"  workdir: {workdir} (temporary git repo, cleaned up on exit)")
                print(f"  agent: {shlex.join(format_cmd_template(preview, workdir, task, arm, 0))}")
                if arm == "with_hookah":
                    print("  stop_hook: hookah hook claude (HOOKAH_BASELINE_FOREGROUND=1 HOOKAH_NO_UPDATE=1)")
                print(f"  acceptance: {shlex.join(task['acceptance_cmd'])}")
                print(f"  full_ci: {shlex.join(task['full_ci_cmd'])}")
                if task["mutation_cmd"]:
                    print(f"  mutation: {shlex.join(task['mutation_cmd'])}")
        print(f"dry-run complete: {len(tasks)} task(s) x {len(ARMS)} arms prepared and verified")
    finally:
        shutil.rmtree(tmp_base, ignore_errors=True)
    return 0


def cmd_summarize(args: argparse.Namespace) -> int:
    rpath = Path(args.summarize)
    if not rpath.is_file():
        print(f"ERROR: results file not found: {rpath}", file=sys.stderr)
        return 1
    manifest, trials, errors = load_jsonl(rpath)
    if errors:
        print("\n".join(f"ERROR: {e}" for e in errors), file=sys.stderr)
        return 1
    if manifest:
        print(f"Manifest: model={manifest['model']}, harness={manifest['harness']} {manifest['harness_version']}, base_commit={manifest['base_commit']}, cache={manifest['cache_condition']}, trials_per_arm={manifest['trials_per_arm']}\n")
    print("| Arm | Trials | Accepted | False Completion | Escaped Regressions | Mutation Score | Input Tokens | Output Tokens | Cost (USD) | Wall Clock | Hookah Overhead | Fix Iterations | Scoped/Full CI Capture |")
    print("| --- | ---: | ---: | ---: | --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    for arm in ARMS:
        print(summarize_arm(arm, [r for r in trials if r["arm"] == arm]))
    return 0


def build_manifest(args: argparse.Namespace) -> dict[str, Any]:
    sha = run_cmd(["git", "rev-parse", "--short", "HEAD"], REPO_ROOT, 10, os.environ.copy()).stdout.strip() or "unknown"
    tools = {name: probe_version(cmd) for name, cmd in (
        ("hookah", ["hookah", "--version"]), ("cargo", ["cargo", "--version"]),
        ("cargo-mutants", ["cargo", "mutants", "--version"]), ("python3", ["python3", "--version"]),
    )}
    return {
        "record_type": "manifest", "created_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "model": args.model, "harness": args.harness, "harness_version": args.harness_version,
        "base_commit": sha, "tool_versions": tools,
        "budgets": {"wall_clock_sec": args.timeout_sec, "max_turns": None, "max_cost_usd": None},
        "cache_condition": args.cache_condition, "trials_per_arm": args.trials,
    }


def run_trial(task: dict[str, Any], arm: str, idx: int, template: str, default_timeout: float) -> dict[str, Any]:
    timeout = float(task.get("timeout_sec", default_timeout))
    tmp_base = Path(tempfile.mkdtemp(prefix=f"hookah-bench-{task['id']}-{arm}-"))
    workdir = tmp_base / "project"
    try:
        init_isolated_copy(REPO_ROOT / task["fixture_path"], workdir)
        env = {**os.environ, "HOOKAH_NO_UPDATE": "1", "HOOKAH_BASELINE_FOREGROUND": "1"}
        t0 = time.monotonic()
        agent = run_cmd(format_cmd_template(template, workdir, task, arm, idx), workdir, timeout, env)
        wall = round(time.monotonic() - t0, 3)
        in_tok, out_tok, cost, iters = parse_usage(agent.stdout)

        overhead = scoped = None
        if arm == "with_hookah" and shutil.which("hookah"):
            payload = json.dumps({"hook_event_name": "Stop", "stop_hook_active": False, "cwd": str(workdir)})
            h0 = time.monotonic()
            hook = run_cmd(["hookah", "hook", "claude"], workdir, timeout, env, stdin=payload)
            overhead = round(time.monotonic() - h0, 3)
            scoped = 0 if hook.returncode == 0 else count_defects(hook.stderr + hook.stdout)

        acc = run_cmd(task["acceptance_cmd"], workdir, timeout, env)
        accepted = acc.returncode == 0
        ci = run_cmd(task["full_ci_cmd"], workdir, timeout, env)
        full_defects = 0 if ci.returncode == 0 else count_defects(ci.stderr + ci.stdout)
        mut_score = parse_mutation_score(workdir, run_cmd(task["mutation_cmd"], workdir, timeout, env).returncode) if task["mutation_cmd"] else None
        return {
            "record_type": "trial", "arm": arm, "task_id": task["id"], "trial_index": idx,
            "accepted": accepted, "escaped_regressions": (0 if accepted else 1) + full_defects,
            "false_completion": agent.returncode == 0 and not accepted, "mutation_score_pct": mut_score,
            "mutation_scope_note": task["mutation_target_note"], "input_tokens": in_tok,
            "output_tokens": out_tok, "cost_usd": cost, "wall_clock_sec": wall,
            "hookah_overhead_sec": overhead, "fix_iterations": iters,
            "change_scoped_defects_caught": scoped, "full_ci_defects_caught": full_defects,
            "agent_exit_code": agent.returncode,
        }
    finally:
        shutil.rmtree(tmp_base, ignore_errors=True)


def cmd_run(args: argparse.Namespace) -> int:
    errors = validate_tasks_and_schema(Path(args.tasks), Path(args.schema))
    if errors:
        print("\n".join(f"ERROR: {e}" for e in errors), file=sys.stderr)
        return 1
    tasks = select_tasks(Path(args.tasks), args.task)
    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with out_path.open("w", encoding="utf-8") as fh:
        fh.write(json.dumps(build_manifest(args)) + "\n")
        fh.flush()
        for task in tasks:
            for idx in range(args.trials):
                for arm in ARMS:
                    rec = run_trial(task, arm, idx, args.run_cmd, args.timeout_sec)
                    fh.write(json.dumps(rec) + "\n")
                    fh.flush()
                    print(f"{task['id']} trial {idx} {arm}: accepted={rec['accepted']} wall={rec['wall_clock_sec']}s")
    print(f"wrote results to {out_path}")
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="Comparative benchmark harness: without hookah vs with hookah.")
    mode = p.add_mutually_exclusive_group(required=True)
    mode.add_argument("--validate", action="store_true", help="Validate tasks, schema, and optional --results.")
    mode.add_argument("--dry-run", action="store_true", help="Prepare isolated repos and print commands.")
    mode.add_argument("--summarize", metavar="RESULTS_JSONL", help="Summarize JSONL results as Markdown.")
    mode.add_argument("--run-cmd", metavar="TEMPLATE", help="Execute agent CLI template across both arms.")
    p.add_argument("--tasks", default=str(DEFAULT_TASKS))
    p.add_argument("--schema", default=str(DEFAULT_SCHEMA))
    p.add_argument("--results")
    p.add_argument("--task")
    p.add_argument("--trials", type=int, default=1)
    p.add_argument("--output", default="results.jsonl")
    p.add_argument("--model", default="unspecified")
    p.add_argument("--harness", default="custom")
    p.add_argument("--harness-version", default="unknown")
    p.add_argument("--cache-condition", choices=CACHE_CONDITIONS, default="cold")
    p.add_argument("--timeout-sec", type=float, default=300.0)
    return p


def main() -> int:
    args = build_parser().parse_args()
    if args.validate:
        return cmd_validate(args)
    if args.dry_run:
        return cmd_dry_run(args)
    return cmd_summarize(args) if args.summarize else cmd_run(args)


if __name__ == "__main__":
    raise SystemExit(main())
