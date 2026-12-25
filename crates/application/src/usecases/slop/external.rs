//! Multi-ecosystem external sloppiness orchestration for `AuditSlop`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hookah_domain::project::{Ecosystem, Project, locate_project};
use hookah_domain::session::Phase;
use hookah_domain::slop::ExternalSlopReport;
use hookah_domain::toolchain::{CheckKind, Tool};
use hookah_domain::verdict::CheckStatus;

use crate::Ports;

/// Target selected for external sloppiness analysis, relative to the audit root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ExternalTarget {
    File(PathBuf),
    Dir(PathBuf),
}

/// Runs external sloppiness analyzers across all resolved target ecosystems, surfacing
/// discovery and execution failures explicitly instead of silently dropping engines.
pub(super) fn run_external(
    ports: &Ports<'_>,
    root_project: &Project,
    targets: &[ExternalTarget],
) -> Vec<ExternalSlopReport> {
    if targets.is_empty() {
        return Vec::new();
    }
    let groups = group_targets(ports, root_project, targets);
    let mut reports = Vec::new();
    for (project, project_targets) in groups {
        let config = ports.slop.config_for(&project);
        if !config.external.enabled || project_targets.is_empty() {
            continue;
        }
        match ports.detector.detect_external_slop(&project) {
            Err(err) => reports.push(ExternalSlopReport {
                engine: "external-slop".into(),
                status: CheckStatus::Error,
                health_score: None,
                findings_count: 0,
                findings: Vec::new(),
                detail: Some(err.to_string()),
            }),
            Ok(toolchain) => {
                for tool in toolchain.of_kind(CheckKind::Slop) {
                    let scoped = tool.for_phase(Phase::Stop);
                    for specialized in
                        &ports
                            .detector
                            .specialize(&project, &scoped, &project_targets)
                    {
                        reports.push(run_one(ports, &project, specialized, &project_targets));
                    }
                }
                for missing in toolchain
                    .missing()
                    .iter()
                    .filter(|item| item.kind == CheckKind::Slop)
                {
                    reports.push(ExternalSlopReport {
                        engine: missing.name.clone(),
                        status: CheckStatus::Skipped,
                        health_score: None,
                        findings_count: 0,
                        findings: Vec::new(),
                        detail: Some(missing.hint.clone()),
                    });
                }
            }
        }
    }
    reports
}

fn group_targets(
    ports: &Ports<'_>,
    root_project: &Project,
    targets: &[ExternalTarget],
) -> BTreeMap<Project, Vec<String>> {
    let mut groups: BTreeMap<Project, Vec<String>> = BTreeMap::new();
    for target in targets {
        match target {
            ExternalTarget::File(rel) => {
                let (project, rel_target) = resolve_file_project(ports, root_project, rel);
                push_unique(groups.entry(project).or_default(), rel_target);
            }
            ExternalTarget::Dir(rel) => {
                let rel_str = rel.to_string_lossy().into_owned();
                for project in directory_projects(root_project) {
                    push_unique(groups.entry(project).or_default(), rel_str.clone());
                }
            }
        }
    }
    groups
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
            return (located, sub_rel.to_string_lossy().into_owned());
        }
        let scoped = Project {
            root: root_project.root.clone(),
            ecosystem: located.ecosystem,
            manifests: located.manifests,
        };
        return (scoped, rel.to_string_lossy().into_owned());
    }
    (root_project.clone(), rel.to_string_lossy().into_owned())
}

fn directory_projects(root_project: &Project) -> Vec<Project> {
    let ecosystems: BTreeSet<Ecosystem> = root_project
        .manifests
        .iter()
        .map(|manifest| manifest.ecosystem)
        .collect();
    if ecosystems.is_empty() {
        return vec![root_project.clone()];
    }
    ecosystems
        .into_iter()
        .map(|ecosystem| Project {
            root: root_project.root.clone(),
            ecosystem,
            manifests: root_project.manifests.clone(),
        })
        .collect()
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn run_one(
    ports: &Ports<'_>,
    project: &Project,
    tool: &Tool,
    targets: &[String],
) -> ExternalSlopReport {
    match ports.runner.run(&tool.command, targets) {
        Err(e) => ExternalSlopReport {
            engine: tool.name.clone(),
            status: CheckStatus::Error,
            health_score: None,
            findings_count: 0,
            findings: Vec::new(),
            detail: Some(e.to_string()),
        },
        Ok(out) if out.timed_out => ExternalSlopReport {
            engine: tool.name.clone(),
            status: CheckStatus::Timeout,
            health_score: None,
            findings_count: 0,
            findings: Vec::new(),
            detail: Some(format!(
                "{} timed out after {}s",
                tool.name,
                tool.command.timeout.as_secs()
            )),
        },
        Ok(out) => {
            let health_score = ports.slop.external_health_score(tool, &out);
            match ports.detector.parse(project, tool, &out) {
                Ok(mut findings) => {
                    findings.sort_by(|a, b| {
                        (&a.location.path, a.location.line, &a.rule).cmp(&(
                            &b.location.path,
                            b.location.line,
                            &b.rule,
                        ))
                    });
                    let findings_count = findings.len();
                    let status = if findings_count == 0 {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    };
                    ExternalSlopReport {
                        engine: tool.name.clone(),
                        status,
                        health_score,
                        findings_count,
                        findings,
                        detail: None,
                    }
                }
                Err(e) => ExternalSlopReport {
                    engine: tool.name.clone(),
                    status: CheckStatus::Error,
                    health_score,
                    findings_count: 0,
                    findings: Vec::new(),
                    detail: Some(e.to_string()),
                },
            }
        }
    }
}
