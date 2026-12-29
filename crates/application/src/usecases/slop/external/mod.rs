//! Multi-ecosystem external sloppiness orchestration for `AuditSlop`.

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod external_test;
mod targets;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hookah_domain::finding::Finding;
use hookah_domain::path::display_path;
use hookah_domain::project::{Ecosystem, Manifest, Project, locate_project};
use hookah_domain::session::Phase;
use hookah_domain::slop::{ExternalSlopEngine, ExternalSlopReport};
use hookah_domain::toolchain::{CheckKind, Tool, Toolchain};
use hookah_domain::verdict::CheckStatus;

use self::targets::{GroupedTarget, group_targets, push_unique};
use crate::Ports;

pub(super) use self::targets::ExternalTarget;

#[derive(Default)]
struct RunState {
    executed: BTreeSet<(String, PathBuf, Vec<String>)>,
    missing: BTreeSet<(String, PathBuf)>,
    reports: Vec<ExternalSlopReport>,
}

struct AuditContext<'a> {
    ports: &'a Ports<'a>,
    audit_root: &'a Path,
    discovered_files: &'a [PathBuf],
    manifests_by_dir: RefCell<BTreeMap<PathBuf, Vec<Manifest>>>,
}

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
    let ctx = AuditContext {
        ports,
        audit_root: &root_project.root,
        discovered_files,
        manifests_by_dir: RefCell::new(BTreeMap::new()),
    };
    let mut state = RunState::default();
    for (project, project_targets) in groups {
        run_project_external(&ctx, &project, &project_targets, &mut state);
    }
    state.reports
}

fn run_project_external(
    ctx: &AuditContext<'_>,
    project: &Project,
    project_targets: &[GroupedTarget],
    state: &mut RunState,
) {
    let config = ctx.ports.slop.config_for(project);
    if !config.external.enabled || !has_supported_target(ctx, project, project_targets) {
        return;
    }
    match ctx.ports.detector.detect_external_slop(project) {
        Err(err) => state.reports.push(empty_report(
            "external-slop",
            CheckStatus::Error,
            None,
            err.to_string(),
        )),
        Ok(toolchain) => run_detected_toolchain(ctx, project, &toolchain, project_targets, state),
    }
}

fn run_detected_toolchain(
    ctx: &AuditContext<'_>,
    project: &Project,
    toolchain: &Toolchain,
    project_targets: &[GroupedTarget],
    state: &mut RunState,
) {
    for tool in toolchain.of_kind(CheckKind::Slop) {
        let tool_targets = targets_for_engine(ctx, project, &tool.name, project_targets);
        if tool_targets.is_empty() {
            continue;
        }
        let key = invocation_key(&tool.name, &project.root, &tool_targets);
        if !state.executed.insert(key) {
            continue;
        }
        let scoped = tool.for_phase(Phase::Stop);
        for specialized in &ctx
            .ports
            .detector
            .specialize(project, &scoped, &tool_targets)
        {
            state.reports.push(run_one(
                ctx.ports,
                ctx.audit_root,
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
        if targets_for_engine(ctx, project, &missing.name, project_targets).is_empty() {
            continue;
        }
        if !state
            .missing
            .insert((missing.name.clone(), project.root.clone()))
        {
            continue;
        }
        state.reports.push(empty_report(
            &missing.name,
            CheckStatus::Skipped,
            None,
            missing.hint.clone(),
        ));
    }
}

fn invocation_key(
    engine: &str,
    project_root: &Path,
    targets: &[String],
) -> (String, PathBuf, Vec<String>) {
    let mut sorted = targets.to_vec();
    sorted.sort();
    sorted.dedup();
    (engine.to_owned(), project_root.to_path_buf(), sorted)
}

fn has_supported_target(
    ctx: &AuditContext<'_>,
    project: &Project,
    targets: &[GroupedTarget],
) -> bool {
    ecosystem_engine(project.ecosystem)
        .is_some_and(|engine| !targets_for_engine(ctx, project, engine.name(), targets).is_empty())
}

fn ecosystem_engine(ecosystem: Ecosystem) -> Option<ExternalSlopEngine> {
    ExternalSlopEngine::for_ecosystem(ecosystem)
}

fn targets_for_engine(
    ctx: &AuditContext<'_>,
    project: &Project,
    engine_name: &str,
    targets: &[GroupedTarget],
) -> Vec<String> {
    let engine = ExternalSlopEngine::from_name(engine_name);
    let mut out = Vec::new();
    for target in targets {
        match target {
            GroupedTarget::Dir(dir) => {
                if project.ecosystem == Ecosystem::Cpp
                    && engine == Some(ExternalSlopEngine::Polyscan)
                {
                    for rel in
                        supported_files_in_dir(ctx, project, dir, ExternalSlopEngine::Polyscan)
                    {
                        push_unique(&mut out, rel);
                    }
                } else if engine.is_none_or(|eng| dir_has_supported_file(ctx, project, dir, eng)) {
                    push_unique(&mut out, dir.clone());
                }
            }
            GroupedTarget::File(file)
                if engine.is_none_or(|eng| {
                    file_supported_for(project.ecosystem, eng, Path::new(file))
                }) =>
            {
                push_unique(&mut out, file.clone());
            }
            GroupedTarget::File(_) => {}
        }
    }
    out
}

fn file_supported_for(ecosystem: Ecosystem, engine: ExternalSlopEngine, path: &Path) -> bool {
    ecosystem.can_check(path) && engine.supports_file(path)
}

fn supported_files_in_dir(
    ctx: &AuditContext<'_>,
    project: &Project,
    dir: &str,
    engine: ExternalSlopEngine,
) -> Vec<String> {
    let target_abs = if dir == "." {
        project.root.clone()
    } else {
        project.root.join(dir)
    };
    let mut files: Vec<String> = ctx
        .discovered_files
        .iter()
        .filter(|rel| file_supported_for(project.ecosystem, engine, rel))
        .filter_map(|rel| {
            let abs = ctx.audit_root.join(rel);
            if !abs.starts_with(&target_abs) || !owned_by_project(ctx, project, &abs) {
                return None;
            }
            let proj_rel = abs.strip_prefix(&project.root).ok()?;
            Some(proj_rel.to_string_lossy().replace('\\', "/"))
        })
        .collect();
    files.sort();
    files
}

fn dir_has_supported_file(
    ctx: &AuditContext<'_>,
    project: &Project,
    dir: &str,
    engine: ExternalSlopEngine,
) -> bool {
    let target_abs = if dir == "." {
        project.root.clone()
    } else {
        project.root.join(dir)
    };
    ctx.discovered_files.iter().any(|rel| {
        if !file_supported_for(project.ecosystem, engine, rel) {
            return false;
        }
        let abs = ctx.audit_root.join(rel);
        abs.starts_with(&target_abs) && owned_by_project(ctx, project, &abs)
    })
}

fn owned_by_project(ctx: &AuditContext<'_>, project: &Project, abs_file: &Path) -> bool {
    let dir = abs_file.parent().unwrap_or(abs_file).to_path_buf();
    let mut cache = ctx.manifests_by_dir.borrow_mut();
    let manifests = cache.entry(dir).or_insert_with(|| {
        ctx.ports
            .locator
            .manifests_above(abs_file)
            .unwrap_or_default()
    });
    match locate_project(abs_file, manifests) {
        Some(located) => !located.root.starts_with(&project.root) || located.root == project.root,
        None => true,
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
