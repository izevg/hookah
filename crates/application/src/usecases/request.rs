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

mod execution;
mod reporting;
mod slop_error;

use std::path::{Path, PathBuf};
use std::time::Instant;

use hookah_domain::finding::Finding;
use hookah_domain::light::{CheckPolicy, Skip};
use hookah_domain::path::display_path;
use hookah_domain::project::Project;
use hookah_domain::session::Phase;
use hookah_domain::slop::SlopMode;
use hookah_domain::toolchain::CheckKind;
use hookah_domain::verdict::{CheckRecord, CheckStatus, Notice, ReportingFilter, Verdict};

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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use hookah_domain::finding::{Location, Severity};
    use hookah_domain::project::Ecosystem;
    use hookah_domain::toolchain::{Tool, Toolchain};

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
