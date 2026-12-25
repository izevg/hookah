"""Strict JSON Schema subset validator for comparative benchmark records."""

from __future__ import annotations

import math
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
