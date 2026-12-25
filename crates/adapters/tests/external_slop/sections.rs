//! Section-level and framing parser invariants for `pyscn` and `polyscan`.

use std::path::Path;

use hookah_adapters::ecosystems::external_slop::{
    ExternalSlopParsed, POLYSCAN, PYSCN, parse_report,
};
use hookah_domain::finding::Severity;
use hookah_domain::project::Ecosystem;

use crate::parse::{output, project_at, tool};

fn parse_ok(ecosystem: Ecosystem, engine: &str, code: i32, stdout: &str) -> ExternalSlopParsed {
    let proj = project_at("/proj", ecosystem);
    parse_report(&proj, &tool(engine), &output(code, stdout, "")).unwrap()
}

fn parse_err(ecosystem: Ecosystem, engine: &str, code: i32, stdout: &str, stderr: &str) -> String {
    let proj = project_at("/proj", ecosystem);
    parse_report(&proj, &tool(engine), &output(code, stdout, stderr))
        .unwrap_err()
        .message()
        .to_owned()
}

#[test]
fn preamble_and_trailing_log_around_unindented_json_parses() {
    let stdout = "Analyzing project\n{\"summary\":{\"health_score\":88}}\nDone\n";

    let parsed = parse_ok(Ecosystem::Python, PYSCN, 0, stdout);

    assert_eq!(parsed.health_score, Some(88));
    assert!(parsed.findings.is_empty());
}

#[test]
fn preamble_before_indented_json_object_parses() {
    let parsed = parse_ok(
        Ecosystem::Python,
        PYSCN,
        0,
        "Log\n  {\"summary\":{\"health_score\":84}}\n",
    );

    assert_eq!(parsed.health_score, Some(84));
    assert!(parsed.findings.is_empty());
}

#[test]
fn trailing_json_fragment_after_json_object_maps_to_malformed_error() {
    let message = parse_err(
        Ecosystem::Python,
        PYSCN,
        0,
        "{\"summary\":{\"health_score\":88}}\n,\"extra\":1",
        "",
    );

    assert!(message.contains("malformed JSON"));
}

#[test]
fn exit_two_with_json_error_field_surfaces_error_message() {
    let message = parse_err(
        Ecosystem::Python,
        PYSCN,
        2,
        r#"{"error":"config failed"}"#,
        "",
    );

    assert_eq!(message, "pyscn analysis error (exit 2): config failed");
}

#[test]
fn exit_two_stderr_skips_trailing_blank_and_json_lines() {
    let message = parse_err(
        Ecosystem::Python,
        PYSCN,
        2,
        "",
        "Error: config broken\n{\"raw\": true}\n\n",
    );

    assert_eq!(
        message,
        "pyscn analysis error (exit 2): Error: config broken"
    );
}

#[test]
fn complexity_messages_distinguish_high_and_medium_levels_and_ignore_zero_line() {
    let json = r#"{
        "summary": {"health_score": 70},
        "complexity": {
            "functions": [
                {"name": "dispatch", "file_path": "/proj/pkg/a.py", "start_line": 3, "risk_level": "high", "metrics": {"complexity": 21}},
                {"name": "helper", "file_path": "/proj/pkg/a.py", "start_line": 0, "risk_level": "medium", "metrics": {"complexity": 12}}
            ]
        }
    }"#;

    let parsed = parse_ok(Ecosystem::Python, PYSCN, 0, json);

    assert_eq!(parsed.findings.len(), 2);
    assert_eq!(
        parsed.findings[0].message,
        "dispatch has high complexity (21)"
    );
    assert_eq!(parsed.findings[0].location.line, Some(3));
    assert_eq!(
        parsed.findings[1].message,
        "helper has medium complexity (12)"
    );
    assert_eq!(parsed.findings[1].location.line, None);
}

#[test]
fn clone_group_ignores_singletons_and_links_three_member_peers() {
    let json = r#"{
        "summary": {"health_score": 75},
        "clone": {
            "clone_groups": [
                {
                    "similarity": 1.0,
                    "clones": [
                        {"location": {"file_path": "/proj/src/only.ts", "start_line": 1}}
                    ]
                },
                {
                    "similarity": 1.0,
                    "clones": [
                        {"location": {"file_path": "/proj/src/a.ts", "start_line": 10}},
                        {"location": {"file_path": "/proj/src/b.ts", "start_line": 20}},
                        {"location": {"file_path": "/proj/src/c.ts", "start_line": 30}}
                    ]
                }
            ]
        }
    }"#;

    let parsed = parse_ok(Ecosystem::Node, POLYSCAN, 0, json);

    assert_eq!(parsed.findings.len(), 3);
    assert_eq!(
        parsed.findings[0].message,
        "code clone (100% similar to src/b.ts:20)"
    );
    assert_eq!(
        parsed.findings[1].message,
        "code clone (100% similar to src/a.ts:10)"
    );
    assert_eq!(
        parsed.findings[2].message,
        "code clone (100% similar to src/a.ts:10)"
    );
}

#[test]
fn clone_pairs_emit_bidirectional_findings_with_percentage_similarity() {
    let json = r#"{
        "summary": {"health_score": 78},
        "clone": {
            "clone_pairs": [{
                "similarity": 88,
                "clone1": {"file_path": "/proj/src/x.ts", "start_line": 5},
                "clone2": {"file_path": "/proj/src/y.ts"}
            }]
        }
    }"#;

    let parsed = parse_ok(Ecosystem::Node, POLYSCAN, 0, json);

    assert_eq!(parsed.findings.len(), 2);
    assert_eq!(parsed.findings[0].location.path, Path::new("src/x.ts"));
    assert_eq!(parsed.findings[0].location.line, Some(5));
    assert_eq!(
        parsed.findings[0].message,
        "code clone (88% similar to src/y.ts)"
    );
    assert_eq!(parsed.findings[1].location.path, Path::new("src/y.ts"));
    assert_eq!(parsed.findings[1].location.line, None);
    assert_eq!(
        parsed.findings[1].message,
        "code clone (88% similar to src/x.ts:5)"
    );
}

#[test]
fn top_level_string_errors_skip_blank_entries_and_report_text() {
    let json = r#"{"summary": {"health_score": 90}, "errors": ["   ", "fatal parse failure"]}"#;

    let message = parse_err(Ecosystem::Node, POLYSCAN, 0, json, "");

    assert_eq!(message, "polyscan analysis error: fatal parse failure");
}

fn assert_clean_score(ecosystem: Ecosystem, engine: &str, json: &str, expected: u8) {
    let parsed = parse_ok(ecosystem, engine, 0, json);
    assert_eq!(parsed.health_score, Some(expected));
    assert!(parsed.findings.is_empty());
}

#[test]
fn top_level_non_fatal_warning_errors_are_ignored() {
    let json = r#"{
        "summary": {"health_score": 95},
        "errors": [{"file_path": "/proj/src/a.ts", "severity": "warning", "message": "notice"}]
    }"#;

    assert_clean_score(Ecosystem::Node, POLYSCAN, json, 95);
}

#[test]
fn summary_all_skipped_without_section_errors_maps_to_analysis_error() {
    let json = r#"{"summary": {"health_score": 50, "total_files": 1, "analyzed_files": 0, "skipped_files": 1}}"#;

    let message = parse_err(Ecosystem::Python, PYSCN, 0, json, "");

    assert_eq!(
        message,
        "pyscn analysis error: all target files failed to parse"
    );
}

#[test]
fn summary_partial_skip_without_section_errors_succeeds() {
    let json = r#"{"summary": {"health_score": 90, "total_files": 2, "analyzed_files": 1, "skipped_files": 1}}"#;

    assert_clean_score(Ecosystem::Python, PYSCN, json, 90);
}

#[test]
fn summary_zero_total_files_with_skipped_files_succeeds() {
    let json = r#"{"summary": {"health_score": 100, "total_files": 0, "analyzed_files": 0, "skipped_files": 1}}"#;

    assert_clean_score(Ecosystem::Python, PYSCN, json, 100);
}

#[test]
fn diagnostic_with_fatal_code_and_no_severity_maps_to_analysis_error() {
    let json = r#"{
        "summary": {"health_score": 90},
        "diagnostics": [{"file_path": "/proj/src/a.ts", "code": "fatal", "message": "crash"}]
    }"#;

    let message = parse_err(Ecosystem::Node, POLYSCAN, 0, json, "");

    assert_eq!(message, "polyscan analysis error: src/a.ts: fatal: crash");
}

#[test]
fn deps_cycles_resolve_module_path_from_graph_nodes_array() {
    let json = r#"{
        "summary": {"health_score": 80},
        "deps": {
            "graph": {
                "nodes": [
                    {"id": "other_mod", "file_path": "/proj/src/other.ts"},
                    {"id": "mod_order", "file_path": "/proj/src/order.ts"}
                ]
            },
            "analysis": {
                "circular_dependencies": [{"modules": ["mod_order", "other_mod"]}]
            }
        }
    }"#;

    let parsed = parse_ok(Ecosystem::Node, POLYSCAN, 1, json);

    assert_eq!(parsed.findings.len(), 1);
    assert_eq!(parsed.findings[0].location.path, Path::new("src/order.ts"));
}

#[test]
fn architecture_violations_parse_severities_messages_and_deduplicate() {
    let json = r#"{
        "summary": {"health_score": 70},
        "system": {
            "architecture_analysis": {
                "layer_analysis": {
                    "layer_violations": [
                        {
                            "file_path": "/proj/src/domain/order.ts",
                            "line": 14,
                            "severity": "error",
                            "description": "domain cannot import adapter"
                        },
                        {
                            "file_path": "/proj/src/app/service.ts",
                            "severity": "warning",
                            "from_layer": "application",
                            "to_layer": "cli"
                        },
                        {
                            "file_path": "/proj/src/app/misc.ts"
                        }
                    ]
                },
                "layer_violations": [
                    {
                        "file_path": "/proj/src/domain/order.ts",
                        "line": 14,
                        "severity": "error",
                        "description": "domain cannot import adapter"
                    }
                ]
            }
        }
    }"#;

    let parsed = parse_ok(Ecosystem::Node, POLYSCAN, 1, json);

    assert_eq!(parsed.findings.len(), 3);
    assert_eq!(
        parsed.findings[0].rule.as_deref(),
        Some("polyscan/architecture")
    );
    assert_eq!(parsed.findings[0].severity, Severity::Error);
    assert_eq!(
        parsed.findings[0].location.path,
        Path::new("src/domain/order.ts")
    );
    assert_eq!(parsed.findings[0].location.line, Some(14));
    assert_eq!(parsed.findings[0].message, "domain cannot import adapter");
    assert_eq!(parsed.findings[1].severity, Severity::Warning);
    assert_eq!(
        parsed.findings[1].location.path,
        Path::new("src/app/service.ts")
    );
    assert_eq!(
        parsed.findings[1].message,
        "architecture violation: application -> cli"
    );
    assert_eq!(parsed.findings[2].severity, Severity::Error);
    assert_eq!(parsed.findings[2].message, "architecture violation");
}
