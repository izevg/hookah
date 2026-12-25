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
    if let Some(prefix) = pat.strip_suffix("/**").or_else(|| pat.strip_suffix('/')) {
        return candidate == prefix || candidate.starts_with(&format!("{prefix}/"));
    }
    glob_match(pat, candidate)
}

fn segment_matches(pattern: &[u8], text: &[u8]) -> bool {
    pattern.len() == text.len() && pattern.iter().zip(text).all(|(&p, &t)| p == b'?' || p == t)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let Some(first_star) = p.iter().position(|&b| b == b'*') else {
        return segment_matches(p, t);
    };
    let (first, after_first) = p.split_at(first_star);
    let Some((head, rest)) = t.split_at_checked(first.len()) else {
        return false;
    };
    if !segment_matches(first, head) {
        return false;
    }
    let mut parts = after_first[1..].split(|&b| b == b'*');
    let last = parts.next_back().unwrap_or_default();
    let Some(tail_start) = rest.len().checked_sub(last.len()) else {
        return false;
    };
    let (mut middle, tail) = rest.split_at(tail_start);
    if !segment_matches(last, tail) {
        return false;
    }
    for part in parts.filter(|part| !part.is_empty()) {
        let Some(pos) = middle
            .windows(part.len())
            .position(|window| segment_matches(part, window))
        else {
            return false;
        };
        middle = &middle[pos + part.len()..];
    }
    true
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
    fn rule_constructor_matches_matching_rule_and_rejects_other_rule() {
        let waiver = FindingWaiver::rule("polyscan/*");
        let matching = slop_finding("src/a.rs", "polyscan/complexity");
        let other = slop_finding("src/a.rs", "pyscn/dead-code");

        let results = (
            waiver.matches(&matching, None),
            waiver.matches(&other, None),
        );

        assert_eq!(results, (true, false));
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

    #[test]
    fn tool_waiver_matches_explicit_tool_without_matching_rule_prefix() {
        let waiver = FindingWaiver {
            tool: Some("eslint".into()),
            ..FindingWaiver::default()
        };
        let finding = slop_finding("src/a.ts", "no-unused-vars");

        let matched = waiver.matches(&finding, Some("eslint"));

        assert!(matched);
    }

    #[test]
    fn tool_waiver_rejects_finding_from_other_tool() {
        let waiver = FindingWaiver {
            tool: Some("pyscn".into()),
            ..FindingWaiver::default()
        };
        let finding = slop_finding("src/a.rs", "polyscan/complexity");

        let matched = waiver.matches(&finding, Some("polyscan"));

        assert!(!matched);
    }

    #[test]
    fn trailing_slash_path_waiver_matches_directory_and_children_only() {
        let waiver = FindingWaiver {
            path: Some("src/legacy/".into()),
            ..FindingWaiver::default()
        };
        let dir = slop_finding("src/legacy", "polyscan/complexity");
        let child = slop_finding("src/legacy/old.rs", "polyscan/complexity");
        let sibling = slop_finding("src/legacy_v2/old.rs", "polyscan/complexity");

        let results = (
            waiver.matches(&dir, None),
            waiver.matches(&child, None),
            waiver.matches(&sibling, None),
        );

        assert_eq!(results, (true, true, false));
    }

    #[test]
    fn leading_wildcard_path_waiver_matches_by_extension() {
        let waiver = FindingWaiver {
            path: Some("*.rs".into()),
            ..FindingWaiver::default()
        };
        let rust_file = slop_finding("src/a.rs", "polyscan/complexity");
        let ts_file = slop_finding("src/a.ts", "polyscan/complexity");

        let results = (
            waiver.matches(&rust_file, None),
            waiver.matches(&ts_file, None),
        );

        assert_eq!(results, (true, false));
    }

    #[test]
    fn question_wildcard_rule_matches_single_char_and_rejects_mismatches() {
        let waiver = FindingWaiver::rule("polyscan/v?-rule");
        let matching = slop_finding("src/a.rs", "polyscan/v1-rule");
        let shorter = slop_finding("src/a.rs", "polyscan/v1-rul");
        let wrong_byte = slop_finding("src/a.rs", "polyscan/v1-xule");
        let wrong_first_byte = slop_finding("src/a.rs", "xolyscan/v1-rule");

        let results = (
            waiver.matches(&matching, None),
            waiver.matches(&shorter, None),
            waiver.matches(&wrong_byte, None),
            waiver.matches(&wrong_first_byte, None),
        );

        assert_eq!(results, (true, false, false, false));
    }

    #[test]
    fn wildcard_rule_enforces_prefix_and_suffix_segments() {
        let waiver = FindingWaiver::rule("polyscan/*-debt");
        let zero_len = slop_finding("src/a.rs", "polyscan/-debt");
        let multi_char = slop_finding("src/a.rs", "polyscan/cc-debt");
        let wrong_suffix = slop_finding("src/a.rs", "polyscan/cc-other");
        let too_short = slop_finding("src/a.rs", "polyscan/");

        let results = (
            waiver.matches(&zero_len, None),
            waiver.matches(&multi_char, None),
            waiver.matches(&wrong_suffix, None),
            waiver.matches(&too_short, None),
        );

        assert_eq!(results, (true, true, false, false));
    }

    #[test]
    fn multi_wildcard_rule_consumes_middle_segments_without_overlap() {
        let waiver = FindingWaiver::rule("a*b*b*c");
        let matching = slop_finding("src/a.rs", "aXbYbZc");
        let single_b = slop_finding("src/a.rs", "aXbc");

        let results = (
            waiver.matches(&matching, None),
            waiver.matches(&single_b, None),
        );

        assert_eq!(results, (true, false));
    }

    #[test]
    fn consecutive_wildcards_ignore_empty_middle_segments() {
        let waiver = FindingWaiver::rule("polyscan/**complexity");
        let matching = slop_finding("src/a.rs", "polyscan/complexity");
        let other = slop_finding("src/a.rs", "polyscan/other");

        let results = (
            waiver.matches(&matching, None),
            waiver.matches(&other, None),
        );

        assert_eq!(results, (true, false));
    }

    #[test]
    fn wildcard_rule_matches_text_containing_literal_asterisk() {
        let waiver = FindingWaiver::rule("a*b");
        let finding = slop_finding("src/a.rs", "a*xb");

        let matched = waiver.matches(&finding, None);

        assert!(matched);
    }
}
