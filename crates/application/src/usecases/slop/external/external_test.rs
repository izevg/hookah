//! Unit tests for external sloppiness audit orchestration, sub-project discovery,
//! invocation deduplication, and empty-source skipping.

use std::path::{Path, PathBuf};

use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::project::{Ecosystem, Manifest};
use hookah_domain::slop::{FileSlop, score_project};
use hookah_domain::toolchain::{CheckKind, Toolchain};
use hookah_domain::verdict::CheckStatus;

use super::super::{AuditSlop, SlopAudit, SlopRequest};
use crate::PortError;
use crate::ports::SlopTarget;
use crate::ports::fakes::{World, tool};

fn run_paths(world: &World, paths: &[&str]) -> SlopAudit {
    let req = SlopRequest {
        root: "/r".into(),
        paths: paths.iter().map(PathBuf::from).collect(),
        ..SlopRequest::default()
    };
    AuditSlop::new(world.ports()).run(&req).unwrap()
}

fn file(path: &str, sloc: u32) -> FileSlop {
    FileSlop {
        path: path.into(),
        sloc,
        ..FileSlop::default()
    }
}

fn slop_finding(path: &str, line: u32, rule: &str, message: &str) -> Finding {
    Finding::new(
        CheckKind::Slop,
        Severity::Error,
        Location::line(path, line),
        message,
    )
    .with_rule(rule)
}

fn add_manifest(world: &mut World, path: &str) {
    world
        .manifests
        .push(Manifest::from_path(Path::new(path)).unwrap());
}

fn register_engine(world: &mut World, root: &str, ecosystem: Ecosystem, name: &str) {
    world.external_slop_by_project.insert(
        (root.into(), ecosystem),
        Ok(Toolchain::new(vec![tool(name, CheckKind::Slop)])),
    );
}

fn register_empty(world: &mut World, root: &str, ecosystem: Ecosystem) {
    world
        .external_slop_by_project
        .insert((root.into(), ecosystem), Ok(Toolchain::default()));
}

fn add_file_target(world: &mut World, path: &str) {
    world.slop_targets.insert(
        path.into(),
        SlopTarget::File {
            path: path.into(),
            is_test: false,
        },
    );
}

fn add_dir_target(world: &mut World, key: &str, dir: &str) {
    world
        .slop_targets
        .insert(key.into(), SlopTarget::Directory(dir.into()));
}

fn assert_single_external(audit: &SlopAudit, engine: &str, status: CheckStatus) {
    assert_eq!(audit.external.len(), 1);
    assert_eq!(audit.external[0].engine, engine);
    assert_eq!(audit.external[0].status, status);
}

#[test]
fn audit_runs_external_slop_side_by_side_without_changing_native_score() {
    let mut w = World::new("/r/Cargo.toml", vec![]);
    w.slop_project.files = vec![file("src/new.rs", 40)];
    let baseline_score = score_project(&w.slop_project, &w.slop_config.thresholds);
    w.toolchain = Toolchain::new(vec![tool("polyscan", CheckKind::Slop)]);
    w.external_health_scores.insert("polyscan".into(), 78);
    w.findings.insert(
        "polyscan".into(),
        vec![slop_finding(
            "src/new.rs",
            2,
            "polyscan/complexity",
            "dispatch has high complexity (13)",
        )],
    );

    let audit = run_paths(&w, &[]);

    assert_eq!(audit.score, baseline_score);
    assert_single_external(&audit, "polyscan", CheckStatus::Fail);
    assert_eq!(audit.external[0].health_score, Some(78));
    assert_eq!(audit.external[0].findings_count, 1);
}

fn node_with_python_sub(py_manifest: &str, py_root: &str) -> World {
    let mut w = World::new("/r/package.json", vec![]);
    add_manifest(&mut w, py_manifest);
    register_engine(&mut w, "/r", Ecosystem::Node, "polyscan");
    register_engine(&mut w, py_root, Ecosystem::Python, "pyscn");
    w
}

#[test]
fn audit_routes_python_file_in_mixed_node_python_directory_to_pyscn() {
    let mut w = node_with_python_sub("/r/pyproject.toml", "/r");
    add_file_target(&mut w, "a.py");
    w.slop_files.insert("a.py".into(), file("a.py", 12));

    let audit = run_paths(&w, &["a.py"]);

    assert_eq!(w.calls(), ["pyscn a.py"]);
    assert_single_external(&audit, "pyscn", CheckStatus::Pass);
}

#[test]
fn audit_surfaces_external_slop_discovery_error_explicitly() {
    let mut w = World::new("/r/Cargo.toml", vec![]);
    w.slop_project.files = vec![file("src/lib.rs", 20)];
    w.external_slop_by_project.insert(
        ("/r".into(), Ecosystem::Rust),
        Err(PortError::new("external discovery failed")),
    );

    let audit = run_paths(&w, &[]);

    assert_eq!(audit.external.len(), 1);
    assert_eq!(audit.external[0].status, CheckStatus::Error);
    assert_eq!(
        audit.external[0].detail.as_deref(),
        Some("external discovery failed")
    );
}

#[test]
fn audit_explicit_dot_directory_passes_dot_target_never_empty() {
    let mut w = World::new("/r/pyproject.toml", vec![]);
    w.slop_project.files = vec![file("a.py", 12)];
    add_dir_target(&mut w, ".", "");
    register_engine(&mut w, "/r", Ecosystem::Python, "pyscn");

    let audit = run_paths(&w, &["."]);

    assert_eq!(w.calls(), ["pyscn ."]);
    assert_single_external(&audit, "pyscn", CheckStatus::Pass);
}

#[test]
fn audit_sub_directory_under_node_root_discovers_python_engine() {
    let mut w = node_with_python_sub("/r/sub/pyproject.toml", "/r/sub");
    w.slop_project.files = vec![file("sub/old.py", 12)];
    add_dir_target(&mut w, "sub", "sub");

    let audit = run_paths(&w, &["sub"]);

    assert_eq!(w.calls(), ["pyscn ."]);
    assert_single_external(&audit, "pyscn", CheckStatus::Pass);
}

#[test]
fn audit_sub_directory_with_python_files_under_node_root_discovers_local_pyscn() {
    let mut w = World::new("/r/package.json", vec![]);
    w.slop_project.files = vec![file("sub/old.py", 12)];
    add_dir_target(&mut w, "sub", "sub");
    register_empty(&mut w, "/r", Ecosystem::Node);
    register_engine(&mut w, "/r/sub", Ecosystem::Python, "pyscn");

    let audit = run_paths(&w, &["sub"]);

    assert_eq!(w.calls(), ["pyscn ."]);
    assert_single_external(&audit, "pyscn", CheckStatus::Pass);
}

#[test]
fn audit_rebases_subproject_external_findings_to_audit_root() {
    let mut w = World::new("/r/pyproject.toml", vec![]);
    add_manifest(&mut w, "/r/sub/pyproject.toml");
    add_file_target(&mut w, "old.py");
    add_file_target(&mut w, "sub/old.py");
    register_engine(&mut w, "/r", Ecosystem::Python, "pyscn");
    register_engine(&mut w, "/r/sub", Ecosystem::Python, "pyscn");
    w.findings.insert(
        "pyscn".into(),
        vec![slop_finding(
            "old.py",
            3,
            "pyscn/dead-code",
            "dead code in old",
        )],
    );

    let audit = run_paths(&w, &["old.py", "sub/old.py"]);
    let finding_paths: Vec<&Path> = audit
        .external
        .iter()
        .flat_map(|report| report.findings.iter())
        .map(|finding| finding.location.path.as_path())
        .collect();

    assert_eq!(
        finding_paths,
        [Path::new("old.py"), Path::new("sub/old.py")]
    );
}

#[test]
fn changed_audit_skips_external_slop_when_only_unsupported_files_changed() {
    let mut w = World::new("/r/pyproject.toml", vec![]);
    w.files = vec!["/r/README.md".into()];
    register_engine(&mut w, "/r", Ecosystem::Python, "pyscn");
    w.parse_results.insert(
        "pyscn".into(),
        Err(PortError::new("pyscn returned malformed JSON (exit 0)")),
    );
    let req = SlopRequest {
        root: "/r".into(),
        changed: true,
        ..SlopRequest::default()
    };

    let audit = AuditSlop::new(w.ports()).run(&req).unwrap();

    assert!(w.calls().is_empty());
    assert!(audit.external.is_empty());
}

#[test]
fn full_audit_under_node_root_discovers_nested_python_subproject_and_rebases_findings() {
    let mut w = World::new("/r/package.json", vec![]);
    add_manifest(&mut w, "/r/sub/pyproject.toml");
    w.slop_project.files = vec![file("sub/old.py", 12)];
    register_empty(&mut w, "/r", Ecosystem::Node);
    register_engine(&mut w, "/r/sub", Ecosystem::Python, "pyscn");
    w.findings.insert(
        "pyscn".into(),
        vec![slop_finding(
            "old.py",
            3,
            "pyscn/dead-code",
            "dead code in old",
        )],
    );

    let audit = run_paths(&w, &[]);

    assert_eq!(w.calls(), ["pyscn ."]);
    assert_single_external(&audit, "pyscn", CheckStatus::Fail);
    assert_eq!(
        audit.external[0].findings[0].location.path,
        Path::new("sub/old.py")
    );
}

#[test]
fn full_audit_deduplicates_polyscan_when_node_and_rust_share_directory() {
    let mut w = World::new("/r/package.json", vec![]);
    add_manifest(&mut w, "/r/Cargo.toml");
    w.slop_project.files = vec![file("src/app.ts", 10), file("src/lib.rs", 10)];
    register_engine(&mut w, "/r", Ecosystem::Node, "polyscan");
    register_engine(&mut w, "/r", Ecosystem::Rust, "polyscan");
    w.findings.insert(
        "polyscan".into(),
        vec![slop_finding(
            "src/lib.rs",
            1,
            "polyscan/complexity",
            "answer has high complexity (22)",
        )],
    );

    let audit = run_paths(&w, &[]);

    assert_eq!(w.calls(), ["polyscan ."]);
    assert_single_external(&audit, "polyscan", CheckStatus::Fail);
    assert_eq!(audit.external[0].findings_count, 1);
}

#[test]
fn full_audit_skips_external_slop_when_zero_supported_source_files_exist() {
    let mut w = World::new("/r/pyproject.toml", vec![]);
    register_engine(&mut w, "/r", Ecosystem::Python, "pyscn");
    w.parse_results.insert(
        "pyscn".into(),
        Err(PortError::new("pyscn returned malformed JSON (exit 1)")),
    );

    let audit = run_paths(&w, &[]);

    assert!(w.calls().is_empty());
    assert!(audit.external.is_empty());
}
