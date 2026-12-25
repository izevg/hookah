//! Verification policy: Assist (fail-open default) vs Strict (fail-closed enforcement).

mod waiver;

use std::path::Path;

use crate::finding::{Finding, Location, Severity};
use crate::session::Phase;
use crate::slop::SlopMode;
use crate::toolchain::CheckKind;
use crate::verdict::{CheckRecord, CheckStatus};

pub use waiver::FindingWaiver;

/// Rule identifier attached to policy-enforced findings.
pub const POLICY_RULE_ID: &str = "policy/required-check";

/// Enforcement mode for check execution gaps (skips, timeouts, errors, missing required checks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PolicyMode {
    /// Fail open on tool errors, timeouts, missing tools, and budget skips.
    #[default]
    Assist,
    /// Fail closed on incomplete or absent required checks unless explicitly waived.
    Strict,
}

impl PolicyMode {
    /// Stable lowercase mode name for config, CLI output, and JSON reports.
    pub fn name(self) -> &'static str {
        match self {
            Self::Assist => "assist",
            Self::Strict => "strict",
        }
    }

    /// Parses a policy mode name case-insensitively.
    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "assist" => Some(Self::Assist),
            "strict" => Some(Self::Strict),
            _ => None,
        }
    }
}

/// Explicit waiver exempting one check kind from strict fail-closed enforcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyWaiver {
    /// Check kind covered by this waiver.
    pub check: CheckKind,
    /// Human-readable reason explaining why the waiver applies.
    pub reason: String,
}

/// Policy configuration governing check enforcement and finding waivers for a project.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CheckPolicy {
    /// Active enforcement mode.
    pub mode: PolicyMode,
    /// Checks explicitly required to pass in their active phase.
    pub required_checks: Vec<CheckKind>,
    /// Explicit waivers that exempt incomplete or missing required checks.
    pub waivers: Vec<PolicyWaiver>,
    /// Explicit waivers suppressing matching findings by rule, tool, and/or path.
    pub finding_waivers: Vec<FindingWaiver>,
}

impl CheckPolicy {
    /// Default fail-open assist policy.
    pub fn assist() -> Self {
        Self::default()
    }

    /// Fail-closed strict policy with no explicit required-check subset or waivers.
    pub fn strict() -> Self {
        Self {
            mode: PolicyMode::Strict,
            required_checks: Vec::new(),
            waivers: Vec::new(),
            finding_waivers: Vec::new(),
        }
    }

    /// True when strict fail-closed enforcement is active.
    pub fn is_strict(&self) -> bool {
        self.mode == PolicyMode::Strict
    }

    /// Returns the check-kind waiver matching `kind`, if configured.
    pub fn waiver_for(&self, kind: CheckKind) -> Option<&PolicyWaiver> {
        self.waivers.iter().find(|w| w.check == kind)
    }

    /// True when `kind` is explicitly listed in `required_checks`.
    pub fn requires(&self, kind: CheckKind) -> bool {
        self.required_checks.contains(&kind)
    }

    /// Returns whether any configured finding waiver suppresses `finding`.
    pub fn is_finding_waived(&self, finding: &Finding, tool: Option<&str>) -> bool {
        self.finding_waivers
            .iter()
            .any(|waiver| waiver.matches(finding, tool))
    }

    /// Removes findings matched by a configured finding waiver while preserving order.
    pub fn apply_finding_waivers(
        &self,
        tool: Option<&str>,
        findings: Vec<Finding>,
    ) -> Vec<Finding> {
        if self.finding_waivers.is_empty() {
            return findings;
        }
        findings
            .into_iter()
            .filter(|finding| !self.is_finding_waived(finding, tool))
            .collect()
    }

    /// Resolves the effective slop reporting mode under this policy.
    ///
    /// `Off` stays disabled; in `Strict` mode, `Warn` escalates to `Block` so non-waived
    /// findings fail closed.
    pub fn effective_slop_mode(&self, configured: SlopMode) -> SlopMode {
        match (self.mode, configured) {
            (_, SlopMode::Off) => SlopMode::Off,
            (PolicyMode::Strict, SlopMode::Warn) => SlopMode::Block,
            (_, mode) => mode,
        }
    }
}

/// Parses a check kind name case-insensitively.
pub fn parse_check_kind(raw: &str) -> Option<CheckKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "format" => Some(CheckKind::Format),
        "lint" => Some(CheckKind::Lint),
        "typecheck" => Some(CheckKind::Typecheck),
        "architecture" => Some(CheckKind::Architecture),
        "unused" => Some(CheckKind::Unused),
        "test" => Some(CheckKind::Test),
        "mutation" => Some(CheckKind::Mutation),
        "slop" => Some(CheckKind::Slop),
        _ => None,
    }
}

/// Evaluates `policy` against recorded checks for `phase` and returns strict failure findings.
///
/// In `Assist` mode, returns no findings and leaves `checks` untouched.
/// In `Strict` mode, marks waived incomplete records, fails closed on unwaived skips, timeouts,
/// and errors, and enforces every phase-applicable entry in `policy.required_checks`.
pub fn evaluate_policy(
    policy: &CheckPolicy,
    phase: Phase,
    checks: &mut Vec<CheckRecord>,
    project_display: &Path,
) -> Vec<Finding> {
    if !policy.is_strict() {
        return Vec::new();
    }
    let mut findings = evaluate_recorded_checks(policy, checks, project_display);
    findings.extend(evaluate_required_checks(
        policy,
        phase,
        checks,
        project_display,
    ));
    findings
}

fn evaluate_recorded_checks(
    policy: &CheckPolicy,
    checks: &mut [CheckRecord],
    project_display: &Path,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    for record in checks.iter_mut() {
        if !record.status.is_incomplete() {
            continue;
        }
        let enforced = policy.required_checks.is_empty() || policy.requires(record.kind);
        if !enforced {
            continue;
        }
        if let Some(waiver) = policy.waiver_for(record.kind) {
            record.waived = true;
            if record.reason.is_none() {
                record.reason = Some(format!("waived: {}", waiver.reason));
            }
            continue;
        }
        findings.push(
            Finding::new(
                record.kind,
                Severity::Error,
                Location::file(project_display),
                incomplete_message(record),
            )
            .with_rule(POLICY_RULE_ID),
        );
    }
    findings
}

fn evaluate_required_checks(
    policy: &CheckPolicy,
    phase: Phase,
    checks: &mut Vec<CheckRecord>,
    project_display: &Path,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut seen = Vec::new();
    for &kind in &policy.required_checks {
        if !applies_to_phase(kind, phase) || seen.contains(&kind) {
            continue;
        }
        seen.push(kind);
        if checks.iter().any(|record| record.kind == kind) {
            continue;
        }
        if let Some(waiver) = policy.waiver_for(kind) {
            let mut record =
                CheckRecord::new(project_display, kind, kind.name(), CheckStatus::Skipped)
                    .with_reason(format!("waived: {}", waiver.reason));
            record.waived = true;
            checks.push(record);
            continue;
        }
        checks.push(
            CheckRecord::new(project_display, kind, kind.name(), CheckStatus::Skipped)
                .with_reason(format!("required {} check did not run", kind.name())),
        );
        findings.push(
            Finding::new(
                kind,
                Severity::Error,
                Location::file(project_display),
                format!(
                    "strict policy requires {} check, but it did not pass",
                    kind.name()
                ),
            )
            .with_rule(POLICY_RULE_ID),
        );
    }
    findings
}

fn applies_to_phase(kind: CheckKind, phase: Phase) -> bool {
    phase.check_kinds().contains(&kind) || kind == CheckKind::Slop
}

fn incomplete_message(record: &CheckRecord) -> String {
    let verb = match record.status {
        CheckStatus::Skipped => "was skipped",
        CheckStatus::Timeout => "timed out",
        CheckStatus::Error => "failed to run",
        CheckStatus::Pass | CheckStatus::Fail => "did not pass",
    };
    match &record.reason {
        Some(reason) => format!(
            "strict policy: {} ({}) {verb}: {reason}",
            record.kind.name(),
            record.tool
        ),
        None => format!(
            "strict policy: {} ({}) {verb}",
            record.kind.name(),
            record.tool
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(
        kind: CheckKind,
        tool: &str,
        status: CheckStatus,
        reason: Option<&str>,
    ) -> CheckRecord {
        let mut rec = CheckRecord::new(".", kind, tool, status);
        if let Some(text) = reason {
            rec = rec.with_reason(text);
        }
        rec
    }

    fn waiver_policy(check: CheckKind, reason: &str) -> CheckPolicy {
        let mut policy = CheckPolicy::strict();
        policy.waivers.push(PolicyWaiver {
            check,
            reason: reason.into(),
        });
        policy
    }

    macro_rules! parse_tests {
        ($mod_name:ident, $fn_path:expr, [$(($name:ident, $raw:expr, $expected:expr)),* $(,)?]) => {
            mod $mod_name {
                use super::*;
                $(#[test] fn $name() { let actual = $fn_path($raw); assert_eq!(actual, $expected); })*
            }
        };
    }

    parse_tests!(
        mode_parse,
        PolicyMode::from_name,
        [
            (assist_trimmed, " assist ", Some(PolicyMode::Assist)),
            (strict_upper, "STRICT", Some(PolicyMode::Strict)),
            (rejects_unknown, "unknown", None),
        ]
    );
    parse_tests!(
        mode_name,
        PolicyMode::name,
        [
            (assist_is_lowercase, PolicyMode::Assist, "assist"),
            (strict_is_lowercase, PolicyMode::Strict, "strict"),
        ]
    );
    parse_tests!(
        check_kind_parse,
        parse_check_kind,
        [
            (format, "format", Some(CheckKind::Format)),
            (lint_upper, "LINT", Some(CheckKind::Lint)),
            (typecheck_trimmed, " typecheck ", Some(CheckKind::Typecheck)),
            (architecture, "architecture", Some(CheckKind::Architecture)),
            (unused, "unused", Some(CheckKind::Unused)),
            (test, "test", Some(CheckKind::Test)),
            (mutation, "mutation", Some(CheckKind::Mutation)),
            (slop, "slop", Some(CheckKind::Slop)),
            (rejects_bogus, "bogus", None),
        ]
    );

    #[test]
    fn strict_policy_escalates_warn_slop_mode_to_block() {
        let policy = CheckPolicy::strict();

        let resolved = (
            policy.effective_slop_mode(SlopMode::Warn),
            policy.effective_slop_mode(SlopMode::Off),
        );

        assert_eq!(resolved, (SlopMode::Block, SlopMode::Off));
    }

    #[test]
    fn assist_mode_returns_no_findings_and_does_not_mutate_checks() {
        let policy = CheckPolicy::assist();
        let mut checks = vec![
            record(
                CheckKind::Lint,
                "clippy",
                CheckStatus::Timeout,
                Some("timed out"),
            ),
            record(
                CheckKind::Test,
                "cargo-test",
                CheckStatus::Error,
                Some("spawn failed"),
            ),
            record(
                CheckKind::Mutation,
                "cargo-mutants",
                CheckStatus::Skipped,
                Some("over budget"),
            ),
        ];
        let before = checks.clone();

        let findings = evaluate_policy(&policy, Phase::Stop, &mut checks, Path::new("."));

        assert!(findings.is_empty());
        assert_eq!(checks, before);
    }

    #[test]
    fn strict_mode_fails_closed_on_timeout_error_and_skip() {
        let policy = CheckPolicy::strict();
        let mut checks = vec![
            record(CheckKind::Lint, "clippy", CheckStatus::Pass, None),
            record(
                CheckKind::Typecheck,
                "tsc",
                CheckStatus::Timeout,
                Some("after 30s"),
            ),
            record(
                CheckKind::Test,
                "cargo-test",
                CheckStatus::Error,
                Some("not found"),
            ),
            record(
                CheckKind::Mutation,
                "mutation",
                CheckStatus::Skipped,
                Some("over budget"),
            ),
        ];

        let findings = evaluate_policy(&policy, Phase::Stop, &mut checks, Path::new("."));

        let found: Vec<(CheckKind, Option<&str>, &str)> = findings
            .iter()
            .map(|f| (f.kind, f.rule.as_deref(), f.message.as_str()))
            .collect();
        let waived: Vec<bool> = checks.iter().map(|c| c.waived).collect();
        assert_eq!(
            found,
            vec![
                (
                    CheckKind::Typecheck,
                    Some(POLICY_RULE_ID),
                    "strict policy: typecheck (tsc) timed out: after 30s",
                ),
                (
                    CheckKind::Test,
                    Some(POLICY_RULE_ID),
                    "strict policy: test (cargo-test) failed to run: not found",
                ),
                (
                    CheckKind::Mutation,
                    Some(POLICY_RULE_ID),
                    "strict policy: mutation (mutation) was skipped: over budget",
                ),
            ]
        );
        assert_eq!(waived, vec![false, false, false, false]);
    }

    #[test]
    fn strict_mode_populates_waiver_reason_when_incomplete_check_has_no_reason() {
        let policy = waiver_policy(CheckKind::Test, "flaky in sandbox");
        let mut checks = vec![record(
            CheckKind::Test,
            "cargo-test",
            CheckStatus::Timeout,
            None,
        )];

        let findings = evaluate_policy(&policy, Phase::Stop, &mut checks, Path::new("."));

        assert!(findings.is_empty());
        assert!(checks[0].waived);
        assert_eq!(
            checks[0].reason.as_deref(),
            Some("waived: flaky in sandbox")
        );
    }

    #[test]
    fn strict_mode_deduplicates_repeated_required_checks() {
        let mut policy = CheckPolicy::strict();
        policy.required_checks = vec![CheckKind::Test, CheckKind::Test];
        let mut checks = Vec::new();

        let findings = evaluate_policy(&policy, Phase::Stop, &mut checks, Path::new("."));

        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].kind, CheckKind::Test);
        assert_eq!(checks.len(), 1);
    }

    #[test]
    fn strict_mode_waives_incomplete_check_without_emitting_finding() {
        let policy = waiver_policy(CheckKind::Mutation, "covered in nightly CI");
        let mut checks = vec![record(
            CheckKind::Mutation,
            "mutation",
            CheckStatus::Skipped,
            Some("over budget"),
        )];

        let findings = evaluate_policy(&policy, Phase::Stop, &mut checks, Path::new("."));

        assert!(findings.is_empty());
        assert!(checks[0].waived);
        assert_eq!(checks[0].reason.as_deref(), Some("over budget"));
    }

    #[test]
    fn strict_mode_enforces_required_checks_only_for_active_phase() {
        let mut policy = CheckPolicy::strict();
        policy.required_checks = vec![CheckKind::Format, CheckKind::Lint, CheckKind::Test];
        let mut edit_checks = vec![record(CheckKind::Lint, "clippy", CheckStatus::Pass, None)];

        let edit_findings = evaluate_policy(&policy, Phase::Edit, &mut edit_checks, Path::new("."));

        assert_eq!(edit_findings.len(), 1);
        assert_eq!(edit_findings[0].kind, CheckKind::Format);
        assert_eq!(edit_checks.len(), 2);
        assert_eq!(edit_checks[1].kind, CheckKind::Format);
        assert_eq!(edit_checks[1].status, CheckStatus::Skipped);
        assert!(!edit_checks[1].waived);
    }

    #[test]
    fn strict_mode_waives_absent_required_check_and_records_it_as_waived() {
        let mut policy = CheckPolicy::strict();
        policy.required_checks = vec![CheckKind::Test];
        policy.waivers.push(PolicyWaiver {
            check: CheckKind::Test,
            reason: "docs-only change".into(),
        });
        let mut checks = Vec::new();

        let findings = evaluate_policy(&policy, Phase::Stop, &mut checks, Path::new("."));

        assert!(findings.is_empty());
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].kind, CheckKind::Test);
        assert_eq!(checks[0].status, CheckStatus::Skipped);
        assert!(checks[0].waived);
        assert_eq!(
            checks[0].reason.as_deref(),
            Some("waived: docs-only change")
        );
    }

    #[test]
    fn strict_mode_does_not_duplicate_finding_when_required_check_already_failed() {
        let mut policy = CheckPolicy::strict();
        policy.required_checks = vec![CheckKind::Lint];
        let mut checks = vec![record(CheckKind::Lint, "clippy", CheckStatus::Fail, None)];

        let findings = evaluate_policy(&policy, Phase::Edit, &mut checks, Path::new("."));

        assert!(findings.is_empty());
        assert_eq!(checks.len(), 1);
    }

    #[test]
    fn strict_mode_with_explicit_required_checks_ignores_unrequired_skips() {
        let mut policy = CheckPolicy::strict();
        policy.required_checks = vec![CheckKind::Lint];
        let mut checks = vec![
            record(CheckKind::Lint, "clippy", CheckStatus::Pass, None),
            record(
                CheckKind::Mutation,
                "mutation",
                CheckStatus::Skipped,
                Some("over budget"),
            ),
        ];

        let findings = evaluate_policy(&policy, Phase::Stop, &mut checks, Path::new("."));

        assert!(findings.is_empty());
    }

    #[test]
    fn strict_mode_enforces_incomplete_check_when_listed_in_required_checks() {
        let mut policy = CheckPolicy::strict();
        policy.required_checks = vec![CheckKind::Lint];
        let mut checks = vec![record(
            CheckKind::Lint,
            "clippy",
            CheckStatus::Timeout,
            None,
        )];

        let findings = evaluate_policy(&policy, Phase::Stop, &mut checks, Path::new("."));

        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].kind, CheckKind::Lint);
        assert_eq!(findings[0].rule.as_deref(), Some(POLICY_RULE_ID));
        assert_eq!(
            findings[0].message,
            "strict policy: lint (clippy) timed out"
        );
    }
}
