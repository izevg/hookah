//! Specialize tools, run their commands, and record parsed outcomes.
use super::{ExternalSlopContext, RunLog, elapsed_ms, prefixed_error};
use crate::ports::Ports;
use hookah_domain::finding::Finding;
use hookah_domain::project::Project;
use hookah_domain::session::Phase;
use hookah_domain::slop::{ExternalSlopConfig, ExternalSlopEngine};
use hookah_domain::toolchain::{CheckKind, Tool, Toolchain};
use hookah_domain::verdict::{CheckRecord, CheckStatus};
use std::path::Path;
use std::time::Instant;

impl RunLog {
    /// Runs `tool` on `targets` for `phase`, then parses its output. The detector may turn the
    /// tool into several commands with narrowed scopes, or skip uncovered targets. Every error
    /// becomes a failure entry and check record; uncovered targets become skipped check records.
    /// Returns whether at least one specialized command executed.
    pub fn run_tool(
        &mut self,
        ports: &Ports<'_>,
        project: &Project,
        phase: Phase,
        tool: &Tool,
        targets: &[String],
    ) -> bool {
        let scoped = tool.for_phase(phase);
        let spec = ports
            .detector
            .specialize_with_coverage(project, &scoped, targets);
        for item in &spec.commands {
            self.run_tool_direct(ports, project, &item.tool, &item.covered);
        }
        for skip in spec.skipped {
            self.record_skipped(tool.kind, &tool.name, skip.targets, skip.reason);
        }
        !spec.commands.is_empty()
    }

    /// Runs one already-specialized `tool` on `targets` without calling `specialize` again.
    pub fn run_tool_direct(
        &mut self,
        ports: &Ports<'_>,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) {
        struct ToolCleanupGuard<'a> {
            detector: &'a dyn crate::ports::ToolchainDetector,
            project: &'a Project,
            tool: &'a Tool,
        }
        impl Drop for ToolCleanupGuard<'_> {
            fn drop(&mut self) {
                self.detector.cleanup_tool(self.project, self.tool);
            }
        }
        let _cleanup = ToolCleanupGuard {
            detector: ports.detector,
            project,
            tool,
        };
        let started = Instant::now();
        let result = ports.runner.run(&tool.command, targets);
        let duration_ms = elapsed_ms(started);
        self.record_tool_result(ports, project, tool, targets, duration_ms, result);
    }

    /// Records a timed-out or errored check with its duration, scope, and failure reason.
    pub fn record_problem(
        &mut self,
        kind: CheckKind,
        tool: impl Into<String>,
        status: CheckStatus,
        duration_ms: u64,
        scope: Vec<String>,
        reason: String,
    ) {
        self.fail(reason.clone());
        let rec = CheckRecord::new(&self.project_display, kind, tool, status)
            .with_duration_ms(duration_ms)
            .with_scope(scope)
            .with_reason(reason);
        self.push_check(rec);
    }

    /// Runs external sloppiness tools for `ctx.phase` when enabled by `config`.
    pub fn run_external_slop_tools(
        &mut self,
        ctx: &ExternalSlopContext<'_>,
        toolchain: &Toolchain,
        config: &ExternalSlopConfig,
    ) {
        if !config.runs_in(ctx.phase) {
            if config.enabled {
                for tool in toolchain.of_kind(CheckKind::Slop) {
                    self.record_skipped(
                        CheckKind::Slop,
                        &tool.name,
                        Vec::new(),
                        "configured for stop phase only",
                    );
                }
            }
            return;
        }
        if ctx.targets.is_empty() {
            return;
        }
        let effective_mode = ctx.policy.effective_slop_mode(ctx.mode);
        for tool in toolchain.of_kind(CheckKind::Slop) {
            let eco_targets: Vec<String> = ctx
                .targets
                .iter()
                .filter(|rel| ctx.project.ecosystem.can_check(Path::new(rel.as_str())))
                .cloned()
                .collect();
            let tool_targets = ExternalSlopEngine::filter_targets(&tool.name, &eco_targets);
            if tool_targets.is_empty() {
                continue;
            }
            let scoped = tool.for_phase(ctx.phase);
            for tool in &ctx
                .ports
                .detector
                .specialize(ctx.project, &scoped, &tool_targets)
            {
                let started = Instant::now();
                let result = ctx.ports.runner.run(&tool.command, &tool_targets);
                let duration_ms = elapsed_ms(started);
                let Some(found) = self.parse_tool_result(
                    ctx.ports,
                    ctx.project,
                    tool,
                    &tool_targets,
                    duration_ms,
                    result,
                ) else {
                    continue;
                };
                let filtered = ctx
                    .policy
                    .apply_finding_waivers(Some(&tool.name), ctx.filter.apply(found));
                let count = filtered.len();
                let status = if count > 0 {
                    CheckStatus::Fail
                } else {
                    CheckStatus::Pass
                };
                let rec =
                    CheckRecord::new(&self.project_display, CheckKind::Slop, &tool.name, status)
                        .with_duration_ms(duration_ms)
                        .with_scope(tool_targets.clone())
                        .with_findings_count(count);
                self.push_check(rec);
                self.report_slop(
                    effective_mode,
                    filtered,
                    &ctx.project.root,
                    ctx.display_root,
                    ctx.limit,
                );
            }
        }
    }

    fn record_tool_result(
        &mut self,
        ports: &Ports<'_>,
        project: &Project,
        tool: &Tool,
        targets: &[String],
        duration_ms: u64,
        result: Result<crate::ports::ProcessOutput, crate::PortError>,
    ) {
        let Some(outcome) =
            self.parse_tool_outcome(ports, project, tool, targets, duration_ms, result)
        else {
            return;
        };
        let has_findings = !outcome.findings.is_empty();
        if has_findings || outcome.incomplete.is_none() {
            let count = outcome.findings.len();
            let status = if count > 0 {
                CheckStatus::Fail
            } else {
                CheckStatus::Pass
            };
            let rec = CheckRecord::new(&self.project_display, tool.kind, &tool.name, status)
                .with_duration_ms(duration_ms)
                .with_scope(targets.to_vec())
                .with_findings_count(count);
            let idx = self.push_check(rec);
            self.push_findings(outcome.findings, Some(idx));
        }
        if let Some(reason) = outcome.incomplete {
            let detail = prefixed_error(&tool.name, &reason);
            self.fail(detail.clone());
            self.record_skipped(tool.kind, &tool.name, targets.to_vec(), detail);
        }
    }

    fn parse_tool_result(
        &mut self,
        ports: &Ports<'_>,
        project: &Project,
        tool: &Tool,
        targets: &[String],
        duration_ms: u64,
        result: Result<crate::ports::ProcessOutput, crate::PortError>,
    ) -> Option<Vec<Finding>> {
        self.parse_tool_outcome(ports, project, tool, targets, duration_ms, result)
            .map(|outcome| outcome.findings)
    }

    fn parse_tool_outcome(
        &mut self,
        ports: &Ports<'_>,
        project: &Project,
        tool: &Tool,
        targets: &[String],
        duration_ms: u64,
        result: Result<crate::ports::ProcessOutput, crate::PortError>,
    ) -> Option<crate::ports::ParseOutcome> {
        let scope = targets.to_vec();
        match result {
            Err(e) => {
                self.record_tool_problem(
                    tool,
                    CheckStatus::Error,
                    duration_ms,
                    scope,
                    prefixed_error(&tool.name, &e.to_string()),
                );
                None
            }
            Ok(out) if out.timed_out => {
                self.record_tool_problem(
                    tool,
                    CheckStatus::Timeout,
                    duration_ms,
                    scope,
                    format!(
                        "{} timed out after {}s",
                        tool.name,
                        tool.command.timeout.as_secs()
                    ),
                );
                None
            }
            Ok(out) => match ports.detector.parse_with_coverage(project, tool, &out) {
                Ok(outcome) => Some(outcome),
                Err(e) => {
                    self.record_tool_problem(
                        tool,
                        CheckStatus::Error,
                        duration_ms,
                        scope,
                        prefixed_error(&tool.name, &e.to_string()),
                    );
                    None
                }
            },
        }
    }

    fn record_tool_problem(
        &mut self,
        tool: &Tool,
        status: CheckStatus,
        duration_ms: u64,
        scope: Vec<String>,
        reason: String,
    ) {
        self.record_problem(tool.kind, &tool.name, status, duration_ms, scope, reason);
    }
}
