//! Check execution policy (`assist` fail-open vs `strict` fail-closed) and rule/path waivers.

use std::path::Path;

use crate::finding::Finding;
use crate::path::slashed;
use crate::slop::SlopMode;

/// Enforcement mode for check errors, timeouts, and sloppiness findings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PolicyMode {
    /// Fail open on tool errors and timeouts; slop findings follow `[slop].mode`.
    #[default]
    Assist,
    /// Fail closed on tool errors, timeouts, and non-waived findings.
    Strict,
}

impl PolicyMode {
    /// Stable lowercase identifier used in configuration.
    pub fn name(self) -> &'static str {
        match self {
            Self::Assist => "assist",
            Self::Strict => "strict",
        }
    }

    /// Parses a policy mode from configuration.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "assist" => Some(Self::Assist),
            "strict" => Some(Self::Strict),
            _ => None,
        }
    }
}

/// One waiver suppressing matching findings by rule, tool, and/or path pattern.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Waiver {
    /// Optional rule identifier or `*` wildcard pattern (e.g. `"polyscan/complexity"` or `"polyscan/*"`).
    pub rule: Option<String>,
    /// Optional tool or engine name (e.g. `"polyscan"`, `"pyscn"`, `"eslint"`).
    pub tool: Option<String>,
    /// Optional project-relative path or glob pattern (e.g. `"src/legacy.rs"`, `"src/legacy/**"`).
    pub path: Option<String>,
    /// Optional human-readable justification for the waiver.
    pub reason: Option<String>,
}

impl Waiver {
    /// Builds a waiver matching a rule pattern.
    pub fn rule(pattern: impl Into<String>) -> Self {
        Self {
            rule: Some(pattern.into()),
            ..Self::default()
        }
    }

    /// True when the waiver specifies no matching criteria at all.
    pub fn is_empty(&self) -> bool {
        let blank = |field: &Option<String>| field.as_deref().is_none_or(|s| s.trim().is_empty());
        blank(&self.rule) && blank(&self.tool) && blank(&self.path)
    }

    /// Returns whether `finding` (optionally produced by `tool`) matches all criteria of this waiver.
    pub fn matches(&self, finding: &Finding, tool: Option<&str>) -> bool {
        if self.is_empty() {
            return false;
        }
        if let Some(rule_pat) = self.rule.as_deref()
            && !finding
                .rule
                .as_deref()
                .is_some_and(|rule| glob_match(rule_pat, rule))
        {
            return false;
        }
        if let Some(expected_tool) = self.tool.as_deref() {
            let matches_tool = tool == Some(expected_tool)
                || finding
                    .rule
                    .as_deref()
                    .and_then(|rule| rule.split('/').next())
                    == Some(expected_tool);
            if !matches_tool {
                return false;
            }
        }
        if let Some(path_pat) = self.path.as_deref()
            && !path_matches(path_pat, &finding.location.path)
        {
            return false;
        }
        true
    }
}

/// Effective `[policy]` configuration for a project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckPolicy {
    pub mode: PolicyMode,
    pub waivers: Vec<Waiver>,
}

impl CheckPolicy {
    /// Returns whether any configured waiver suppresses `finding`.
    pub fn is_waived(&self, finding: &Finding, tool: Option<&str>) -> bool {
        self.waivers
            .iter()
            .any(|waiver| waiver.matches(finding, tool))
    }

    /// Removes waived findings while preserving order.
    pub fn apply_waivers(&self, tool: Option<&str>, findings: Vec<Finding>) -> Vec<Finding> {
        if self.waivers.is_empty() {
            return findings;
        }
        findings
            .into_iter()
            .filter(|finding| !self.is_waived(finding, tool))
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

fn path_matches(pattern: &str, path: &Path) -> bool {
    let normalized = slashed(path);
    let candidate = normalized.strip_prefix("./").unwrap_or(&normalized);
    let pat = pattern.replace('\\', "/");
    let pat = pat.strip_prefix("./").unwrap_or(&pat);
    if let Some(prefix) = pat.strip_suffix("/**") {
        return candidate == prefix || candidate.starts_with(&format!("{prefix}/"));
    }
    if let Some(prefix) = pat.strip_suffix('/') {
        return candidate == prefix || candidate.starts_with(&format!("{prefix}/"));
    }
    glob_match(pat, candidate)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut match_ti) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            match_ti = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::{Location, Severity};
    use crate::toolchain::CheckKind;

    fn slop_finding(path: &str, rule: &str) -> Finding {
        Finding::new(
            CheckKind::Slop,
            Severity::Error,
            Location::line(path, 10),
            "high complexity",
        )
        .with_rule(rule)
    }

    #[test]
    fn policy_mode_names_round_trip() {
        let parsed = (
            PolicyMode::from_name(PolicyMode::Assist.name()),
            PolicyMode::from_name(PolicyMode::Strict.name()),
            PolicyMode::from_name("unknown"),
        );

        assert_eq!(
            parsed,
            (Some(PolicyMode::Assist), Some(PolicyMode::Strict), None)
        );
    }

    #[test]
    fn strict_policy_escalates_warn_slop_mode_to_block() {
        let policy = CheckPolicy {
            mode: PolicyMode::Strict,
            waivers: vec![],
        };

        let resolved = (
            policy.effective_slop_mode(SlopMode::Warn),
            policy.effective_slop_mode(SlopMode::Off),
        );

        assert_eq!(resolved, (SlopMode::Block, SlopMode::Off));
    }

    #[test]
    fn empty_waiver_never_matches_any_finding() {
        let waiver = Waiver::default();
        let finding = slop_finding("src/a.rs", "polyscan/complexity");

        let matched = waiver.matches(&finding, Some("polyscan"));

        assert!(!matched);
    }

    #[test]
    fn rule_and_path_waiver_suppresses_matching_finding_only() {
        let policy = CheckPolicy {
            mode: PolicyMode::Strict,
            waivers: vec![Waiver {
                rule: Some("polyscan/*".into()),
                tool: None,
                path: Some("src/legacy/**".into()),
                reason: Some("tracked debt".into()),
            }],
        };
        let findings = vec![
            slop_finding("src/legacy/old.rs", "polyscan/complexity"),
            slop_finding("src/core/new.rs", "polyscan/complexity"),
        ];

        let remaining = policy.apply_waivers(Some("polyscan"), findings);

        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].location.path, Path::new("src/core/new.rs"));
    }

    #[test]
    fn tool_waiver_matches_tool_name_or_rule_prefix() {
        let waiver = Waiver {
            tool: Some("pyscn".into()),
            ..Waiver::default()
        };
        let finding = slop_finding("pkg/a.py", "pyscn/dead-code");

        let matched = waiver.matches(&finding, None);

        assert!(matched);
    }
}
