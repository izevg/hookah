//! Stop-phase built-in and external sloppiness analysis helpers.

use std::path::Path;
use std::time::Instant;

use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::light::CheckPolicy;
use hookah_domain::path::display_path;
use hookah_domain::project::Project;
use hookah_domain::session::{ChangedLines, FileRole, Phase};
use hookah_domain::slop::{
    ProjectSlop, SlopConfig, SlopMode, clone_findings, hotspot_findings, is_hotspot_rule,
    regression_notice, score_project,
};
use hookah_domain::toolchain::{CheckKind, Toolchain};
use hookah_domain::verdict::{CheckStatus, Notice};

use super::PreparedProject;
use crate::ports::Ports;
use crate::usecases::request::{ExternalSlopContext, RunLog, elapsed_ms};

pub(crate) struct StopSlopInput<'a> {
    pub ports: &'a Ports<'a>,
    pub project: &'a Project,
    pub toolchain: &'a Toolchain,
    pub config: &'a SlopConfig,
    pub policy: &'a CheckPolicy,
    pub prep: &'a PreparedProject,
    pub display_root: &'a Path,
    pub report_limit: usize,
}

pub(crate) fn run_slop(input: &StopSlopInput<'_>, log: &mut RunLog) -> Option<u8> {
    if input.config.mode == SlopMode::Off {
        return None;
    }
    let slop_index = run_builtin_slop(input, log);
    let ctx = ExternalSlopContext {
        ports: input.ports,
        project: input.project,
        phase: Phase::Stop,
        targets: &input.prep.static_targets,
        filter: &input.prep.filter,
        mode: input.config.mode,
        policy: input.policy,
        display_root: input.display_root,
        limit: input.report_limit,
    };
    log.run_external_slop_tools(&ctx, input.toolchain, &input.config.external);
    slop_index
}

fn run_builtin_slop(input: &StopSlopInput<'_>, log: &mut RunLog) -> Option<u8> {
    let scope: Vec<String> = input
        .prep
        .touched
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let started = Instant::now();
    let project_slop =
        match input
            .ports
            .slop
            .analyze_project_with_roles(input.project, input.config, &|rel| {
                input.ports.detector.classify(
                    input.project,
                    &input.project.root.join(rel),
                    &ChangedLines::All,
                ) == FileRole::Test
            }) {
            Ok(project_slop) => project_slop,
            Err(e) => {
                log.record_slop_check(
                    CheckStatus::Error,
                    elapsed_ms(started),
                    scope,
                    0,
                    Some(format!("slop: {e}")),
                );
                return None;
            }
        };
    let duration_ms = elapsed_ms(started);
    let score = score_project(&project_slop, &input.config.thresholds);
    let snapshot = input.prep.filter.slop_snapshot();
    let findings = collect_builtin_findings(project_slop, input);
    let regression = unwaived_regression(snapshot, &score, input);
    let count = findings.len() + usize::from(regression.is_some());
    let status = if count > 0 {
        CheckStatus::Fail
    } else {
        CheckStatus::Pass
    };
    log.record_slop_check(status, duration_ms, scope, count, None);
    let effective_mode = input.policy.effective_slop_mode(input.config.mode);
    log.report_slop(
        effective_mode,
        findings,
        &input.project.root,
        input.display_root,
        input.report_limit,
    );
    if let Some(message) = regression {
        report_regression(
            effective_mode,
            message,
            &input.project.root,
            input.display_root,
            log,
        );
    }
    Some(score.index)
}

fn collect_builtin_findings(project_slop: ProjectSlop, input: &StopSlopInput<'_>) -> Vec<Finding> {
    let snapshot = input.prep.filter.slop_snapshot();
    let mut discrete = Vec::new();
    let mut hotspots = Vec::new();
    for file_slop in project_slop
        .files
        .into_iter()
        .filter(|file| input.prep.touched.contains(&file.path))
    {
        if input.config.rules.complexity {
            hotspots.extend(hotspot_findings(
                &file_slop,
                &input.config.thresholds,
                snapshot,
            ));
        }
        discrete.extend(file_slop.findings.into_iter().filter(|f| {
            !is_hotspot_rule(f.rule.as_deref()) && f.rule.as_deref() != Some("slop/duplication")
        }));
    }
    if input.config.rules.duplication {
        discrete.extend(clone_findings(
            &project_slop.production_clones,
            Some(&input.prep.touched),
        ));
    }
    if snapshot.is_none() {
        hotspots.retain(|f| input.prep.filter.keeps(f));
    }
    let mut findings = input.prep.filter.apply(discrete);
    findings.extend(hotspots);
    input
        .policy
        .apply_finding_waivers(Some("hookah-slop"), findings)
}

fn unwaived_regression(
    snapshot: Option<&hookah_domain::slop::SlopSnapshot>,
    score: &hookah_domain::slop::SlopScore,
    input: &StopSlopInput<'_>,
) -> Option<String> {
    let message =
        snapshot.and_then(|before| regression_notice(before, score, &input.config.thresholds))?;
    let finding = Finding::new(
        CheckKind::Slop,
        Severity::Warning,
        Location::file("."),
        message,
    )
    .with_rule("slop/regression");
    (!input
        .policy
        .is_finding_waived(&finding, Some("hookah-slop")))
    .then_some(finding.message)
}

fn report_regression(
    mode: SlopMode,
    message: String,
    project_root: &Path,
    display_root: &Path,
    log: &mut RunLog,
) {
    match mode {
        SlopMode::Off => {}
        SlopMode::Warn => log.notices.push(Notice::Advisory(message)),
        SlopMode::Block => log.push_findings(
            vec![
                Finding::new(
                    CheckKind::Slop,
                    Severity::Warning,
                    Location::file(display_path(project_root, display_root)),
                    message,
                )
                .with_rule("slop/regression"),
            ],
            None,
        ),
    }
}
