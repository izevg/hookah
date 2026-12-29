//! Stop-phase built-in and external sloppiness analysis helpers.

use std::path::Path;
use std::time::Instant;

use hookah_domain::light::CheckPolicy;
use hookah_domain::project::Project;
use hookah_domain::session::Phase;
use hookah_domain::slop::{
    EvidenceVector, PROJECT_SCOPE, SlopConfig, SlopMode, SlopSummary, clone_findings, compare,
    is_hotspot_rule,
};
use hookah_domain::toolchain::Toolchain;
use hookah_domain::verdict::CheckStatus;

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

pub(crate) fn run_slop(input: &StopSlopInput<'_>, log: &mut RunLog) -> Option<SlopSummary> {
    if input.config.mode == SlopMode::Off {
        return None;
    }
    let summary = run_builtin_slop(input, log);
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
    summary
}

fn run_builtin_slop(input: &StopSlopInput<'_>, log: &mut RunLog) -> Option<SlopSummary> {
    let scope = input
        .prep
        .touched
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let started = Instant::now();
    let (project, evidence) = match input
        .ports
        .slop
        .analyze_project_evidence(input.project, input.config)
    {
        Ok(measured) => measured,
        Err(e) => {
            let mode = input.policy.effective_slop_mode(input.config.mode);
            let comparison = compare(
                input.prep.filter.slop_prior(),
                [],
                &Default::default(),
                input.config,
                PROJECT_SCOPE,
                mode,
            );
            log.report_slop_diagnostics(&comparison);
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
    let vector = EvidenceVector::from_project(&project, &evidence, input.config, None);
    let mode = input.policy.effective_slop_mode(input.config.mode);
    let touched = project
        .files
        .iter()
        .filter(|file| input.prep.touched.contains(&file.path));
    let comparison = compare(
        input.prep.filter.slop_prior(),
        touched.clone(),
        &evidence,
        input.config,
        PROJECT_SCOPE,
        mode,
    );
    log.report_slop_diagnostics(&comparison);
    for reason in vector.reasons() {
        log.notices
            .push(hookah_domain::verdict::Notice::Advisory(format!(
                "slop evidence: {reason}"
            )));
    }
    let findings = input
        .policy
        .apply_finding_waivers(Some("hookah-slop"), comparison.findings);
    let mut sites: Vec<_> = touched
        .filter(|file| !file.is_test)
        .flat_map(|file| {
            file.findings
                .iter()
                .filter(|finding| {
                    !is_hotspot_rule(finding.rule.as_deref())
                        && finding.rule.as_deref() != Some("slop/duplication")
                })
                .cloned()
        })
        .collect();
    if input.config.rules.duplication {
        sites.extend(clone_findings(
            &project.production_clones,
            Some(&input.prep.touched),
        ));
    }
    let advisories = input
        .policy
        .apply_finding_waivers(Some("hookah-slop"), input.prep.filter.apply(sites));
    let count = findings.len() + advisories.len();
    let status = if count == 0 {
        CheckStatus::Pass
    } else {
        CheckStatus::Fail
    };
    log.record_slop_check(status, elapsed_ms(started), scope, count, None);
    log.report_slop(
        mode,
        findings,
        &input.project.root,
        input.display_root,
        input.report_limit,
    );
    log.report_slop(
        SlopMode::Warn,
        advisories,
        &input.project.root,
        input.display_root,
        input.report_limit,
    );
    Some(vector.summary())
}
