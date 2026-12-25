//! Finding-level waivers suppressing matching diagnostics by rule, tool, and/or path pattern.

use std::path::Path;

use crate::finding::Finding;
use crate::path::slashed;

/// One waiver suppressing matching findings by rule, tool, and/or path pattern.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FindingWaiver {
    /// Optional rule identifier or `*` wildcard pattern (e.g. `"polyscan/complexity"` or `"polyscan/*"`).
    pub rule: Option<String>,
    /// Optional tool or engine name (e.g. `"polyscan"`, `"pyscn"`, `"eslint"`).
    pub tool: Option<String>,
    /// Optional project-relative path or glob pattern (e.g. `"src/legacy.rs"`, `"src/legacy/**"`).
    pub path: Option<String>,
    /// Optional human-readable justification for the waiver.
    pub reason: Option<String>,
}

impl FindingWaiver {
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
    use crate::light::CheckPolicy;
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
    fn empty_waiver_never_matches_any_finding() {
        let waiver = FindingWaiver::default();
        let finding = slop_finding("src/a.rs", "polyscan/complexity");

        let matched = waiver.matches(&finding, Some("polyscan"));

        assert!(!matched);
    }

    #[test]
    fn rule_and_path_waiver_suppresses_matching_finding_only() {
        let mut policy = CheckPolicy::strict();
        policy.finding_waivers.push(FindingWaiver {
            rule: Some("polyscan/*".into()),
            tool: None,
            path: Some("src/legacy/**".into()),
            reason: Some("tracked debt".into()),
        });
        let findings = vec![
            slop_finding("src/legacy/old.rs", "polyscan/complexity"),
            slop_finding("src/core/new.rs", "polyscan/complexity"),
        ];

        let remaining = policy.apply_finding_waivers(Some("polyscan"), findings);

        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].location.path, Path::new("src/core/new.rs"));
    }

    #[test]
    fn tool_waiver_matches_tool_name_or_rule_prefix() {
        let waiver = FindingWaiver {
            tool: Some("pyscn".into()),
            ..FindingWaiver::default()
        };
        let finding = slop_finding("pkg/a.py", "pyscn/dead-code");

        let matched = waiver.matches(&finding, None);

        assert!(matched);
    }
}
