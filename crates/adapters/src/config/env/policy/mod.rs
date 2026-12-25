//! Verification policy resolution from config layers and `HOOKAH_POLICY_MODE`.

use hookah_domain::light::{
    CheckPolicy, FindingWaiver, PolicyMode, PolicyWaiver, parse_check_kind,
};
use hookah_domain::toolchain::CheckKind;

use super::file::{PolicySection, PolicyWaiverEntry, PolicyWaiverSection};

/// Environment variable that overrides the configured verification policy mode.
pub const POLICY_MODE_VAR: &str = "HOOKAH_POLICY_MODE";

/// Effective verification policy and the highest-precedence source that configured it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PolicySetting {
    pub policy: CheckPolicy,
    pub source: Option<String>,
}

impl PolicySetting {
    /// Applies one config layer's `[policy]` section onto `self`, recording warnings for invalid
    /// entries without failing config resolution.
    pub(super) fn apply(
        &mut self,
        section: PolicySection,
        source: &str,
        warnings: &mut Vec<String>,
    ) {
        let mut applied = false;
        if let Some(raw_mode) = section.mode {
            applied |= self.apply_mode(&raw_mode, source, warnings);
        }
        if let Some(raw_checks) = section.required_checks {
            applied |= self.apply_required_checks(raw_checks, source, warnings);
        }
        if let Some(raw_waivers) = section.waivers {
            applied |= self.apply_waivers(raw_waivers, source, warnings);
        }
        if applied {
            self.source = Some(source.to_owned());
        }
    }

    fn apply_mode(&mut self, raw: &str, source: &str, warnings: &mut Vec<String>) -> bool {
        match PolicyMode::from_name(raw) {
            Some(mode) => {
                self.policy.mode = mode;
                true
            }
            None => {
                warnings.push(format!(
                    "{source}: invalid policy.mode {raw:?}; ignoring it"
                ));
                false
            }
        }
    }

    fn apply_required_checks(
        &mut self,
        raw_checks: Vec<String>,
        source: &str,
        warnings: &mut Vec<String>,
    ) -> bool {
        let explicit_empty = raw_checks.is_empty();
        let mut parsed: Vec<CheckKind> = Vec::new();
        for name in raw_checks {
            match parse_check_kind(&name) {
                Some(kind) if !parsed.contains(&kind) => parsed.push(kind),
                Some(_) => {}
                None => warnings.push(format!(
                    "{source}: invalid policy.required_checks entry {name:?}; ignoring it"
                )),
            }
        }
        if explicit_empty || !parsed.is_empty() {
            self.policy.required_checks = parsed;
            true
        } else {
            false
        }
    }

    fn apply_waivers(
        &mut self,
        raw_waivers: Vec<PolicyWaiverEntry>,
        source: &str,
        warnings: &mut Vec<String>,
    ) -> bool {
        let explicit_empty = raw_waivers.is_empty();
        let mut check_waivers = Vec::new();
        let mut finding_waivers = Vec::new();
        for entry in raw_waivers {
            match parse_waiver_entry(entry, source, warnings) {
                Some(ParsedWaiver::Check(waiver)) => check_waivers.push(waiver),
                Some(ParsedWaiver::Finding(waiver)) => finding_waivers.push(waiver),
                None => {}
            }
        }
        if explicit_empty || !check_waivers.is_empty() || !finding_waivers.is_empty() {
            self.policy.waivers = check_waivers;
            self.policy.finding_waivers = finding_waivers;
            true
        } else {
            false
        }
    }
}

enum ParsedWaiver {
    Check(PolicyWaiver),
    Finding(FindingWaiver),
}

fn parse_waiver_entry(
    entry: PolicyWaiverEntry,
    source: &str,
    warnings: &mut Vec<String>,
) -> Option<ParsedWaiver> {
    match entry {
        PolicyWaiverEntry::Rule(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                warnings.push(format!("{source}: empty policy.waivers entry; ignoring it"));
                None
            } else {
                Some(ParsedWaiver::Finding(FindingWaiver::rule(trimmed)))
            }
        }
        PolicyWaiverEntry::Detailed(section) => parse_detailed_waiver(section, source, warnings),
    }
}

fn parse_detailed_waiver(
    waiver: PolicyWaiverSection,
    source: &str,
    warnings: &mut Vec<String>,
) -> Option<ParsedWaiver> {
    if let Some(raw_check) = waiver.check {
        return parse_check_waiver(&raw_check, waiver.reason.as_deref(), source, warnings)
            .map(ParsedWaiver::Check);
    }
    if waiver.rule.is_some() || waiver.tool.is_some() || waiver.path.is_some() {
        let clean = |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let finding = FindingWaiver {
            rule: clean(waiver.rule),
            tool: clean(waiver.tool),
            path: clean(waiver.path),
            reason: clean(waiver.reason),
        };
        if finding.is_empty() {
            warnings.push(format!("{source}: empty policy.waivers entry; ignoring it"));
            return None;
        }
        return Some(ParsedWaiver::Finding(finding));
    }
    warnings.push(format!(
        "{source}: policy waiver missing check; ignoring it"
    ));
    None
}

fn parse_check_waiver(
    raw_check: &str,
    reason: Option<&str>,
    source: &str,
    warnings: &mut Vec<String>,
) -> Option<PolicyWaiver> {
    let Some(check) = parse_check_kind(raw_check) else {
        warnings.push(format!(
            "{source}: invalid policy waiver check {raw_check:?}; ignoring it"
        ));
        return None;
    };
    let reason = reason.map(str::trim).unwrap_or("");
    if reason.is_empty() {
        let name = check.name();
        warnings.push(format!(
            "{source}: policy waiver for {name:?} needs a non-empty reason; ignoring it"
        ));
        return None;
    }
    Some(PolicyWaiver {
        check,
        reason: reason.to_owned(),
    })
}

/// Applies ordered config layers and finally the `HOOKAH_POLICY_MODE` environment override.
pub(super) fn finalize(
    setting: &mut PolicySetting,
    layers: Vec<(String, PolicySection)>,
    var: &dyn Fn(&str) -> Option<String>,
    warnings: &mut Vec<String>,
) {
    for (source, section) in layers {
        setting.apply(section, &source, warnings);
    }
    if let Some(raw) = var(POLICY_MODE_VAR) {
        if let Some(mode) = PolicyMode::from_name(&raw) {
            setting.policy.mode = mode;
            setting.source = Some(POLICY_MODE_VAR.to_owned());
        } else {
            warnings.push(format!(
                "{POLICY_MODE_VAR}: invalid policy mode {raw:?}; ignoring it"
            ));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
