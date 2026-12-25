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

    macro_rules! status_contract_tests {
        ($name_test:ident, $incomplete_test:ident, $status:expr, $expected_name:expr, $expected_incomplete:expr) => {
            #[test]
            fn $name_test() {
                let actual = $status.name();

                assert_eq!(actual, $expected_name);
            }

            #[test]
            fn $incomplete_test() {
                let actual = $status.is_incomplete();

                assert_eq!(actual, $expected_incomplete);
            }
        };
    }

    status_contract_tests!(
        status_pass_name_is_pass,
        status_pass_is_complete,
        CheckStatus::Pass,
        "pass",
        false
    );
    status_contract_tests!(
        status_fail_name_is_fail,
        status_fail_is_complete,
        CheckStatus::Fail,
        "fail",
        false
    );
    status_contract_tests!(
        status_skipped_name_is_skipped,
        status_skipped_is_incomplete,
        CheckStatus::Skipped,
        "skipped",
        true
    );
    status_contract_tests!(
        status_timeout_name_is_timeout,
        status_timeout_is_incomplete,
        CheckStatus::Timeout,
        "timeout",
        true
    );
    status_contract_tests!(
        status_error_name_is_error,
        status_error_is_incomplete,
        CheckStatus::Error,
        "error",
        true
    );
}
