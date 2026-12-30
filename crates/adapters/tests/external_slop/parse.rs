//! JSON and exit-code parser invariants for `pyscn` and `polyscan`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hookah_adapters::ecosystems::external_slop::{
    POLYSCAN, PYSCN, health_score, parse, parse_report,
};
use hookah_application::ports::ProcessOutput;
use hookah_domain::finding::Severity;
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::toolchain::{CheckKind, CommandSpec, Tool};

fn abs_path(path: &str) -> PathBuf {
    if cfg!(windows) && path.starts_with('/') {
        PathBuf::from(format!("C:{path}"))
    } else {
        PathBuf::from(path)
    }
}

fn rooted_proj(text: &str) -> String {
    if cfg!(windows) {
        text.replace("/proj", "C:/proj")
    } else {
        text.to_owned()
    }
}

pub(crate) fn project_at(root: &str, ecosystem: Ecosystem) -> Project {
    Project {
        root: abs_path(root),
        ecosystem,
        manifests: vec![],
    }
}

pub(crate) fn tool(name: &str) -> Tool {
    Tool {
        name: name.into(),
        kind: CheckKind::Slop,
        command: CommandSpec::new(name, vec![], abs_path("/proj"), Duration::from_secs(60)),
    }
}

pub(crate) fn output(code: i32, stdout: &str, stderr: &str) -> ProcessOutput {
    ProcessOutput {
        exit_code: Some(code),
        stdout: rooted_proj(stdout),
        stderr: rooted_proj(stderr),
        timed_out: false,
        output_incomplete: false,
    }
}

const VALID_CLEAN_JSON: &str =
    r#"{"summary": {"health_score": 100}, "complexity": {"functions": []}}"#;

const UPSTREAM_POLYSCAN_JSON: &str = r#"{
    "summary": {"health_score": 71, "total_files": 3, "analyzed_files": 3, "skipped_files": 0},
    "complexity": {
        "functions": [
            {
                "name": "route",
                "file_path": "/proj/src/router.ts",
                "start_line": 12,
                "risk_level": "high",
                "metrics": {"complexity": 22}
            }
        ]
    },
    "dead_code": {
        "files": [{
            "file_path": "/proj/src/legacy.ts",
            "functions": [],
            "file_level_findings": [{
                "location": {"file_path": "/proj/src/legacy.ts", "start_line": 8},
                "symbol": "unusedHelper",
                "reason": "unused_export",
                "severity": "warning"
            }]
        }]
    },
    "clone": {
        "clone_groups": [{
            "similarity": 0.91,
            "clones": [
                {"location": {"file_path": "/proj/src/a.ts", "start_line": 10}},
                {"location": {"file_path": "/proj/src/b.ts", "start_line": 20}}
            ]
        }]
    },
    "deps": {
        "graph": {
            "nodes": {
                "mod_order": {"file_path": "/proj/src/domain/order.ts"},
                "mod_billing": {"file_path": "/proj/src/domain/billing.ts"}
            }
        },
        "analysis": {
            "circular_dependencies": [{
                "modules": ["mod_order", "mod_billing"],
                "description": "Circular dependency: mod_order -> mod_billing"
            }]
        }
    }
}"#;

fn assert_exit_two_valid_json_error(engine: &str, ecosystem: Ecosystem) {
    let proj = project_at("/proj", ecosystem);
    let analyzer = tool(engine);
    let out = output(2, VALID_CLEAN_JSON, "");

    let err = parse_report(&proj, &analyzer, &out).unwrap_err();
    let score = health_score(&analyzer, &out);

    assert_eq!(score, None);
    assert_eq!(err.message(), format!("{engine} analysis error (exit 2)"));
    assert!(!err.message().contains('{'));
    assert!(!err.message().contains("health_score"));
}

#[test]
fn pyscn_exit_zero_parses_complexity_dead_code_clones_and_cycles() {
    let json = r#"{
        "summary": {"health_score": 68, "total_files": 2, "analyzed_files": 2, "skipped_files": 0},
        "complexity": {
            "functions": [
                {"name": "dispatch", "file_path": "/proj/pkg/a.py", "start_line": 3, "risk_level": "high", "metrics": {"complexity": 21}},
                {"name": "helper", "file_path": "pkg/a.py", "start_line": 30, "risk_level": "medium", "metrics": {"complexity": 12}},
                {"name": "simple", "file_path": "pkg/b.py", "start_line": 1, "risk_level": "low", "metrics": {"complexity": 2}}
            ]
        },
        "dead_code": {
            "files": [{
                "file_path": "/proj/pkg/a.py",
                "functions": [{
                    "name": "dispatch",
                    "findings": [
                        {"location": {"file_path": "/proj/pkg/a.py", "start_line": 45}, "function_name": "dispatch", "reason": "unreachable_after_return", "severity": "critical"},
                        {"location": {"file_path": "/proj/pkg/a.py", "start_line": 50}, "function_name": "dispatch", "reason": "unused_var", "severity": "info"}
                    ]
                }]
            }]
        },
        "clone": {
            "clone_groups": [{
                "similarity": 0.85,
                "clones": [
                    {"location": {"file_path": "/proj/pkg/a.py", "start_line": 48}},
                    {"location": {"file_path": "/proj/pkg/b.py", "start_line": 3}}
                ]
            }]
        },
        "system": {
            "dependency_analysis": {
                "module_metrics": {
                    "pkg.a": {"file_path": "/proj/pkg/a.py"},
                    "pkg.b": {"file_path": "/proj/pkg/b.py"}
                },
                "circular_dependencies": {
                    "circular_dependencies": [{
                        "modules": ["pkg.a", "pkg.b"],
                        "description": "Direct circular dependency between pkg.a and pkg.b"
                    }]
                }
            }
        }
    }"#;
    let proj = project_at("/proj", Ecosystem::Python);

    let parsed = parse_report(&proj, &tool(PYSCN), &output(0, json, "")).unwrap();

    assert_eq!(parsed.health_score, Some(68));
    assert_eq!(parsed.findings.len(), 6);
    assert_eq!(parsed.findings[0].rule.as_deref(), Some("pyscn/complexity"));
    assert_eq!(parsed.findings[0].severity, Severity::Error);
    assert_eq!(parsed.findings[0].location.path, Path::new("pkg/a.py"));
    assert_eq!(parsed.findings[0].location.line, Some(3));
    assert_eq!(parsed.findings[1].severity, Severity::Warning);
    assert_eq!(parsed.findings[2].rule.as_deref(), Some("pyscn/dead-code"));
    assert_eq!(parsed.findings[2].severity, Severity::Error);
    assert_eq!(parsed.findings[2].location.line, Some(45));
    assert_eq!(parsed.findings[3].rule.as_deref(), Some("pyscn/clone"));
    assert_eq!(parsed.findings[3].severity, Severity::Warning);
    assert_eq!(
        parsed.findings[5].rule.as_deref(),
        Some("pyscn/circular-dependency")
    );
    assert_eq!(parsed.findings[5].severity, Severity::Error);
    assert_eq!(parsed.findings[5].location.path, Path::new("pkg/a.py"));
}

#[test]
fn pyscn_exit_two_with_stderr_maps_to_analysis_error() {
    let proj = project_at("/proj", Ecosystem::Python);
    let out = output(2, "", "Error: invalid configuration in .pyscn.toml\n");

    let err = parse(&proj, &tool(PYSCN), &out).unwrap_err();

    assert!(err.message().contains("analysis error (exit 2)"));
    assert!(err.message().contains("invalid configuration"));
}

#[test]
fn pyscn_exit_two_with_valid_clean_json_maps_to_compact_error() {
    assert_exit_two_valid_json_error(PYSCN, Ecosystem::Python);
}

#[test]
fn pyscn_malformed_json_maps_to_error() {
    let proj = project_at("/proj", Ecosystem::Python);
    let out = output(0, "{not valid json", "");

    let err = parse(&proj, &tool(PYSCN), &out).unwrap_err();

    assert!(err.message().contains("malformed JSON"));
}

fn parse_err_and_score(
    ecosystem: Ecosystem,
    engine: &str,
    out: &ProcessOutput,
) -> (String, Option<u8>) {
    let proj = project_at("/proj", ecosystem);
    let analyzer = tool(engine);
    let err = parse_report(&proj, &analyzer, out).unwrap_err();
    let score = health_score(&analyzer, out);
    (err.message().to_owned(), score)
}

#[test]
fn pyscn_truncated_multiline_json_with_inner_object_maps_to_error() {
    let truncated = "{\n  \"summary\": {\n    \"health_score\": 100\n  },\n  \"complexity\": {\n    \"functions\": [\n      {\"name\": \"inner\"}\n";
    let out = output(0, truncated, "");

    let (message, score) = parse_err_and_score(Ecosystem::Python, PYSCN, &out);

    assert_eq!(score, None);
    assert!(message.contains("malformed JSON"));
}

#[test]
fn pyscn_timeout_maps_to_error() {
    let proj = project_at("/proj", Ecosystem::Python);
    let out = ProcessOutput {
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        timed_out: true,
        output_incomplete: false,
    };

    let err = parse(&proj, &tool(PYSCN), &out).unwrap_err();

    assert!(err.message().contains("timed out"));
}

#[test]
fn pyscn_unparseable_files_in_json_summary_map_to_analysis_error() {
    let json = r#"{
        "summary": {"health_score": 44, "total_files": 1, "analyzed_files": 0, "skipped_files": 1},
        "complexity": {"functions": [], "errors": ["[pkg/broken.py] Parse error: syntax errors"]}
    }"#;
    let out = output(0, json, "");

    let (message, score) = parse_err_and_score(Ecosystem::Python, PYSCN, &out);

    assert_eq!(score, None);
    assert!(message.contains("Parse error"));
}

#[test]
fn pyscn_exit_zero_with_partial_parse_error_diagnostic_maps_to_analysis_error() {
    let json = r#"{
        "summary": {"health_score": 72, "total_files": 2, "analyzed_files": 1, "skipped_files": 1},
        "complexity": {
            "functions": [{"name": "ok", "file_path": "/proj/ok.py", "start_line": 1, "risk_level": "low", "metrics": {"complexity": 1}}],
            "errors": ["[broken.py] Parse error: syntax errors found in source code"]
        },
        "diagnostics": [
            {"file_path": "/proj/broken.py", "code": "parse_error", "message": "syntax errors found in source code"}
        ]
    }"#;
    let out = output(0, json, "");

    let (message, score) = parse_err_and_score(Ecosystem::Python, PYSCN, &out);

    assert_eq!(score, None);
    assert_eq!(
        message,
        "pyscn analysis error: broken.py: parse_error: syntax errors found in source code"
    );
    assert!(!message.contains('{'));
}

#[test]
fn pyscn_exit_zero_with_non_fatal_diagnostic_keeps_clean_result() {
    let json = r#"{
        "summary": {"health_score": 98, "total_files": 1, "analyzed_files": 1, "skipped_files": 0},
        "complexity": {"functions": []},
        "diagnostics": [{"code": "info_note", "severity": "info", "message": "analysis cached"}]
    }"#;
    let proj = project_at("/proj", Ecosystem::Python);

    let parsed = parse_report(&proj, &tool(PYSCN), &output(0, json, "")).unwrap();

    assert_eq!(parsed.health_score, Some(98));
    assert!(parsed.findings.is_empty());
}

#[test]
fn polyscan_exit_zero_with_top_level_errors_maps_to_analysis_error() {
    let json = r#"{
        "summary": {"health_score": 90, "total_files": 2, "analyzed_files": 1, "skipped_files": 1},
        "complexity": {"functions": []},
        "errors": [{"file_path": "/proj/src/bad.ts", "severity": "error", "message": "unexpected token"}]
    }"#;
    let out = output(0, json, "");

    let (message, score) = parse_err_and_score(Ecosystem::Node, POLYSCAN, &out);

    assert_eq!(score, None);
    assert_eq!(
        message,
        "polyscan analysis error: src/bad.ts: unexpected token"
    );
}

#[test]
fn polyscan_upstream_schema_parses_complexity_file_level_dead_code_clones_and_deps_cycles() {
    let proj = project_at("/proj", Ecosystem::Node);

    let parsed = parse_report(
        &proj,
        &tool(POLYSCAN),
        &output(1, UPSTREAM_POLYSCAN_JSON, ""),
    )
    .unwrap();
    let summary: Vec<_> = parsed
        .findings
        .iter()
        .map(|f| {
            (
                f.rule.as_deref(),
                f.severity,
                f.location.path.as_path(),
                f.location.line,
            )
        })
        .collect();

    assert_eq!(parsed.health_score, Some(71));
    assert_eq!(
        summary,
        [
            (
                Some("polyscan/complexity"),
                Severity::Error,
                Path::new("src/router.ts"),
                Some(12),
            ),
            (
                Some("polyscan/dead-code"),
                Severity::Warning,
                Path::new("src/legacy.ts"),
                Some(8),
            ),
            (
                Some("polyscan/clone"),
                Severity::Warning,
                Path::new("src/a.ts"),
                Some(10),
            ),
            (
                Some("polyscan/clone"),
                Severity::Warning,
                Path::new("src/b.ts"),
                Some(20),
            ),
            (
                Some("polyscan/circular-dependency"),
                Severity::Error,
                Path::new("src/domain/order.ts"),
                None,
            ),
        ]
    );
}

#[test]
fn polyscan_deps_cycles_fall_back_cleanly_when_graph_nodes_absent() {
    let json = r#"{
        "summary": {"health_score": 80},
        "deps": {
            "analysis": {
                "circular_dependencies": [{
                    "modules": ["mod_alpha", "mod_beta"]
                }]
            }
        }
    }"#;
    let proj = project_at("/proj", Ecosystem::Rust);

    let parsed = parse_report(&proj, &tool(POLYSCAN), &output(1, json, "")).unwrap();

    assert_eq!(parsed.findings.len(), 1);
    assert_eq!(
        parsed.findings[0].rule.as_deref(),
        Some("polyscan/circular-dependency")
    );
    assert_eq!(parsed.findings[0].location.path, Path::new("mod_alpha"));
    assert_eq!(
        parsed.findings[0].message,
        "circular dependency: mod_alpha -> mod_beta"
    );
}

#[test]
fn polyscan_exit_zero_clean_report_returns_zero_findings() {
    let proj = project_at("/proj", Ecosystem::Rust);

    let parsed = parse_report(&proj, &tool(POLYSCAN), &output(0, VALID_CLEAN_JSON, "")).unwrap();

    assert_eq!(parsed.health_score, Some(100));
    assert!(parsed.findings.is_empty());
}

#[test]
fn polyscan_exit_one_without_locations_emits_project_level_finding() {
    let json = r#"{"summary": {"health_score": 55}, "complexity": {"functions": []}}"#;
    let proj = project_at("/proj", Ecosystem::Rust);

    let parsed = parse_report(&proj, &tool(POLYSCAN), &output(1, json, "")).unwrap();

    assert_eq!(parsed.findings.len(), 1);
    assert_eq!(parsed.findings[0].location.path, Path::new("."));
    assert_eq!(parsed.findings[0].location.line, None);
    assert_eq!(parsed.findings[0].rule.as_deref(), Some("polyscan/check"));
}

#[test]
fn polyscan_exit_two_with_valid_clean_json_maps_to_compact_error() {
    assert_exit_two_valid_json_error(POLYSCAN, Ecosystem::Rust);
}

#[test]
fn polyscan_malformed_json_maps_to_error() {
    let proj = project_at("/proj", Ecosystem::Rust);

    let err = parse(&proj, &tool(POLYSCAN), &output(1, "not json", "")).unwrap_err();

    assert!(err.message().contains("malformed JSON"));
}
