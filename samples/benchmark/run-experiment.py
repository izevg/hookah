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
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

from summarize import render_summary
from validate import is_int, is_num, validate_record_against_schema

ARMS = ("without_hookah", "with_hookah")
CACHE_CONDITIONS = ("cold", "warm", "mixed")
TASK_KEYS = (
    "id", "category", "language", "fixture_path", "prompt",
    "acceptance_cmd", "full_ci_cmd", "mutation_cmd",
    "mutation_target_note", "hookah_event", "timeout_sec",
)
REPO_ROOT = Path(__file__).resolve().parent.parent.parent
DEFAULT_TASKS = Path(__file__).resolve().parent / "tasks" / "tasks.json"
DEFAULT_SCHEMA = Path(__file__).resolve().parent / "tasks" / "schema.json"
DEFAULT_TIMEOUT_SEC = 300.0


def load_json(path: Path) -> Any:
    with path.open("r", encoding="utf-8") as fh:
        return json.load(fh)


def is_cmd(v: Any) -> bool:
    return isinstance(v, list) and bool(v) and all(isinstance(x, str) for x in v)


def check_task_id(tid: Any, idx: int, seen: set[str]) -> list[str]:
    if not isinstance(tid, str) or not tid:
        return [f"tasks[{idx}].id must be a non-empty string"]
    if tid in seen:
        return [f"duplicate task id: {tid}"]
    seen.add(tid)
    return []


def check_setup_cmds(cmds: Any, tid: Any) -> list[str]:
    if cmds is None:
        return []
    if not isinstance(cmds, list) or not all(is_cmd(item) for item in cmds):
        return [f"task '{tid}' setup_cmds must be a list of non-empty string arrays"]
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
    missing = [f"tasks[{idx}] missing '{k}'" for k in TASK_KEYS if k not in task]
    return missing + check_task_id(tid, idx, seen) + check_setup_cmds(task.get("setup_cmds"), tid) + [m for ok, m in checks if not ok]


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


def load_jsonl(path: Path, schema: dict[str, Any]) -> tuple[dict[str, Any] | None, list[dict[str, Any]], list[str]]:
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
            errors.extend(validate_record_against_schema(rec, schema, line_no))
            if rec.get("record_type") == "manifest":
                manifest = rec
            elif rec.get("record_type") == "trial":
                trials.append(rec)
    return manifest, trials, errors


def init_isolated_copy(fixture_abs: Path, dest: Path, setup_cmds: list[list[str]] | None = None) -> None:
    shutil.copytree(fixture_abs, dest)
    env = {**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null"}
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=dest, env=env, check=True)
    for cmd in setup_cmds or []:
        expanded = [part.replace("{repo_root}", str(REPO_ROOT)).replace("{workdir}", str(dest)) for part in cmd]
        subprocess.run(expanded, cwd=dest, env=env, check=True)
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


def _count_outcomes(records: list[Any]) -> tuple[int, int]:
    caught = sum(1 for item in records if isinstance(item, dict) and item.get("summary") == "CaughtMutant")
    missed = sum(1 for item in records if isinstance(item, dict) and item.get("summary") == "MissedMutant")
    return caught, missed


def parse_mutation_score(workdir: Path, exit_code: int | None) -> tuple[float | None, str | None]:
    outcomes = workdir / "mutants.out" / "outcomes.json"
    if not outcomes.is_file():
        return None, f"mutation outcomes unavailable (exit {exit_code})"
    try:
        payload = load_json(outcomes)
    except (OSError, json.JSONDecodeError):
        return None, "mutation outcomes unreadable"
    records = payload.get("outcomes", []) if isinstance(payload, dict) else None
    if not isinstance(records, list):
        return None, "mutation outcomes malformed"
    caught, missed = _count_outcomes(records)
    total = caught + missed
    if not total:
        return None, "mutation outcomes contained zero viable mutants"
    return round((caught / total) * 100.0, 2), None


def probe_version(cmd: list[str]) -> str | None:
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=10, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return None
    lines = (proc.stdout or proc.stderr).strip().splitlines()
    return lines[0] if proc.returncode == 0 and lines else None


def select_tasks(tasks_path: Path, task_filter: str | None) -> list[dict[str, Any]]:
    tasks = load_json(tasks_path)["tasks"]
    if not task_filter:
        return tasks
    selected = [t for t in tasks if t["id"] == task_filter]
    if not selected:
        raise SystemExit(f"ERROR: unknown task id: {task_filter}")
    return selected


def run_cmd_safe(
    cmd: list[str],
    cwd: Path,
    timeout: float,
    env: dict[str, str],
    phase: str,
    stdin: str | None = None,
) -> tuple[subprocess.CompletedProcess[str] | None, str | None]:
    try:
        proc = subprocess.run(cmd, cwd=cwd, env=env, input=stdin, capture_output=True, text=True, timeout=timeout, check=False)
        return proc, None
    except subprocess.TimeoutExpired:
        return None, f"timed out during {phase} phase (timeout={timeout:g}s)"
    except OSError as exc:
        return None, f"{phase} failed to start: {exc}"


def resolve_timeout(task: dict[str, Any], cli_timeout: float | None) -> float:
    return float(cli_timeout) if cli_timeout is not None else float(task.get("timeout_sec", DEFAULT_TIMEOUT_SEC))


def run_hook_phase(arm: str, workdir: Path, timeout: float, env: dict[str, str]) -> tuple[float | None, int | None, str | None]:
    if arm != "with_hookah" or not shutil.which("hookah"):
        return None, None, None
    payload = json.dumps({"hook_event_name": "Stop", "stop_hook_active": False, "cwd": str(workdir)})
    t0 = time.monotonic()
    proc, err = run_cmd_safe(["hookah", "hook", "claude"], workdir, timeout, env, "hookah_stop", stdin=payload)
    overhead = round(time.monotonic() - t0, 3)
    if proc is None:
        return overhead, None, err
    scoped = 0 if proc.returncode == 0 else count_defects(proc.stderr + proc.stdout)
    return overhead, scoped, None


def run_mutation_phase(task: dict[str, Any], workdir: Path, timeout: float, env: dict[str, str]) -> tuple[float | None, str | None]:
    if not task["mutation_cmd"]:
        return None, None
    proc, err = run_cmd_safe(task["mutation_cmd"], workdir, timeout, env, "mutation")
    if proc is None:
        return None, err
    return parse_mutation_score(workdir, proc.returncode)


def _append_note(notes: list[str], err: str | None) -> None:
    if err:
        notes.append(err)


def _eval_acceptance(task: dict[str, Any], workdir: Path, timeout: float, env: dict[str, str]) -> tuple[bool, str | None]:
    acc, err = run_cmd_safe(task["acceptance_cmd"], workdir, timeout, env, "acceptance")
    return (acc is not None and acc.returncode == 0), err


def _eval_full_ci(task: dict[str, Any], workdir: Path, timeout: float, env: dict[str, str]) -> tuple[int | None, str | None]:
    ci, err = run_cmd_safe(task["full_ci_cmd"], workdir, timeout, env, "full_ci")
    if ci is None:
        return None, err
    return (0 if ci.returncode == 0 else count_defects(ci.stderr + ci.stdout)), err


def run_trial(task: dict[str, Any], arm: str, idx: int, template: str, cli_timeout: float | None) -> dict[str, Any]:
    timeout = resolve_timeout(task, cli_timeout)
    tmp_base = Path(tempfile.mkdtemp(prefix=f"hookah-bench-{task['id']}-{arm}-"))
    workdir = tmp_base / "project"
    notes: list[str] = []
    try:
        init_isolated_copy(REPO_ROOT / task["fixture_path"], workdir, task.get("setup_cmds"))
        env = {**os.environ, "HOOKAH_NO_UPDATE": "1", "HOOKAH_BASELINE_FOREGROUND": "1"}
        t0 = time.monotonic()
        agent, agent_err = run_cmd_safe(format_cmd_template(template, workdir, task, arm, idx), workdir, timeout, env, "agent")
        wall = round(time.monotonic() - t0, 3)
        _append_note(notes, agent_err)
        in_tok, out_tok, cost, iters = parse_usage(agent.stdout) if agent else (None, None, None, 0)

        overhead, scoped, hook_err = run_hook_phase(arm, workdir, timeout, env)
        _append_note(notes, hook_err)
        accepted, acc_err = _eval_acceptance(task, workdir, timeout, env)
        _append_note(notes, acc_err)
        full_defects, ci_err = _eval_full_ci(task, workdir, timeout, env)
        _append_note(notes, ci_err)
        mut_score, mut_err = run_mutation_phase(task, workdir, timeout, env)
        _append_note(notes, mut_err)

        agent_code = agent.returncode if agent is not None else -1
        record: dict[str, Any] = {
            "record_type": "trial", "arm": arm, "task_id": task["id"], "trial_index": idx,
            "accepted": accepted, "escaped_regressions": (0 if accepted else 1) + (full_defects or 0),
            "false_completion": agent_code == 0 and not accepted, "mutation_score_pct": mut_score,
            "mutation_scope_note": task["mutation_target_note"], "input_tokens": in_tok,
            "output_tokens": out_tok, "cost_usd": cost, "wall_clock_sec": wall,
            "timeout_sec": timeout, "hookah_overhead_sec": overhead, "fix_iterations": iters,
            "change_scoped_defects_caught": scoped, "full_ci_defects_caught": full_defects,
            "agent_exit_code": agent_code,
        }
        if notes:
            record["notes"] = "; ".join(notes)
        return record
    finally:
        shutil.rmtree(tmp_base, ignore_errors=True)


def build_manifest(args: argparse.Namespace, effective_budget: float) -> dict[str, Any]:
    proc, _ = run_cmd_safe(["git", "rev-parse", "--short", "HEAD"], REPO_ROOT, 10, os.environ.copy(), "git")
    sha = proc.stdout.strip() if proc and proc.stdout.strip() else "unknown"
    tools = {name: probe_version(cmd) for name, cmd in (
        ("hookah", ["hookah", "--version"]), ("cargo", ["cargo", "--version"]),
        ("cargo-mutants", ["cargo", "mutants", "--version"]), ("python3", ["python3", "--version"]),
    )}
    return {
        "record_type": "manifest", "created_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "model": args.model, "harness": args.harness, "harness_version": args.harness_version,
        "base_commit": sha, "tool_versions": tools,
        "budgets": {"wall_clock_sec": effective_budget, "max_turns": None, "max_cost_usd": None},
        "cache_condition": args.cache_condition, "trials_per_arm": args.trials,
    }


def cmd_validate(args: argparse.Namespace) -> int:
    schema_path = Path(args.schema)
    errors = validate_tasks_and_schema(Path(args.tasks), schema_path)
    if args.results:
        rpath = Path(args.results)
        if not rpath.is_file():
            errors.append(f"missing results file: {rpath}")
        elif schema_path.is_file():
            _, trials, rec_errors = load_jsonl(rpath, load_json(schema_path))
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
                init_isolated_copy(fixture_abs, workdir, task.get("setup_cmds"))
                print(f"[{task['id']} | {arm}] timeout={resolve_timeout(task, args.timeout_sec):g}s")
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
    manifest, trials, errors = load_jsonl(rpath, load_json(Path(args.schema)))
    if errors:
        print("\n".join(f"ERROR: {e}" for e in errors), file=sys.stderr)
        return 1
    print(render_summary(manifest, trials, ARMS))
    return 0


def cmd_run(args: argparse.Namespace) -> int:
    errors = validate_tasks_and_schema(Path(args.tasks), Path(args.schema))
    if errors:
        print("\n".join(f"ERROR: {e}" for e in errors), file=sys.stderr)
        return 1
    if args.timeout_sec is not None and args.timeout_sec <= 0:
        print("ERROR: --timeout-sec must be positive", file=sys.stderr)
        return 1
    tasks = select_tasks(Path(args.tasks), args.task)
    budget = float(args.timeout_sec) if args.timeout_sec is not None else max(float(t["timeout_sec"]) for t in tasks)
    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with out_path.open("w", encoding="utf-8") as fh:
        fh.write(json.dumps(build_manifest(args, budget)) + "\n")
        fh.flush()
        for task in tasks:
            for idx in range(args.trials):
                for arm in ARMS:
                    rec = run_trial(task, arm, idx, args.run_cmd, args.timeout_sec)
                    fh.write(json.dumps(rec) + "\n")
                    fh.flush()
                    print(f"{task['id']} trial {idx} {arm}: accepted={rec['accepted']} wall={rec['wall_clock_sec']}s timeout={rec['timeout_sec']}s")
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
    p.add_argument("--timeout-sec", type=float, default=None, help="Override per-task timeout_sec for all phases.")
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
