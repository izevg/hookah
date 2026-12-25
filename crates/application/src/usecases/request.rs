//! Use case input and output, and the run log shared by both use cases.
//!
//! `EditRequest` (changed file) and `StopRequest` (repository root) come in, and an `Outcome`
//! (verdict plus notices) goes out. Harness adapters translate to and from these.
//!
//! A `StartRequest` (session start) asks for the session baseline.
//!
//! The edit and stop requests carry the agent session id when the harness provides one; it keys
//! the baseline. Both requests carry a display root, the directory where the agent stands (the harness `cwd`).
//! Finding paths are rendered relative to it, or absolute when they lie outside it. Filtering
//! works on project-relative paths; only the final rendering uses the display root.

use std::path::{Path, PathBuf};

use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::light::Skip;
use hookah_domain::path::display_path;
use hookah_domain::project::Project;
use hookah_domain::session::Phase;
use hookah_domain::slop::{ExternalSlopConfig, SlopMode};
use hookah_domain::toolchain::{CheckKind, Tool, Toolchain};
use hookah_domain::verdict::{
    CheckPolicy, CheckRecord, Notice, PolicyMode, Report, ReportingFilter, Verdict,
};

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

/// Detailed execution result pairing the verdict [`Outcome`] with per-check records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRun {
    /// The verdict and agent notices.
    pub outcome: Outcome,
    /// Per-tool and built-in analyzer execution records.
    pub checks: Vec<CheckRecord>,
}

impl CheckRun {
    /// Clean pass with no checks recorded.
    pub fn pass() -> Self {
        Self {
            outcome: Outcome::pass(),
            checks: vec![],
        }
    }

    /// Degraded run with no checks recorded.
    pub fn degraded(reason: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::degraded(reason),
            checks: vec![],
        }
    }
}

/// Shared inputs for running an external sloppiness tool in a hook phase.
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

/// Collects findings, notices, check records, and failures while tools run.
#[derive(Default, Clone)]
pub(crate) struct RunLog {
    pub findings: Vec<Finding>,
    pub notices: Vec<Notice>,
    pub checks: Vec<CheckRecord>,
    failures: Vec<String>,
    finding_owners: Vec<Option<usize>>,
    pending_checks: Vec<usize>,
}

impl RunLog {
    /// Records a degradation reason once.
    pub fn fail(&mut self, reason: String) {
        if !self.failures.contains(&reason) {
            self.failures.push(reason);
        }
    }

    /// Tells the agent a check was skipped because its input was over budget. Never a failure.
    pub fn skipped(&mut self, skip: &Skip) {
        let notice = Notice::Degraded(skip.to_string());
        if !self.notices.contains(&notice) {
            self.notices.push(notice);
        }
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
    /// tool into several commands, or none. Every error becomes a failure entry.
    pub fn run_tool(
        &mut self,
        ports: &Ports<'_>,
        project: &Project,
        phase: Phase,
        tool: &Tool,
        targets: &[String],
    ) {
        let scoped = tool.for_phase(phase);
        for tool in &ports.detector.specialize(project, &scoped, targets) {
            if let Some(found) = self.execute_tool(ports, project, tool, targets) {
                let check_idx = self.checks.len();
                let record = if found.is_empty() {
                    CheckRecord::pass(&tool.name, tool.kind)
                } else {
                    CheckRecord::fail(&tool.name, tool.kind, found.len())
                };
                self.checks.push(record);
                self.pending_checks.push(check_idx);
                self.finding_owners.resize(self.findings.len(), None);
                self.finding_owners
                    .extend(std::iter::repeat_n(Some(check_idx), found.len()));
                self.findings.extend(found);
            }
        }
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
                    self.checks.push(CheckRecord::skipped(
                        &tool.name,
                        CheckKind::Slop,
                        "configured for stop phase only",
                    ));
                }
            }
            return;
        }
        if ctx.targets.is_empty() {
            return;
        }
        let effective_mode = ctx.policy.effective_slop_mode(ctx.mode);
        for tool in toolchain.of_kind(CheckKind::Slop) {
            let scoped = tool.for_phase(ctx.phase);
            for tool in &ctx
                .ports
                .detector
                .specialize(ctx.project, &scoped, ctx.targets)
            {
                if let Some(found) = self.execute_tool(ctx.ports, ctx.project, tool, ctx.targets) {
                    let filtered = ctx
                        .policy
                        .apply_waivers(Some(&tool.name), ctx.filter.apply(found));
                    let record = if filtered.is_empty() {
                        CheckRecord::pass(&tool.name, CheckKind::Slop)
                    } else {
                        CheckRecord::fail(&tool.name, CheckKind::Slop, filtered.len())
                    };
                    self.checks.push(record);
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
    }

    fn execute_tool(
        &mut self,
        ports: &Ports<'_>,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Option<Vec<Finding>> {
        match ports.runner.run(&tool.command, targets) {
            Err(e) => {
                let detail = prefixed_error(&tool.name, &e.to_string());
                self.checks
                    .push(CheckRecord::error(&tool.name, tool.kind, detail.clone()));
                self.fail(detail);
                None
            }
            Ok(out) if out.timed_out => {
                let detail = format!(
                    "{} timed out after {}s",
                    tool.name,
                    tool.command.timeout.as_secs()
                );
                self.checks
                    .push(CheckRecord::timeout(&tool.name, tool.kind, detail.clone()));
                self.fail(detail);
                None
            }
            Ok(out) => match ports.detector.parse(project, tool, &out) {
                Ok(found) => Some(found),
                Err(e) => {
                    let detail = prefixed_error(&tool.name, &e.to_string());
                    self.checks
                        .push(CheckRecord::error(&tool.name, tool.kind, detail.clone()));
                    self.fail(detail);
                    None
                }
            },
        }
    }

    /// Keeps reportable findings (by project-relative path), drops waived findings, updates
    /// per-tool [`CheckRecord`] counts to match the kept findings, and renders paths relative to
    /// `display_root`.
    pub fn filter(
        &mut self,
        filter: &ReportingFilter,
        policy: &CheckPolicy,
        project_root: &Path,
        display_root: &Path,
    ) {
        let findings = std::mem::take(&mut self.findings);
        let mut owners = std::mem::take(&mut self.finding_owners);
        owners.resize(findings.len(), None);
        let mask = filter.keep_mask(&findings);
        let mut counts = vec![0usize; self.checks.len()];
        let mut kept = Vec::new();
        for ((finding, owner), pass_filter) in findings.into_iter().zip(owners).zip(mask) {
            if !pass_filter {
                continue;
            }
            let tool_name = owner
                .and_then(|idx| self.checks.get(idx))
                .map(|record| record.tool.as_str());
            if policy.is_waived(&finding, tool_name) {
                continue;
            }
            if let Some(idx) = owner {
                counts[idx] += 1;
            }
            kept.push(finding);
        }
        for idx in self.pending_checks.drain(..) {
            if let Some(record) = self.checks.get_mut(idx) {
                let count = counts[idx];
                *record = if count == 0 {
                    CheckRecord::pass(record.tool.clone(), record.kind)
                } else {
                    CheckRecord::fail(record.tool.clone(), record.kind, count)
                };
            }
        }
        display_findings(&mut kept, project_root, display_root);
        self.findings = kept;
    }

    /// Promotes recorded execution/parse errors and timeouts to blocking findings when `mode` is
    /// [`PolicyMode::Strict`]. No-op in [`PolicyMode::Assist`] (fail-open).
    pub fn enforce_policy(&mut self, mode: PolicyMode, project_root: &Path, display_root: &Path) {
        if mode != PolicyMode::Strict || self.failures.is_empty() {
            return;
        }
        let location = Location::file(display_path(project_root, display_root));
        for reason in self.failures.drain(..) {
            self.findings.push(
                Finding::new(CheckKind::Slop, Severity::Error, location.clone(), reason)
                    .with_rule("policy/strict-error"),
            );
        }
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
            SlopMode::Block => self.findings.extend(findings),
        }
    }

    /// Adds a `MissingTool` notice for each missing tool whose kind satisfies `wanted`, and a
    /// notice for each tool note of such a kind.
    pub fn report_missing(&mut self, toolchain: &Toolchain, wanted: impl Fn(CheckKind) -> bool) {
        for note in toolchain.notes().iter().filter(|n| wanted(n.kind)) {
            let notice = Notice::Degraded(note.text.clone());
            if !self.notices.contains(&notice) {
                self.notices.push(notice);
            }
        }
        for tool in toolchain.missing().iter().filter(|t| wanted(t.kind)) {
            let notice = Notice::MissingTool(tool.clone());
            if !self.notices.contains(&notice) {
                self.notices.push(notice);
            }
        }
    }

    /// Moves everything from `other` into `self`.
    pub fn absorb(&mut self, other: RunLog) {
        self.findings.extend(other.findings);
        self.checks.extend(other.checks);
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
        self.finish_detailed(limit).outcome
    }

    /// Decides the verdict and preserves per-check records for structured output.
    pub fn finish_detailed(self, limit: usize) -> CheckRun {
        let mut notices = self.notices;
        let checks = self.checks;
        let verdict = match Report::new(self.findings, limit) {
            Some(report) => {
                notices.extend(self.failures.into_iter().map(Notice::Degraded));
                Verdict::Fail(report)
            }
            None if self.failures.is_empty() => Verdict::Pass,
            None => Verdict::Degraded(self.failures.join("; ")),
        };
        CheckRun {
            outcome: Outcome { verdict, notices },
            checks,
        }
    }
}

fn prefixed_error(tool_name: &str, message: &str) -> String {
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
