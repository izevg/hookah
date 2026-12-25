//! Stop-phase built-in and external sloppiness analysis helpers.

use std::path::Path;

use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::path::display_path;
use hookah_domain::project::Project;
use hookah_domain::session::Phase;
use hookah_domain::slop::{
    SlopConfig, SlopMode, clone_findings, hotspot_findings, is_hotspot_rule, regression_notice,
    score_project,
};
use hookah_domain::toolchain::{CheckKind, Toolchain};
use hookah_domain::verdict::{CheckPolicy, CheckRecord, Notice};

use super::PreparedProject;
use crate::ports::Ports;
use crate::usecases::request::{ExternalSlopContext, RunLog};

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
    let project_slop = match input
        .ports
        .slop
        .analyze_project(input.project, input.config)
    {
        Ok(project_slop) => project_slop,
        Err(e) => {
            let detail = format!("slop: {e}");
            log.checks.push(CheckRecord::error(
                "hookah-slop",
                CheckKind::Slop,
                detail.clone(),
            ));
            log.fail(detail);
            return None;
        }
    };
    let score = score_project(&project_slop, &input.config.thresholds);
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
    let findings = input.policy.apply_waivers(Some("hookah-slop"), findings);
    let regression = unwaived_regression(snapshot, &score, input);
    let count = findings.len() + usize::from(regression.is_some());
    let record = if count == 0 {
        CheckRecord::pass("hookah-slop", CheckKind::Slop)
    } else {
        CheckRecord::fail("hookah-slop", CheckKind::Slop, count)
    };
    log.checks.push(record);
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
    (!input.policy.is_waived(&finding, Some("hookah-slop"))).then_some(finding.message)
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
        SlopMode::Block => log.findings.push(
            Finding::new(
                CheckKind::Slop,
                Severity::Warning,
                Location::file(display_path(project_root, display_root)),
                message,
            )
            .with_rule("slop/regression"),
        ),
    }
}
