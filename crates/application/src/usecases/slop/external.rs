//! Multi-ecosystem external sloppiness orchestration for `AuditSlop`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hookah_domain::finding::Finding;
use hookah_domain::path::display_path;
use hookah_domain::project::{Ecosystem, Project, locate_project};
use hookah_domain::session::Phase;
use hookah_domain::slop::{ExternalSlopEngine, ExternalSlopReport};
use hookah_domain::toolchain::{CheckKind, Tool};
use hookah_domain::verdict::CheckStatus;

use crate::Ports;

/// Target selected for external sloppiness analysis, relative to the audit root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ExternalTarget {
    File(PathBuf),
    Dir(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GroupedTarget {
    File(String),
    Dir(String),
}

const ALL_ECOSYSTEMS: [Ecosystem; 5] = [
    Ecosystem::Java,
    Ecosystem::Node,
    Ecosystem::Php,
    Ecosystem::Python,
    Ecosystem::Rust,
];

/// Runs external sloppiness analyzers across all resolved target ecosystems, surfacing
/// discovery and execution failures explicitly instead of silently dropping engines.
pub(super) fn run_external(
    ports: &Ports<'_>,
    root_project: &Project,
    targets: &[ExternalTarget],
    discovered_files: &[PathBuf],
) -> Vec<ExternalSlopReport> {
    if targets.is_empty() {
        return Vec::new();
    }
    let groups = group_targets(ports, root_project, targets, discovered_files);
    let mut reports = Vec::new();
    for (project, project_targets) in groups {
        run_project_external(
            ports,
            &root_project.root,
            &project,
            &project_targets,
            &mut reports,
        );
    }
    reports
}

fn run_project_external(
    ports: &Ports<'_>,
    audit_root: &Path,
    project: &Project,
    project_targets: &[GroupedTarget],
    reports: &mut Vec<ExternalSlopReport>,
) {
    let config = ports.slop.config_for(project);
    if !config.external.enabled
        || project_targets.is_empty()
        || !has_supported_target(project.ecosystem, project_targets)
    {
        return;
    }
    match ports.detector.detect_external_slop(project) {
        Err(err) => reports.push(empty_report(
            "external-slop",
            CheckStatus::Error,
            None,
            err.to_string(),
        )),
        Ok(toolchain) => run_detected_toolchain(
            ports,
            audit_root,
            project,
            &toolchain,
            project_targets,
            reports,
        ),
    }
}

fn run_detected_toolchain(
    ports: &Ports<'_>,
    audit_root: &Path,
    project: &Project,
    toolchain: &hookah_domain::toolchain::Toolchain,
    project_targets: &[GroupedTarget],
    reports: &mut Vec<ExternalSlopReport>,
) {
    for tool in toolchain.of_kind(CheckKind::Slop) {
        let tool_targets = targets_for_engine(&tool.name, project_targets);
        if tool_targets.is_empty() {
            continue;
        }
        let scoped = tool.for_phase(Phase::Stop);
        for specialized in &ports.detector.specialize(project, &scoped, &tool_targets) {
            reports.push(run_one(
                ports,
                audit_root,
                project,
                specialized,
                &tool_targets,
            ));
        }
    }
    for missing in toolchain
        .missing()
        .iter()
        .filter(|item| item.kind == CheckKind::Slop)
    {
        if targets_for_engine(&missing.name, project_targets).is_empty() {
            continue;
        }
        reports.push(empty_report(
            &missing.name,
            CheckStatus::Skipped,
            None,
            missing.hint.clone(),
        ));
    }
}

fn has_supported_target(ecosystem: Ecosystem, targets: &[GroupedTarget]) -> bool {
    ExternalSlopEngine::for_ecosystem(ecosystem)
        .is_some_and(|engine| !targets_for_engine(engine.name(), targets).is_empty())
}

fn targets_for_engine(engine_name: &str, targets: &[GroupedTarget]) -> Vec<String> {
    let engine = ExternalSlopEngine::from_name(engine_name);
    let mut out = Vec::new();
    for target in targets {
        let item = match target {
            GroupedTarget::Dir(dir) => Some(dir),
            GroupedTarget::File(file)
                if engine.is_none_or(|eng| eng.supports_file(Path::new(file))) =>
            {
                Some(file)
            }
            GroupedTarget::File(_) => None,
        };
        if let Some(value) = item {
            push_unique(&mut out, value.clone());
        }
    }
    out
}

fn group_targets(
    ports: &Ports<'_>,
    root_project: &Project,
    targets: &[ExternalTarget],
    discovered_files: &[PathBuf],
) -> BTreeMap<Project, Vec<GroupedTarget>> {
    let mut groups: BTreeMap<Project, Vec<GroupedTarget>> = BTreeMap::new();
    for target in targets {
        match target {
            ExternalTarget::File(rel) => {
                let (project, rel_target) = resolve_file_project(ports, root_project, rel);
                push_unique(
                    groups.entry(project).or_default(),
                    GroupedTarget::File(rel_target),
                );
            }
            ExternalTarget::Dir(rel) => {
                add_dir_targets(ports, root_project, rel, discovered_files, &mut groups);
            }
        }
    }
    groups
}

fn add_dir_targets(
    ports: &Ports<'_>,
    root_project: &Project,
    rel: &Path,
    discovered_files: &[PathBuf],
    groups: &mut BTreeMap<Project, Vec<GroupedTarget>>,
) {
    let rel_str = normalize_rel(rel);
    let abs_dir = if rel_str == "." {
        root_project.root.clone()
    } else {
        root_project.root.join(&rel_str)
    };
    let mut covered = BTreeSet::new();
    for (project, target) in resolve_dir_manifest_projects(ports, root_project, &abs_dir, &rel_str)
    {
        covered.insert(project.ecosystem);
        push_unique(
            groups.entry(project).or_default(),
            GroupedTarget::Dir(target),
        );
    }
    for ecosystem in inferred_dir_ecosystems(rel, discovered_files) {
        if covered.contains(&ecosystem) {
            continue;
        }
        let (project, target) =
            resolve_inferred_dir_project(ports, root_project, &abs_dir, &rel_str, ecosystem);
        push_unique(
            groups.entry(project).or_default(),
            GroupedTarget::Dir(target),
        );
    }
}

fn resolve_dir_manifest_projects(
    ports: &Ports<'_>,
    root_project: &Project,
    abs_dir: &Path,
    rel_str: &str,
) -> Vec<(Project, String)> {
    let probe = abs_dir.join(".hookah-probe");
    let (base, target) = match ports
        .locator
        .manifests_above(&probe)
        .ok()
        .and_then(|manifests| locate_project(&probe, &manifests))
    {
        Some(located) if located.root.starts_with(&root_project.root) => {
            let target = located
                .relative(abs_dir)
                .map(|p| normalize_rel(&p))
                .unwrap_or_else(|_| rel_str.to_owned());
            (located, target)
        }
        Some(located) => (
            Project {
                root: root_project.root.clone(),
                ecosystem: located.ecosystem,
                manifests: located.manifests,
            },
            rel_str.to_owned(),
        ),
        None => (root_project.clone(), rel_str.to_owned()),
    };
    directory_projects(&base)
        .into_iter()
        .map(|project| (project, target.clone()))
        .collect()
}

fn inferred_dir_ecosystems(rel: &Path, discovered_files: &[PathBuf]) -> BTreeSet<Ecosystem> {
    let is_root = rel.as_os_str().is_empty() || rel == Path::new(".");
    let mut ecosystems = BTreeSet::new();
    for path in discovered_files {
        if !is_root && !path.starts_with(rel) {
            continue;
        }
        for eco in ALL_ECOSYSTEMS {
            if eco.can_check(path) {
                ecosystems.insert(eco);
            }
        }
    }
    ecosystems
}

fn resolve_inferred_dir_project(
    ports: &Ports<'_>,
    root_project: &Project,
    abs_dir: &Path,
    rel_str: &str,
    ecosystem: Ecosystem,
) -> (Project, String) {
    if abs_dir != root_project.root {
        let sub = Project {
            root: abs_dir.to_path_buf(),
            ecosystem,
            manifests: Vec::new(),
        };
        if ports
            .detector
            .detect_external_slop(&sub)
            .is_ok_and(|tc| !tc.is_empty())
        {
            return (sub, ".".to_owned());
        }
    }
    let fallback = Project {
        root: root_project.root.clone(),
        ecosystem,
        manifests: Vec::new(),
    };
    (fallback, rel_str.to_owned())
}

fn resolve_file_project(
    ports: &Ports<'_>,
    root_project: &Project,
    rel: &Path,
) -> (Project, String) {
    let abs = root_project.root.join(rel);
    if let Ok(manifests) = ports.locator.manifests_above(&abs)
        && let Some(located) = locate_project(&abs, &manifests)
    {
        if located.root.starts_with(&root_project.root)
            && let Ok(sub_rel) = located.relative(&abs)
        {
            return (located, normalize_rel(&sub_rel));
        }
        let scoped = Project {
            root: root_project.root.clone(),
            ecosystem: located.ecosystem,
            manifests: located.manifests,
        };
        return (scoped, normalize_rel(rel));
    }
    (root_project.clone(), normalize_rel(rel))
}

fn directory_projects(project: &Project) -> Vec<Project> {
    let ecosystems: BTreeSet<Ecosystem> = project
        .manifests
        .iter()
        .map(|manifest| manifest.ecosystem)
        .collect();
    if ecosystems.is_empty() {
        return vec![project.clone()];
    }
    ecosystems
        .into_iter()
        .map(|ecosystem| Project {
            root: project.root.clone(),
            ecosystem,
            manifests: project.manifests.clone(),
        })
        .collect()
}

fn normalize_rel(rel: &Path) -> String {
    let text = rel.to_string_lossy();
    if text.is_empty() || text == "." {
        ".".to_owned()
    } else {
        text.into_owned()
    }
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn rebase_findings(findings: &mut [Finding], project_root: &Path, audit_root: &Path) {
    for finding in findings {
        finding.location.path =
            display_path(&project_root.join(&finding.location.path), audit_root);
    }
}

fn empty_report(
    engine: &str,
    status: CheckStatus,
    health_score: Option<u8>,
    detail: String,
) -> ExternalSlopReport {
    ExternalSlopReport {
        engine: engine.to_owned(),
        status,
        health_score,
        findings_count: 0,
        findings: Vec::new(),
        detail: Some(detail),
    }
}

fn run_one(
    ports: &Ports<'_>,
    audit_root: &Path,
    project: &Project,
    tool: &Tool,
    targets: &[String],
) -> ExternalSlopReport {
    let out = match ports.runner.run(&tool.command, targets) {
        Err(e) => return empty_report(&tool.name, CheckStatus::Error, None, e.to_string()),
        Ok(out) if out.timed_out => {
            let msg = format!(
                "{} timed out after {}s",
                tool.name,
                tool.command.timeout.as_secs()
            );
            return empty_report(&tool.name, CheckStatus::Timeout, None, msg);
        }
        Ok(out) => out,
    };
    let health_score = ports.slop.external_health_score(tool, &out);
    let mut findings = match ports.detector.parse(project, tool, &out) {
        Ok(findings) => findings,
        Err(e) => return empty_report(&tool.name, CheckStatus::Error, health_score, e.to_string()),
    };
    rebase_findings(&mut findings, &project.root, audit_root);
    findings.sort_by(|a, b| {
        (&a.location.path, a.location.line, &a.rule).cmp(&(
            &b.location.path,
            b.location.line,
            &b.rule,
        ))
    });
    let findings_count = findings.len();
    ExternalSlopReport {
        engine: tool.name.clone(),
        status: if findings_count == 0 {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        health_score,
        findings_count,
        findings,
        detail: None,
    }
}
