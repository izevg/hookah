//! JSON and exit-code parser invariants for `pyscn` and `polyscan`.

use std::path::Path;
use std::time::Duration;

use hookah_adapters::ecosystems::external_slop::{POLYSCAN, PYSCN, parse, parse_report};
use hookah_application::ports::ProcessOutput;
use hookah_domain::finding::Severity;
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::toolchain::{CheckKind, CommandSpec, Tool};

fn project_at(root: &str, ecosystem: Ecosystem) -> Project {
    Project {
        root: root.into(),
        ecosystem,
        manifests: vec![],
    }
}

fn tool(name: &str) -> Tool {
    Tool {
        name: name.into(),
        kind: CheckKind::Slop,
        command: CommandSpec::new(name, vec![], "/proj", Duration::from_secs(60)),
    }
}

fn output(code: i32, stdout: &str, stderr: &str) -> ProcessOutput {
    ProcessOutput {
        exit_code: Some(code),
        stdout: stdout.into(),
        stderr: stderr.into(),
        timed_out: false,
    }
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
fn pyscn_exit_two_maps_to_analysis_error() {
    let proj = project_at("/proj", Ecosystem::Python);
    let out = output(2, "", "Error: invalid configuration in .pyscn.toml\n");

    let err = parse(&proj, &tool(PYSCN), &out).unwrap_err();

    assert!(err.message().contains("analysis error (exit 2)"));
    assert!(err.message().contains("invalid configuration"));
}

#[test]
fn pyscn_malformed_json_maps_to_error() {
    let proj = project_at("/proj", Ecosystem::Python);
    let out = output(0, "{not valid json", "");

    let err = parse(&proj, &tool(PYSCN), &out).unwrap_err();

    assert!(err.message().contains("malformed JSON"));
}

#[test]
fn pyscn_timeout_maps_to_error() {
    let proj = project_at("/proj", Ecosystem::Python);
    let out = ProcessOutput {
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        timed_out: true,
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
    let proj = project_at("/proj", Ecosystem::Python);

    let err = parse(&proj, &tool(PYSCN), &output(0, json, "")).unwrap_err();

    assert!(err.message().contains("Parse error"));
}

#[test]
fn polyscan_exit_one_parses_complexity_dead_code_clones_and_architecture() {
    let json = r#"{
        "summary": {"health_score": 74},
        "complexity": {
            "functions": [
                {"name": "route", "file": "src/router.ts", "line": 12, "risk_level": "high", "complexity": 22}
            ]
        },
        "dead_code": {
            "issues": [
                {"file": "src/legacy.ts", "line": 8, "severity": "warning", "message": "unreachable branch"}
            ]
        },
        "clones": {
            "pairs": [{
                "similarity": 0.91,
                "clone1": {"file": "src/a.ts", "start_line": 10},
                "clone2": {"file": "src/b.ts", "start_line": 20}
            }]
        },
        "architecture": {
            "layer_violations": [{
                "from_file": "src/domain/order.ts",
                "line": 2,
                "from": "domain",
                "to": "infra"
            }]
        }
    }"#;
    let proj = project_at("/proj", Ecosystem::Node);

    let parsed = parse_report(&proj, &tool(POLYSCAN), &output(1, json, "")).unwrap();
    let summary: Vec<_> = parsed
        .findings
        .iter()
        .map(|f| (f.rule.as_deref(), f.severity, f.location.path.as_path()))
        .collect();

    assert_eq!(parsed.health_score, Some(74));
    assert_eq!(
        summary,
        [
            (
                Some("polyscan/complexity"),
                Severity::Error,
                Path::new("src/router.ts")
            ),
            (
                Some("polyscan/dead-code"),
                Severity::Warning,
                Path::new("src/legacy.ts")
            ),
            (
                Some("polyscan/clone"),
                Severity::Warning,
                Path::new("src/a.ts")
            ),
            (
                Some("polyscan/clone"),
                Severity::Warning,
                Path::new("src/b.ts")
            ),
            (
                Some("polyscan/architecture"),
                Severity::Error,
                Path::new("src/domain/order.ts")
            ),
        ]
    );
}

#[test]
fn polyscan_exit_zero_clean_report_returns_zero_findings() {
    let json = r#"{"summary": {"health_score": 100}, "complexity": {"functions": []}}"#;
    let proj = project_at("/proj", Ecosystem::Rust);

    let parsed = parse_report(&proj, &tool(POLYSCAN), &output(0, json, "")).unwrap();

    assert_eq!(parsed.health_score, Some(100));
    assert!(parsed.findings.is_empty());
}

#[test]
fn polyscan_exit_two_and_malformed_json_map_to_error() {
    let proj = project_at("/proj", Ecosystem::Rust);

    let exit_two = parse(&proj, &tool(POLYSCAN), &output(2, "", "config error")).unwrap_err();
    let bad_json = parse(&proj, &tool(POLYSCAN), &output(1, "not json", "")).unwrap_err();

    assert!(exit_two.message().contains("analysis error (exit 2)"));
    assert!(bad_json.message().contains("malformed JSON"));
}
