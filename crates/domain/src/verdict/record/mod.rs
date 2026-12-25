//! Structured per-check execution records for machine-readable check reports.

use crate::toolchain::CheckKind;

/// Outcome of a single check tool or built-in analyzer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckStatus {
    /// The check completed with zero new reportable findings.
    Pass,
    /// The check completed and reported one or more findings.
    Fail,
    /// The check did not run (for example, stop-only engine during edit or over budget).
    Skipped,
    /// The check exceeded its time limit.
    Timeout,
    /// The check failed to start, exited with an analysis error, or returned unreadable output.
    Error,
}

impl CheckStatus {
    /// Lowercase wire name for JSON output.
    pub fn name(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skipped => "skipped",
            Self::Timeout => "timeout",
            Self::Error => "error",
        }
    }
}

/// Execution summary of one check tool or built-in analyzer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRecord {
    /// Tool or analyzer identifier (for example `hookah-slop`, `pyscn`, `polyscan`, `ruff`).
    pub tool: String,
    /// Kind of check performed.
    pub kind: CheckKind,
    /// Final execution status.
    pub status: CheckStatus,
    /// Number of reportable findings produced by this check.
    pub findings_count: usize,
    /// Optional diagnostic detail for skipped, timed-out, or errored checks.
    pub detail: Option<String>,
}

impl CheckRecord {
    /// Builds a passing check record with zero findings.
    pub fn pass(tool: impl Into<String>, kind: CheckKind) -> Self {
        Self {
            tool: tool.into(),
            kind,
            status: CheckStatus::Pass,
            findings_count: 0,
            detail: None,
        }
    }

    /// Builds a failing check record carrying `findings_count`.
    pub fn fail(tool: impl Into<String>, kind: CheckKind, findings_count: usize) -> Self {
        Self {
            tool: tool.into(),
            kind,
            status: CheckStatus::Fail,
            findings_count,
            detail: None,
        }
    }

    /// Builds a skipped check record with an explanation.
    pub fn skipped(tool: impl Into<String>, kind: CheckKind, detail: impl Into<String>) -> Self {
        Self {
            tool: tool.into(),
            kind,
            status: CheckStatus::Skipped,
            findings_count: 0,
            detail: Some(detail.into()),
        }
    }

    /// Builds a timed-out check record with an explanation.
    pub fn timeout(tool: impl Into<String>, kind: CheckKind, detail: impl Into<String>) -> Self {
        Self {
            tool: tool.into(),
            kind,
            status: CheckStatus::Timeout,
            findings_count: 0,
            detail: Some(detail.into()),
        }
    }

    /// Builds an errored check record with an explanation.
    pub fn error(tool: impl Into<String>, kind: CheckKind, detail: impl Into<String>) -> Self {
        Self {
            tool: tool.into(),
            kind,
            status: CheckStatus::Error,
            findings_count: 0,
            detail: Some(detail.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_status_names_are_stable() {
        let names = (
            CheckStatus::Pass.name(),
            CheckStatus::Fail.name(),
            CheckStatus::Skipped.name(),
            CheckStatus::Timeout.name(),
            CheckStatus::Error.name(),
        );

        assert_eq!(names, ("pass", "fail", "skipped", "timeout", "error"));
    }

    #[test]
    fn check_record_pass_sets_pass_status_and_zero_findings() {
        let record = CheckRecord::pass("hookah-slop", CheckKind::Slop);

        assert_eq!(record.tool, "hookah-slop");
        assert_eq!(record.kind, CheckKind::Slop);
        assert_eq!(record.status, CheckStatus::Pass);
        assert_eq!(record.findings_count, 0);
        assert_eq!(record.detail, None);
    }

    #[test]
    fn check_record_fail_sets_fail_status_and_findings_count() {
        let record = CheckRecord::fail("pyscn", CheckKind::Slop, 3);

        assert_eq!(record.tool, "pyscn");
        assert_eq!(record.status, CheckStatus::Fail);
        assert_eq!(record.findings_count, 3);
        assert_eq!(record.detail, None);
    }

    #[test]
    fn check_record_error_sets_error_status_and_detail() {
        let record = CheckRecord::error("polyscan", CheckKind::Slop, "exit 2");

        assert_eq!(record.tool, "polyscan");
        assert_eq!(record.status, CheckStatus::Error);
        assert_eq!(record.findings_count, 0);
        assert_eq!(record.detail.as_deref(), Some("exit 2"));
    }

    #[test]
    fn check_record_timeout_sets_timeout_status_and_detail() {
        let record = CheckRecord::timeout("polyscan", CheckKind::Slop, "timed out after 60s");

        assert_eq!(record.status, CheckStatus::Timeout);
        assert_eq!(record.findings_count, 0);
        assert_eq!(record.detail.as_deref(), Some("timed out after 60s"));
    }
}
