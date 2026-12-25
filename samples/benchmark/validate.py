"""Strict JSON Schema subset validator for comparative benchmark records."""

from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path
from typing import Any


def is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def is_num(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def matches_type(value: Any, expected: str) -> bool:
    checks = {
        "null": value is None,
        "boolean": isinstance(value, bool),
        "integer": is_int(value),
        "number": is_num(value),
        "string": isinstance(value, str),
        "array": isinstance(value, list),
        "object": isinstance(value, dict),
    }
    return checks.get(expected, False)


def _check_numeric_bounds(value: Any, rule: dict[str, Any], path: str) -> list[str]:
    if not is_num(value):
        return []
    bounds = (
        ("minimum", lambda v, b: v < b, ">="),
        ("maximum", lambda v, b: v > b, "<="),
        ("exclusiveMinimum", lambda v, b: v <= b, ">"),
    )
    return [f"{path}: must be {op} {rule[k]}, got {value}" for k, fails, op in bounds if k in rule and fails(value, rule[k])]


def _check_scalar(value: Any, rule: dict[str, Any], path: str) -> list[str]:
    errs: list[str] = []
    if "const" in rule and value != rule["const"]:
        errs.append(f"{path}: expected constant {rule['const']!r}, got {value!r}")
    if "enum" in rule and value not in rule["enum"]:
        errs.append(f"{path}: expected one of {rule['enum']!r}, got {value!r}")
    if isinstance(value, str) and "minLength" in rule and len(value) < rule["minLength"]:
        errs.append(f"{path}: must have length >= {rule['minLength']}")
    errs.extend(_check_numeric_bounds(value, rule, path))
    return errs


def _check_object(value: dict[str, Any], rule: dict[str, Any], defs: dict[str, Any], path: str) -> list[str]:
    errs: list[str] = []
    if "minProperties" in rule and len(value) < rule["minProperties"]:
        errs.append(f"{path}: must contain at least {rule['minProperties']} properties")
    for req in rule.get("required", ()):
        if req not in value:
            errs.append(f"{path}: missing required property '{req}'")
    props = rule.get("properties", {})
    addl = rule.get("additionalProperties", True)
    for key, item in value.items():
        child = f"{path}.{key}"
        if key in props:
            errs.extend(validate_against_rule(item, props[key], defs, child))
        elif addl is False:
            errs.append(f"{path}: unexpected property '{key}'")
        elif isinstance(addl, dict):
            errs.extend(validate_against_rule(item, addl, defs, child))
    return errs


def validate_against_rule(value: Any, rule: dict[str, Any], defs: dict[str, Any], path: str) -> list[str]:
    if "$ref" in rule:
        ref_name = rule["$ref"].removeprefix("#/$defs/")
        return validate_against_rule(value, defs[ref_name], defs, path)
    if "type" in rule:
        allowed = rule["type"] if isinstance(rule["type"], list) else [rule["type"]]
        if not any(matches_type(value, t) for t in allowed):
            return [f"{path}: expected type {'|'.join(allowed)}, got {type(value).__name__}"]
    errs = _check_scalar(value, rule, path)
    if isinstance(value, dict):
        errs.extend(_check_object(value, rule, defs, path))
    return errs


def validate_record_against_schema(rec: dict[str, Any], schema: dict[str, Any], line_no: int) -> list[str]:
    defs = schema.get("$defs", {})
    record_type = rec.get("record_type")
    if record_type == "manifest":
        return validate_against_rule(rec, defs["manifest"], defs, f"line {line_no}")
    if record_type == "trial":
        return validate_against_rule(rec, defs["trial_result"], defs, f"line {line_no}")
    return [f"line {line_no}: record_type must be 'manifest' or 'trial', got {record_type!r}"]


def _valid_manifest() -> dict[str, Any]:
    return {
        "record_type": "manifest",
        "created_at": "2026-01-01T00:00:00+00:00",
        "model": "test-model",
        "harness": "claude-code",
        "harness_version": "1.0.0",
        "base_commit": "abc1234",
        "tool_versions": {"hookah": "0.8.0", "cargo": "1.86.0"},
        "budgets": {"wall_clock_sec": 300, "max_turns": None, "max_cost_usd": None},
        "cache_condition": "cold",
        "trials_per_arm": 1,
    }


def _valid_trial() -> dict[str, Any]:
    return {
        "record_type": "trial",
        "arm": "with_hookah",
        "task_id": "rust-boundary-weak-tests",
        "trial_index": 0,
        "accepted": True,
        "escaped_regressions": 0,
        "false_completion": False,
        "mutation_score_pct": 100.0,
        "mutation_scope_note": "all viable mutants",
        "input_tokens": 1000,
        "output_tokens": 250,
        "cost_usd": 0.05,
        "wall_clock_sec": 12.5,
        "timeout_sec": 300,
        "hookah_overhead_sec": 0.8,
        "fix_iterations": 1,
        "change_scoped_defects_caught": 0,
        "full_ci_defects_caught": 0,
        "agent_exit_code": 0,
    }


def _self_test_cases() -> list[tuple[str, dict[str, Any], bool, str]]:
    manifest = _valid_manifest()
    trial = _valid_trial()
    trial_no_arm = {k: v for k, v in trial.items() if k != "arm"}
    return [
        ("valid_manifest", manifest, True, ""),
        ("valid_trial", trial, True, ""),
        ("empty_model", {**manifest, "model": ""}, False, "length >= 1"),
        ("tool_versions_list", {**manifest, "tool_versions": []}, False, "expected type object"),
        ("budgets_empty", {**manifest, "budgets": {}}, False, "missing required property 'wall_clock_sec'"),
        ("unknown_property", {**manifest, "extra": True}, False, "unexpected property 'extra'"),
        ("missing_arm", trial_no_arm, False, "missing required property 'arm'"),
        ("bool_trial_index", {**trial, "trial_index": True}, False, "expected type integer"),
        ("non_bool_accepted", {**trial, "accepted": "yes"}, False, "expected type boolean"),
        ("mutation_score_over_100", {**trial, "mutation_score_pct": 100.5}, False, "must be <= 100"),
    ]


def _check_case(
    schema: dict[str, Any],
    name: str,
    record: dict[str, Any],
    expect_valid: bool,
    needle: str,
) -> str | None:
    errs = validate_record_against_schema(record, schema, 1)
    if expect_valid:
        return None if not errs else f"{name}: expected pass, got {errs}"
    joined = "\n".join(errs)
    if not errs or needle not in joined:
        return f"{name}: expected error containing {needle!r}, got {errs}"
    return None


def run_self_test(schema_path: Path | None = None) -> int:
    path = schema_path or Path(__file__).resolve().parent / "tasks" / "schema.json"
    schema = json.loads(path.read_text(encoding="utf-8"))
    cases = _self_test_cases()
    failures = [
        err
        for name, record, expect_valid, needle in cases
        if (err := _check_case(schema, name, record, expect_valid, needle)) is not None
    ]
    if failures:
        print("\n".join(f"FAIL: {item}" for item in failures), file=sys.stderr)
        return 1
    print(f"self-test ok: {len(cases)} schema cases verified")
    return 0


def _main() -> int:
    parser = argparse.ArgumentParser(description="Strict JSON Schema validator self-tests.")
    parser.add_argument("--self-test", action="store_true", required=True, help="Run schema regression cases.")
    parser.add_argument("--schema", default=None, help="Optional path to schema.json.")
    args = parser.parse_args()
    schema_path = Path(args.schema) if args.schema else None
    return run_self_test(schema_path)


if __name__ == "__main__":
    raise SystemExit(_main())
