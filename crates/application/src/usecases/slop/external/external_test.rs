//! Unit tests for external sloppiness audit orchestration, sub-project discovery,
//! invocation deduplication, and empty-source skipping.

use std::path::{Path, PathBuf};

use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::project::{Ecosystem, Manifest};
use hookah_domain::slop::{EvidenceVector, FileSlop};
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
fn audit_runs_external_slop_side_by_side_without_changing_native_evidence() {
    let mut w = World::new("/r/Cargo.toml", vec![]);
    w.slop_config.mode = hookah_domain::slop::SlopMode::Warn;
    w.slop_project.files = vec![file("src/new.rs", 40)];
    let native =
        EvidenceVector::from_project(&w.slop_project, &Default::default(), &w.slop_config, None);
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

    assert_eq!(audit.evidence, native);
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

#[test]
fn audit_skips_external_slop_when_disabled_in_config() {
    let mut w = World::new("/r/pyproject.toml", vec![]);
    w.slop_config.external.enabled = false;
    w.slop_project.files = vec![file("a.py", 12)];
    register_engine(&mut w, "/r", Ecosystem::Python, "pyscn");

    let audit = run_paths(&w, &[]);

    assert!(w.calls().is_empty());
    assert!(audit.external.is_empty());
}

#[test]
fn audit_does_not_probe_external_slop_when_project_has_no_supported_target() {
    let mut w = World::new("/r/pyproject.toml", vec![]);
    add_file_target(&mut w, "README.md");
    w.slop_files
        .insert("README.md".into(), file("README.md", 5));
    w.external_slop_by_project.insert(
        ("/r".into(), Ecosystem::Python),
        Err(PortError::new("should not probe")),
    );

    let audit = run_paths(&w, &["README.md"]);

    assert!(w.calls().is_empty());
    assert!(audit.external.is_empty());
}

#[test]
fn audit_reports_missing_slop_tool_as_skipped_ignoring_non_slop_missing() {
    use hookah_domain::toolchain::MissingTool;

    let mut w = World::new("/r/pyproject.toml", vec![]);
    w.slop_project.files = vec![file("a.py", 12)];
    w.external_slop_by_project.insert(
        ("/r".into(), Ecosystem::Python),
        Ok(Toolchain::new(vec![]).with_missing(vec![
            MissingTool::new("pyscn", CheckKind::Slop, "pip install pyscn"),
            MissingTool::new("ruff", CheckKind::Lint, "pip install ruff"),
        ])),
    );

    let audit = run_paths(&w, &[]);

    assert_single_external(&audit, "pyscn", CheckStatus::Skipped);
    assert_eq!(
        audit.external[0].detail.as_deref(),
        Some("pip install pyscn")
    );
}

#[test]
fn audit_deduplicates_missing_external_slop_tool_across_shared_root() {
    use hookah_domain::toolchain::MissingTool;

    let mut w = World::new("/r/package.json", vec![]);
    add_manifest(&mut w, "/r/Cargo.toml");
    w.slop_project.files = vec![file("src/app.ts", 10), file("src/lib.rs", 10)];
    let missing = Toolchain::new(vec![]).with_missing(vec![MissingTool::new(
        "polyscan",
        CheckKind::Slop,
        "install polyscan",
    )]);
    w.external_slop_by_project
        .insert(("/r".into(), Ecosystem::Node), Ok(missing.clone()));
    w.external_slop_by_project
        .insert(("/r".into(), Ecosystem::Rust), Ok(missing));

    let audit = run_paths(&w, &[]);

    assert_single_external(&audit, "polyscan", CheckStatus::Skipped);
}

#[test]
fn audit_scoped_subdirectory_skips_engine_with_only_outside_supported_files() {
    let mut w = World::new("/r/Cargo.toml", vec![]);
    add_manifest(&mut w, "/r/pyproject.toml");
    w.slop_project.files = vec![file("other/a.py", 10), file("sub/b.rs", 10)];
    add_dir_target(&mut w, "sub", "sub");
    w.external_slop_by_project.insert(
        ("/r".into(), Ecosystem::Rust),
        Ok(Toolchain::new(vec![
            tool("polyscan", CheckKind::Slop),
            tool("pyscn", CheckKind::Slop),
        ])),
    );

    let audit = run_paths(&w, &["sub"]);

    assert_eq!(w.calls(), ["polyscan sub"]);
    assert_single_external(&audit, "polyscan", CheckStatus::Pass);
}

#[test]
fn audit_records_timeout_status_when_external_slop_times_out() {
    let mut w = World::new("/r/pyproject.toml", vec![]);
    w.slop_project.files = vec![file("a.py", 12)];
    register_engine(&mut w, "/r", Ecosystem::Python, "pyscn");
    w.timeouts.push("pyscn".into());

    let audit = run_paths(&w, &[]);

    assert_single_external(&audit, "pyscn", CheckStatus::Timeout);
    assert_eq!(
        audit.external[0].detail.as_deref(),
        Some("pyscn timed out after 5s")
    );
}

#[test]
fn audit_inferred_subproject_discovery_never_escapes_audit_root() {
    let mut w = World::new("/parent/r/package.json", vec![]);
    w.slop_project.files = vec![file("sub/old.py", 12)];
    add_dir_target(&mut w, "sub", "sub");
    register_empty(&mut w, "/parent/r", Ecosystem::Node);
    register_empty(&mut w, "/parent/r", Ecosystem::Python);
    register_empty(&mut w, "/parent/r/sub", Ecosystem::Python);
    register_engine(&mut w, "/parent", Ecosystem::Python, "pyscn");
    let req = SlopRequest {
        root: "/parent/r".into(),
        paths: vec!["sub".into()],
        ..SlopRequest::default()
    };

    let audit = AuditSlop::new(w.ports()).run(&req).unwrap();

    assert!(w.calls().is_empty());
    assert!(audit.external.is_empty());
}

#[test]
fn audit_falls_back_to_root_external_config_when_subdirectory_has_no_local_config() {
    let mut w = World::new("/r/package.json", vec![]);
    w.slop_project.files = vec![file("sub/old.py", 12)];
    register_empty(&mut w, "/r", Ecosystem::Node);
    register_empty(&mut w, "/r/sub", Ecosystem::Python);
    register_engine(&mut w, "/r", Ecosystem::Python, "pyscn");

    let audit = run_paths(&w, &[]);

    assert_eq!(w.calls(), ["pyscn ."]);
    assert_single_external(&audit, "pyscn", CheckStatus::Pass);
}

#[test]
fn audit_respects_nearest_nested_manifest_over_root_external_config() {
    let mut w = World::new("/r/Cargo.toml", vec![]);
    add_manifest(&mut w, "/r/sub/Cargo.toml");
    w.slop_project.files = vec![file("sub/lib.rs", 10)];
    register_engine(&mut w, "/r", Ecosystem::Rust, "polyscan");
    register_empty(&mut w, "/r/sub", Ecosystem::Rust);

    let audit = run_paths(&w, &[]);

    assert!(w.calls().is_empty());
    assert!(audit.external.is_empty());
}

#[test]
fn full_audit_respects_nearest_project_boundary_for_cpp_parent_and_nested_child() {
    let mut w = World::new("/r/CMakeLists.txt", vec![]);
    add_manifest(&mut w, "/r/child/CMakeLists.txt");
    w.slop_project.files = vec![file("a.cpp", 10), file("child/generated/obj/a.cpp", 10)];
    register_engine(&mut w, "/r", Ecosystem::Cpp, "polyscan");
    register_empty(&mut w, "/r/child", Ecosystem::Cpp);

    let audit = run_paths(&w, &[]);

    assert_eq!(w.calls(), ["polyscan a.cpp"]);
    assert_single_external(&audit, "polyscan", CheckStatus::Pass);
}

#[test]
fn cpp_directory_audit_does_not_infer_node_in_a_manifested_cpp_tree() {
    let mut world = World::new("/r/CMakeLists.txt", vec![]);
    world.slop_project.files = vec![
        file("sub/main.cpp", 10),
        file("sub/app.js", 10),
        file("outside.cpp", 10),
    ];
    add_dir_target(&mut world, "sub", "sub");
    register_engine(&mut world, "/r/sub", Ecosystem::Node, "polyscan");
    register_engine(&mut world, "/r", Ecosystem::Cpp, "polyscan");

    let audit = run_paths(&world, &["sub"]);

    assert_eq!(world.calls(), ["polyscan sub/main.cpp"]);
    assert_single_external(&audit, "polyscan", CheckStatus::Pass);
}

#[test]
fn directory_coverage_requires_path_containment_and_project_ownership() {
    use hookah_domain::project::Project;
    use hookah_domain::slop::ExternalSlopEngine;

    let mut world = World::new("/r/package.json", vec![]);
    add_manifest(&mut world, "/r/src/nested/package.json");
    let project = Project {
        root: "/r".into(),
        ecosystem: Ecosystem::Node,
        manifests: vec![],
    };
    let files = ["outside.ts", "src/nested/app.ts"].map(PathBuf::from);
    let ctx = super::AuditContext {
        ports: &world.ports(),
        audit_root: &project.root,
        discovered_files: &files,
        manifests_by_dir: Default::default(),
    };

    let covered =
        super::dir_has_supported_file(&ctx, &project, "src", ExternalSlopEngine::Polyscan);

    assert!(!covered);
}
