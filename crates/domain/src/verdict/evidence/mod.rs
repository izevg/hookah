//! Per-check execution evidence recorded during edit and stop runs.

use std::path::PathBuf;

use crate::toolchain::CheckKind;

/// Execution outcome of a single check record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckStatus {
    /// Check ran and produced no reportable failures.
    Pass,
    /// Check ran and produced reportable findings.
    Fail,
    /// Check did not run (budget limit, missing tool, disabled, or absent required check).
    Skipped,
    /// Check exceeded its configured timeout.
    Timeout,
    /// Check failed to execute or its output could not be parsed.
    Error,
}

impl CheckStatus {
    /// Stable lowercase status name for JSON reports and display.
    pub fn name(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skipped => "skipped",
            Self::Timeout => "timeout",
            Self::Error => "error",
        }
    }

    /// True when the check did not complete cleanly with a pass or real findings.
    pub fn is_incomplete(self) -> bool {
        matches!(self, Self::Skipped | Self::Timeout | Self::Error)
    }
}

/// Machine-readable execution record for one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRecord {
    /// Project root or display path this check ran against.
    pub project: PathBuf,
    /// Check category.
    pub kind: CheckKind,
    /// Tool name, or check kind name when skipped before tool execution.
    pub tool: String,
    /// Execution status.
    pub status: CheckStatus,
    /// Wall-clock duration in milliseconds when a tool executed.
    pub duration_ms: Option<u64>,
    /// Targets checked or skipped.
    pub scope: Vec<String>,
    /// Reportable findings attributed to this check.
    pub findings_count: usize,
    /// Explicit reason for skipped, timeout, error, or waiver context.
    pub reason: Option<String>,
    /// True when a strict policy failure on this record was explicitly waived.
    pub waived: bool,
}

impl CheckRecord {
    /// Creates a record with default optional metadata.
    pub fn new(
        project: impl Into<PathBuf>,
        kind: CheckKind,
        tool: impl Into<String>,
        status: CheckStatus,
    ) -> Self {
        Self {
            project: project.into(),
            kind,
            tool: tool.into(),
            status,
            duration_ms: None,
            scope: Vec::new(),
            findings_count: 0,
            reason: None,
            waived: false,
        }
    }

    /// Attaches execution duration in milliseconds.
    #[must_use]
    pub fn with_duration_ms(mut self, duration_ms: u64) -> Self {
        self.duration_ms = Some(duration_ms);
        self
    }

    /// Attaches target paths or identifiers covered by this check.
    #[must_use]
    pub fn with_scope(mut self, scope: Vec<String>) -> Self {
        self.scope = scope;
        self
    }

    /// Attaches the count of reportable findings produced by this check.
    #[must_use]
    pub fn with_findings_count(mut self, findings_count: usize) -> Self {
        self.findings_count = findings_count;
        self
    }

    /// Attaches a human-readable reason for skip, timeout, error, or waiver.
    #[must_use]
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_names_and_incompleteness_match_contract() {
        let cases = [
            (CheckStatus::Pass, "pass", false),
            (CheckStatus::Fail, "fail", false),
            (CheckStatus::Skipped, "skipped", true),
            (CheckStatus::Timeout, "timeout", true),
            (CheckStatus::Error, "error", true),
        ];
        for (status, name, incomplete) in cases {
            assert_eq!(status.name(), name);
            assert_eq!(status.is_incomplete(), incomplete);
        }
    }

    #[test]
    fn record_builders_populate_metadata() {
        let record = CheckRecord::new(".", CheckKind::Lint, "clippy", CheckStatus::Fail)
            .with_duration_ms(42)
            .with_scope(vec!["src/lib.rs".into()])
            .with_findings_count(3)
            .with_reason("lint failed");

        assert_eq!(record.project, PathBuf::from("."));
        assert_eq!(record.kind, CheckKind::Lint);
        assert_eq!(record.tool, "clippy");
        assert_eq!(record.status, CheckStatus::Fail);
        assert_eq!(record.duration_ms, Some(42));
        assert_eq!(record.scope, vec!["src/lib.rs"]);
        assert_eq!(record.findings_count, 3);
        assert_eq!(record.reason.as_deref(), Some("lint failed"));
        assert!(!record.waived);
    }
}
