//! Use case input and output, and the run log shared by both use cases.
//!
//! `EditRequest` (changed file) and `StopRequest` (repository root) come in, and an `Outcome`
//! (verdict plus notices) goes out. Harness adapters translate to and from these.
//!
//! A `StartRequest` (session start) asks for the session baseline.
//!
//! The edit and stop requests carry the agent session id when the harness provides one; it keys
//! the baseline. Both requests carry a display root, the directory where the agent stands (the
//! harness `cwd`). Finding paths are rendered relative to it, or absolute when they lie outside
//! it. Filtering works on project-relative paths; only the final rendering uses the display root.

mod slop_error;

use std::path::{Path, PathBuf};
use std::time::Instant;

use hookah_domain::finding::Finding;
use hookah_domain::light::{CheckPolicy, Skip, evaluate_policy};
use hookah_domain::path::display_path;
use hookah_domain::project::Project;
use hookah_domain::session::Phase;
use hookah_domain::slop::{ExternalSlopConfig, ExternalSlopEngine, SlopMode};
use hookah_domain::toolchain::{CheckKind, Tool, Toolchain};
use hookah_domain::verdict::{CheckRecord, CheckStatus, Notice, Report, ReportingFilter, Verdict};

use crate::ports::Ports;

/// Input of the edit phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditRequest {
    /// Absolute path of the file the agent just changed.
    pub file: PathBuf,
    /// Absolute directory finding paths are rendered relative to.
    pub display_root: PathBuf,
    /// The agent session id, if the harness provides one.
    pub session: Option<String>,
}

impl EditRequest {
    /// Builds a request for `file`; `display_root` is the harness `cwd`.
    pub fn new(file: impl Into<PathBuf>, display_root: impl Into<PathBuf>) -> Self {
        Self {
            file: file.into(),
            display_root: display_root.into(),
            session: None,
        }
    }

    /// Tags the request with the agent session id.
    #[must_use]
    pub fn with_session(mut self, session: Option<String>) -> Self {
        self.session = session;
        self
    }

    /// The edited file as shown to the agent: the same rule as for finding paths.
    pub fn shown_file(&self) -> PathBuf {
        display_path(&self.file, &self.display_root)
    }
}

/// Input of the stop phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopRequest {
    /// Absolute root (normally the repository root) to look for changed files under.
    pub root: PathBuf,
    /// Absolute directory finding paths are rendered relative to.
    pub display_root: PathBuf,
    /// The agent session id, if the harness provides one.
    pub session: Option<String>,
}

impl StopRequest {
    /// Builds a request; the display root defaults to `root`, the harness `cwd`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            display_root: root.clone(),
            root,
            session: None,
        }
    }

    /// Tags the request with the agent session id.
    #[must_use]
    pub fn with_session(mut self, session: Option<String>) -> Self {
        self.session = session;
        self
    }

    /// Renders finding paths relative to `display_root` instead of `root`.
    pub fn with_display_root(mut self, display_root: impl Into<PathBuf>) -> Self {
        self.display_root = display_root.into();
        self
    }
}

/// Input of the session start: the agent session began in `cwd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRequest {
    /// Absolute directory the agent works in.
    pub cwd: PathBuf,
    /// The agent session id.
    pub session: String,
}

impl StartRequest {
    /// Builds a request.
    pub fn new(cwd: impl Into<PathBuf>, session: impl Into<String>) -> Self {
        Self {
            cwd: cwd.into(),
            session: session.into(),
        }
    }
}

/// What the use case hands back to the harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The decision.
    pub verdict: Verdict,
    /// Extra messages for the agent, shown whatever the verdict is.
    pub notices: Vec<Notice>,
}

impl Outcome {
    /// Nothing to report.
    pub fn pass() -> Self {
        Self {
            verdict: Verdict::Pass,
            notices: vec![],
        }
    }

    /// `hookah` could not do its job; never blocks the agent.
    pub fn degraded(reason: impl Into<String>) -> Self {
        Self {
            verdict: Verdict::Degraded(reason.into()),
            notices: vec![],
        }
    }
}

/// Full execution result of an edit or stop check, including per-check evidence and policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRun {
    /// The verdict and notices handed to callers and harnesses.
    pub outcome: Outcome,
    /// Per-check execution records in run order.
    pub checks: Vec<CheckRecord>,
    /// Verification policy evaluated for this run.
    pub policy: CheckPolicy,
    /// Checked file paths rendered relative to the display root.
    pub scope: Vec<PathBuf>,
}

impl CheckRun {
    /// Empty passing run with the active policy and scope.
    pub fn pass(policy: CheckPolicy, scope: Vec<PathBuf>) -> Self {
        Self {
            outcome: Outcome::pass(),
            checks: Vec::new(),
            policy,
            scope,
        }
    }
}

/// Shared inputs for running external sloppiness tools in a hook phase.
pub(crate) struct ExternalSlopContext<'a> {
    pub ports: &'a Ports<'a>,
    pub project: &'a Project,
    pub phase: Phase,
    pub targets: &'a [String],
    pub filter: &'a ReportingFilter,
    pub mode: SlopMode,
    pub policy: &'a CheckPolicy,
    pub display_root: &'a Path,
    pub limit: usize,
}

/// Collects findings, notices, per-check records, and failures while tools run.
#[derive(Clone)]
pub(crate) struct RunLog {
    pub findings: Vec<Finding>,
    pub notices: Vec<Notice>,
    pub checks: Vec<CheckRecord>,
    finding_checks: Vec<Option<usize>>,
    failures: Vec<String>,
    project_display: PathBuf,
}

impl Default for RunLog {
    fn default() -> Self {
        Self::for_project(PathBuf::from("."))
    }
}

impl RunLog {
    /// Creates a log whose recorded checks are attributed to `project_display`.
    pub fn for_project(project_display: PathBuf) -> Self {
        Self {
            findings: Vec::new(),
            notices: Vec::new(),
            checks: Vec::new(),
            finding_checks: Vec::new(),
            failures: Vec::new(),
            project_display,
        }
    }

    /// Records a degradation reason once.
    pub fn fail(&mut self, reason: String) {
        if !self.failures.contains(&reason) {
            self.failures.push(reason);
        }
    }

    /// Appends one check record and returns its index.
    pub fn push_check(&mut self, record: CheckRecord) -> usize {
        let index = self.checks.len();
        self.checks.push(record);
        index
    }

    /// Records a skipped check without emitting a degradation failure.
    pub fn record_skipped(
        &mut self,
        kind: CheckKind,
        tool: impl Into<String>,
        scope: Vec<String>,
        reason: impl Into<String>,
    ) {
        let record = CheckRecord::new(&self.project_display, kind, tool, CheckStatus::Skipped)
            .with_scope(scope)
            .with_reason(reason);
        self.push_check(record);
    }

    /// Records an error check alongside its degradation reason.
    pub fn record_error(
        &mut self,
        kind: CheckKind,
        tool: impl Into<String>,
        scope: Vec<String>,
        reason: String,
    ) {
        self.fail(reason.clone());
        let record = CheckRecord::new(&self.project_display, kind, tool, CheckStatus::Error)
            .with_scope(scope)
            .with_reason(reason);
        self.push_check(record);
    }

    /// Tells the agent a check was skipped because its input was over budget. Never a failure.
    pub fn skipped(&mut self, skip: &Skip) {
        let notice = Notice::Degraded(skip.to_string());
        if !self.notices.contains(&notice) {
            self.notices.push(notice);
        }
    }

    /// Appends findings linked to an optional check record index.
    pub fn push_findings(&mut self, findings: Vec<Finding>, check_idx: Option<usize>) {
        let count = findings.len();
        self.findings.extend(findings);
        self.finding_checks
            .extend(std::iter::repeat_n(check_idx, count));
    }

    /// The degradation reasons recorded so far.
    pub fn failures(&self) -> &[String] {
        &self.failures
    }

    /// Number of degradation reasons recorded so far.
    pub fn failure_count(&self) -> usize {
        self.failures.len()
    }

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

    /// Records the execution outcome of the native slop analyzer.
    pub fn record_slop_check(
        &mut self,
        status: CheckStatus,
        duration_ms: u64,
        scope: Vec<String>,
        findings_count: usize,
        reason: Option<String>,
    ) {
        let mut rec = CheckRecord::new(
            &self.project_display,
            CheckKind::Slop,
            "hookah-slop",
            status,
        )
        .with_duration_ms(duration_ms)
        .with_scope(scope)
        .with_findings_count(findings_count);
        if let Some(text) = reason {
            self.fail(text.clone());
            rec = rec.with_reason(text);
        }
        self.push_check(rec);
    }

    /// Drops duplicate findings at the exact same location emitted across distinct check runs of
    /// the same tool (such as multiple C/C++ translation units including the same header), keeping
    /// the first occurrence while preserving distinct locations and within-process findings.
    pub fn dedup_cross_check_findings(&mut self) {
        let findings = std::mem::take(&mut self.findings);
        let mut owners = std::mem::take(&mut self.finding_checks);
        owners.resize(findings.len(), None);
        let mut kept_findings = Vec::with_capacity(findings.len());
        let mut kept_owners = Vec::with_capacity(owners.len());
        let mut seen: Vec<(String, Finding, Option<usize>)> = Vec::new();
        for (finding, owner) in findings.into_iter().zip(owners) {
            let tool_name = owner
                .and_then(|idx| self.checks.get(idx))
                .map(|record| record.tool.as_str())
                .unwrap_or_default();
            let duplicate = seen.iter().any(|(prev_tool, prev_finding, prev_owner)| {
                prev_tool == tool_name && prev_owner != &owner && prev_finding == &finding
            });
            if duplicate {
                continue;
            }
            seen.push((tool_name.to_owned(), finding.clone(), owner));
            kept_findings.push(finding);
            kept_owners.push(owner);
        }
        self.findings = kept_findings;
        self.finding_checks = kept_owners;
    }

    /// Keeps reportable findings (by project-relative path), drops waived findings, updates
    /// post-filter per-check counts, and renders finding paths relative to `display_root`.
    pub fn filter(
        &mut self,
        filter: &ReportingFilter,
        policy: &CheckPolicy,
        project_root: &Path,
        display_root: &Path,
    ) {
        self.dedup_cross_check_findings();
        let findings = std::mem::take(&mut self.findings);
        let mut owners = std::mem::take(&mut self.finding_checks);
        owners.resize(findings.len(), None);
        let mask = filter.keep_mask(&findings);
        let mut counts = vec![0usize; self.checks.len()];
        let mut kept = Vec::new();
        let mut kept_owners = Vec::new();
        for ((finding, owner), pass_filter) in findings.into_iter().zip(owners).zip(mask) {
            if !pass_filter {
                continue;
            }
            let tool_name = owner
                .and_then(|idx| self.checks.get(idx))
                .map(|record| record.tool.as_str());
            if policy.is_finding_waived(&finding, tool_name) {
                continue;
            }
            if let Some(idx) = owner {
                counts[idx] += 1;
            }
            kept.push(finding);
            kept_owners.push(owner);
        }
        for (idx, record) in self.checks.iter_mut().enumerate() {
            if matches!(record.status, CheckStatus::Pass | CheckStatus::Fail) {
                let count = counts[idx];
                record.findings_count = count;
                record.status = if count > 0 {
                    CheckStatus::Fail
                } else {
                    CheckStatus::Pass
                };
            }
        }
        display_findings(&mut kept, project_root, display_root);
        self.findings = kept;
        self.finding_checks = kept_owners;
    }

    /// Evaluates `policy` for `phase` against recorded checks and appends strict failure findings.
    pub fn apply_policy(&mut self, policy: &CheckPolicy, phase: Phase) {
        let policy_findings =
            evaluate_policy(policy, phase, &mut self.checks, &self.project_display);
        self.push_findings(policy_findings, None);
    }

    /// Renders selected sloppiness findings in the requested mode.
    pub fn report_slop(
        &mut self,
        mode: SlopMode,
        mut findings: Vec<Finding>,
        project_root: &Path,
        display_root: &Path,
        limit: usize,
    ) {
        display_findings(&mut findings, project_root, display_root);
        match mode {
            SlopMode::Off => {}
            SlopMode::Warn => {
                if let Some(report) = Report::new(findings, limit) {
                    self.notices
                        .extend(report.lines().into_iter().map(Notice::Advisory));
                }
            }
            SlopMode::Block => self.push_findings(findings, None),
        }
    }

    /// Adds a `MissingTool` notice and `Skipped` check record for each missing tool whose kind
    /// satisfies `wanted`, and a notice (plus `Skipped` record when `skipped_tool` is set) for
    /// each tool note of such a kind.
    pub fn report_missing(&mut self, toolchain: &Toolchain, wanted: impl Fn(CheckKind) -> bool) {
        self.report_missing_matching(toolchain, &wanted, &wanted);
    }

    /// Like [`RunLog::report_missing`], also preserving notes flagged with
    /// [`hookah_domain::toolchain::ToolNote::always_in_phase`] whenever their kind belongs to
    /// `phase` (for example an explicitly invalid test configuration even with zero selected
    /// tests).
    pub fn report_missing_in_phase(
        &mut self,
        toolchain: &Toolchain,
        phase: Phase,
        wanted: impl Fn(CheckKind) -> bool,
    ) {
        let phase_kinds = phase.check_kinds();
        self.report_missing_matching(toolchain, &wanted, &wanted);
        for note in toolchain
            .notes()
            .iter()
            .filter(|n| n.always_in_phase && phase_kinds.contains(&n.kind) && !wanted(n.kind))
        {
            self.record_note(note);
        }
    }

    fn report_missing_matching(
        &mut self,
        toolchain: &Toolchain,
        wanted_note: impl Fn(CheckKind) -> bool,
        wanted_missing: impl Fn(CheckKind) -> bool,
    ) {
        for note in toolchain.notes().iter().filter(|n| wanted_note(n.kind)) {
            self.record_note(note);
        }
        for tool in toolchain
            .missing()
            .iter()
            .filter(|t| wanted_missing(t.kind))
        {
            let notice = Notice::MissingTool(tool.clone());
            if !self.notices.contains(&notice) {
                self.notices.push(notice);
            }
            self.record_skipped(
                tool.kind,
                tool.name.clone(),
                Vec::new(),
                format!("tool not installed: {}", tool.hint),
            );
        }
    }

    fn record_note(&mut self, note: &hookah_domain::toolchain::ToolNote) {
        let notice = Notice::Degraded(note.text.clone());
        if !self.notices.contains(&notice) {
            self.notices.push(notice);
        }
        if let Some(tool_name) = &note.skipped_tool {
            self.record_skipped(note.kind, tool_name.clone(), Vec::new(), note.text.clone());
        }
    }

    /// Moves everything from `other` into `self`, deduplicating root-wide `slop/regression`
    /// findings emitted when sibling ecosystems share one project root.
    pub fn absorb_sibling_root(&mut self, other: RunLog) {
        let base = self.checks.len();
        self.checks.extend(other.checks);
        let mut owners = other.finding_checks;
        owners.resize(other.findings.len(), None);
        for (finding, owner) in other.findings.into_iter().zip(owners) {
            let duplicate_regression = finding.rule.as_deref() == Some("slop/regression")
                && self.findings.contains(&finding);
            if duplicate_regression {
                continue;
            }
            self.findings.push(finding);
            self.finding_checks.push(owner.map(|i| i + base));
        }
        for n in other.notices {
            if !self.notices.contains(&n) {
                self.notices.push(n);
            }
        }
        for f in other.failures {
            self.fail(f);
        }
    }

    /// Moves everything from `other` into `self`.
    pub fn absorb(&mut self, other: RunLog) {
        let base = self.checks.len();
        self.checks.extend(other.checks);
        self.findings.extend(other.findings);
        self.finding_checks.extend(
            other
                .finding_checks
                .into_iter()
                .map(|idx| idx.map(|i| i + base)),
        );
        for n in other.notices {
            if !self.notices.contains(&n) {
                self.notices.push(n);
            }
        }
        for f in other.failures {
            self.fail(f);
        }
    }

    /// Decides the verdict: findings make `Fail`; failures alone make `Degraded`.
    pub fn finish(self, limit: usize) -> Outcome {
        let mut notices = self.notices;
        let verdict = match Report::new(self.findings, limit) {
            Some(report) => {
                notices.extend(self.failures.into_iter().map(Notice::Degraded));
                Verdict::Fail(report)
            }
            None if self.failures.is_empty() => Verdict::Pass,
            None => Verdict::Degraded(self.failures.join("; ")),
        };
        Outcome { verdict, notices }
    }

    /// Builds a [`CheckRun`] preserving recorded checks alongside the finalized [`Outcome`].
    pub fn finish_run(
        mut self,
        limit: usize,
        policy: CheckPolicy,
        scope: Vec<PathBuf>,
    ) -> CheckRun {
        let checks = std::mem::take(&mut self.checks);
        let outcome = self.finish(limit);
        CheckRun {
            outcome,
            checks,
            policy,
            scope,
        }
    }
}

/// Converts elapsed time since `started` to milliseconds, saturating at `u64::MAX`.
pub(crate) fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn prefixed_error(tool_name: &str, message: &str) -> String {
    if message.starts_with(&format!("{tool_name} "))
        || message.starts_with(&format!("{tool_name}:"))
    {
        message.to_owned()
    } else {
        format!("{tool_name}: {message}")
    }
}

fn display_findings(findings: &mut [Finding], project_root: &Path, display_root: &Path) {
    for finding in findings {
        finding.location.path =
            display_path(&project_root.join(&finding.location.path), display_root);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use hookah_domain::finding::{Location, Severity};
    use hookah_domain::project::Ecosystem;

    use super::*;
    use crate::PortError;
    use crate::ports::fakes::{World, tool};

    fn project() -> Project {
        Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Rust,
            manifests: vec![],
        }
    }

    #[derive(Default)]
    struct CoverageDetector {
        findings: Vec<Finding>,
        cleaned: std::cell::RefCell<Vec<String>>,
    }

    impl crate::ports::ToolchainDetector for CoverageDetector {
        fn detect(&self, _: &Project) -> Result<Toolchain, PortError> {
            Ok(Toolchain::default())
        }

        fn select_tests(
            &self,
            _: &Project,
            _: &[PathBuf],
        ) -> Result<hookah_domain::toolchain::TestSelection, PortError> {
            Ok(hookah_domain::toolchain::TestSelection::None)
        }

        fn parse(
            &self,
            _: &Project,
            _: &Tool,
            _: &crate::ports::ProcessOutput,
        ) -> Result<Vec<Finding>, PortError> {
            Ok(self.findings.clone())
        }

        fn parse_with_coverage(
            &self,
            _: &Project,
            _: &Tool,
            _: &crate::ports::ProcessOutput,
        ) -> Result<crate::ports::ParseOutcome, PortError> {
            Ok(crate::ports::ParseOutcome {
                findings: self.findings.clone(),
                incomplete: Some("incomplete capture".into()),
            })
        }

        fn cleanup_tool(&self, _: &Project, tool: &Tool) {
            self.cleaned.borrow_mut().push(tool.name.clone());
        }
    }

    fn warning(message: &str) -> Finding {
        Finding::new(
            CheckKind::Lint,
            Severity::Warning,
            Location::line("header.h", 7),
            message,
        )
    }

    #[test]
    fn tool_resources_are_cleaned_after_runner_error() {
        let mut world = World::new("/r/Cargo.toml", vec![]);
        world.run_fails.push("clang-tidy".into());
        let detector = CoverageDetector::default();
        let mut ports = world.ports();
        ports.detector = &detector;
        let mut log = RunLog::default();

        log.run_tool_direct(
            &ports,
            &project(),
            &tool("clang-tidy", CheckKind::Lint),
            &[],
        );

        assert_eq!(detector.cleaned.into_inner(), ["clang-tidy"]);
    }

    #[test]
    fn incomplete_coverage_records_only_checks_with_verified_findings_or_a_skip_reason() {
        let world = World::new("/r/Cargo.toml", vec![]);
        let empty = CoverageDetector::default();
        let partial = CoverageDetector {
            findings: vec![warning("verified")],
            ..Default::default()
        };
        let mut ports = world.ports();
        let mut log = RunLog::default();
        let tool = tool("clang-tidy", CheckKind::Lint);
        ports.detector = &empty;
        log.run_tool_direct(&ports, &project(), &tool, &[]);
        ports.detector = &partial;
        log.run_tool_direct(&ports, &project(), &tool, &[]);

        let statuses: Vec<_> = log.checks.iter().map(|check| check.status).collect();

        assert_eq!(
            statuses,
            [
                CheckStatus::Skipped,
                CheckStatus::Fail,
                CheckStatus::Skipped
            ]
        );
        assert_eq!(log.findings, [warning("verified")]);
    }

    #[test]
    fn cross_check_dedup_preserves_same_run_and_other_tool_findings() {
        let mut log = RunLog::default();
        let first = log.push_check(CheckRecord::new(
            ".",
            CheckKind::Lint,
            "clang-tidy",
            CheckStatus::Fail,
        ));
        let second = log.push_check(CheckRecord::new(
            ".",
            CheckKind::Lint,
            "clang-tidy",
            CheckStatus::Fail,
        ));
        let third = log.push_check(CheckRecord::new(
            ".",
            CheckKind::Lint,
            "clang",
            CheckStatus::Fail,
        ));
        let repeated = warning("repeated header warning");
        let distinct = warning("another header warning");
        log.push_findings(vec![repeated.clone(), repeated.clone()], Some(first));
        log.push_findings(vec![repeated.clone(), distinct.clone()], Some(second));
        log.push_findings(vec![repeated.clone()], Some(third));

        log.dedup_cross_check_findings();

        assert_eq!(
            log.findings,
            [repeated.clone(), repeated.clone(), distinct, repeated]
        );
        assert_eq!(
            log.finding_checks,
            [Some(first), Some(first), Some(second), Some(third)]
        );
    }

    #[test]
    fn phase_notes_are_kept_only_for_matching_phase_without_duplicate_checks() {
        use hookah_domain::toolchain::ToolNote;

        let notes = Toolchain::default().with_notes(vec![
            ToolNote::skipped_tool(CheckKind::Lint, "clang-tidy", "selected").always_in_phase(),
            ToolNote::skipped_tool(CheckKind::Format, "clang-format", "always").always_in_phase(),
            ToolNote::skipped_tool(CheckKind::Format, "optional", "optional"),
            ToolNote::skipped_tool(CheckKind::Test, "ctest", "other phase").always_in_phase(),
        ]);
        let mut log = RunLog::default();

        log.report_missing_in_phase(&notes, Phase::Edit, |kind| kind == CheckKind::Lint);

        assert_eq!(
            log.checks
                .iter()
                .map(|check| check.tool.as_str())
                .collect::<Vec<_>>(),
            ["clang-tidy", "clang-format"]
        );
    }

    #[test]
    fn sibling_absorption_deduplicates_only_shared_regressions_and_offsets_owners() {
        let mut log = RunLog::default();
        let mut sibling = RunLog::default();
        let first = log.push_check(CheckRecord::new(
            ".",
            CheckKind::Slop,
            "slop",
            CheckStatus::Fail,
        ));
        let second = sibling.push_check(CheckRecord::new(
            ".",
            CheckKind::Slop,
            "sibling",
            CheckStatus::Fail,
        ));
        let ordinary = warning("same message");
        let shared = warning("shared regression").with_rule("slop/regression");
        let distinct = warning("distinct regression").with_rule("slop/regression");
        log.push_findings(vec![ordinary.clone(), shared.clone()], Some(first));
        sibling.push_findings(
            vec![ordinary.clone(), shared.clone(), distinct.clone()],
            Some(second),
        );

        log.absorb_sibling_root(sibling);

        assert_eq!(log.findings, [ordinary.clone(), shared, ordinary, distinct]);
        assert_eq!(log.finding_checks, [Some(0), Some(0), Some(1), Some(1)]);
    }

    #[test]
    fn run_tool_records_pass_status_when_no_findings_are_reported() {
        let w = World::new("/r/Cargo.toml", vec![tool("lint", CheckKind::Lint)]);
        let mut log = RunLog::for_project(PathBuf::from("."));

        log.run_tool(
            &w.ports(),
            &project(),
            Phase::Edit,
            &tool("lint", CheckKind::Lint),
            &["src/a.rs".into()],
        );

        assert_eq!(log.checks.len(), 1);
        assert_eq!(log.checks[0].status, CheckStatus::Pass);
        assert_eq!(log.checks[0].findings_count, 0);
    }

    #[test]
    fn run_tool_records_fail_status_when_findings_are_reported() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("lint", CheckKind::Lint)]);
        w.findings.insert(
            "lint".into(),
            vec![Finding::new(
                CheckKind::Lint,
                Severity::Error,
                Location::line("src/a.rs", 3),
                "bad",
            )],
        );
        let mut log = RunLog::for_project(PathBuf::from("."));

        log.run_tool(
            &w.ports(),
            &project(),
            Phase::Edit,
            &tool("lint", CheckKind::Lint),
            &["src/a.rs".into()],
        );

        assert_eq!(log.checks.len(), 1);
        assert_eq!(log.checks[0].status, CheckStatus::Fail);
        assert_eq!(log.checks[0].findings_count, 1);
    }

    #[test]
    fn absorb_preserves_finding_check_indices_across_filter() {
        let mut base = RunLog::for_project(PathBuf::from("a"));
        base.push_check(CheckRecord::new(
            "a",
            CheckKind::Lint,
            "a1",
            CheckStatus::Pass,
        ));
        base.push_check(CheckRecord::new(
            "a",
            CheckKind::Lint,
            "a2",
            CheckStatus::Pass,
        ));
        let mut other = RunLog::for_project(PathBuf::from("b"));
        other.push_check(CheckRecord::new(
            "b",
            CheckKind::Lint,
            "b1",
            CheckStatus::Pass,
        ));
        let idx = other.push_check(CheckRecord::new(
            "b",
            CheckKind::Lint,
            "b2",
            CheckStatus::Fail,
        ));
        other.push_findings(
            vec![Finding::new(
                CheckKind::Lint,
                Severity::Error,
                Location::line("src/b.rs", 5),
                "err",
            )],
            Some(idx),
        );

        base.absorb(other);
        base.filter(
            &ReportingFilter::new(),
            &CheckPolicy::assist(),
            Path::new("/r"),
            Path::new("/r"),
        );

        assert_eq!(base.checks[2].status, CheckStatus::Pass);
        assert_eq!(base.checks[2].findings_count, 0);
        assert_eq!(base.checks[3].status, CheckStatus::Fail);
        assert_eq!(base.checks[3].findings_count, 1);
    }

    #[test]
    fn elapsed_ms_reports_elapsed_milliseconds_for_past_instant() {
        let started = Instant::now()
            .checked_sub(Duration::from_millis(25))
            .unwrap();

        let ms = elapsed_ms(started);

        assert!(ms >= 25);
    }

    #[test]
    fn run_tool_preserves_error_already_prefixed_with_tool_name_and_space() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.parse_results.insert(
            "polyscan".into(),
            Err(PortError::new("polyscan analysis failed")),
        );
        let mut log = RunLog::for_project(PathBuf::from("."));

        log.run_tool(
            &w.ports(),
            &project(),
            Phase::Stop,
            &tool("polyscan", CheckKind::Slop),
            &[".".into()],
        );

        assert_eq!(log.failures(), ["polyscan analysis failed"]);
    }

    #[test]
    fn run_tool_preserves_error_already_prefixed_with_tool_name_and_colon() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.parse_results.insert(
            "polyscan".into(),
            Err(PortError::new("polyscan: invalid config")),
        );
        let mut log = RunLog::for_project(PathBuf::from("."));

        log.run_tool(
            &w.ports(),
            &project(),
            Phase::Stop,
            &tool("polyscan", CheckKind::Slop),
            &[".".into()],
        );

        assert_eq!(log.failures(), ["polyscan: invalid config"]);
    }

    #[test]
    fn run_tool_prefixes_unprefixed_error_with_tool_name() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.run_fails.push("polyscan".into());
        let mut log = RunLog::for_project(PathBuf::from("."));

        log.run_tool(
            &w.ports(),
            &project(),
            Phase::Stop,
            &tool("polyscan", CheckKind::Slop),
            &[".".into()],
        );

        assert_eq!(log.failures(), ["polyscan: not found"]);
    }
}
