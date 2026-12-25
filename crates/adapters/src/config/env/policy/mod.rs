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
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;

    use hookah_domain::light::{PolicyMode, PolicyWaiver};
    use hookah_domain::toolchain::CheckKind;

    use super::*;
    use crate::config::env::{Host, LOCAL_FILE, PROJECT_FILE, file, resolve};

    fn host_with(vars: &[(&str, &str)]) -> Host {
        let map: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Host {
            var: Box::new(move |key| map.get(key).cloned()),
            windows: false,
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hookah-policy-cfg-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn precedence_fixture(name: &str) -> (PathBuf, PathBuf, String) {
        let root = temp_dir(name);
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let canonical_repo = dunce::canonicalize(&repo).unwrap();
        let user_cfg = root.join("user.toml");
        fs::write(
            &user_cfg,
            format!(
                "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\"]\n\n[[project]]\npath = {:?}\n[project.policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"typecheck\", \"test\"]\n",
                canonical_repo.display()
            ),
        )
        .unwrap();
        fs::write(
            repo.join(PROJECT_FILE),
            "[policy]\nmode = \"assist\"\nrequired_checks = [\"lint\", \"test\"]\n[[policy.waivers]]\ncheck = \"mutation\"\nreason = \"nightly\"\n",
        )
        .unwrap();
        fs::write(repo.join(LOCAL_FILE), "[policy]\nmode = \"assist\"\n").unwrap();
        let cfg_str = user_cfg.display().to_string();
        (root, repo, cfg_str)
    }

    #[test]
    fn parses_policy_table_and_waivers_from_toml() {
        let parsed = file::parse(
            r#"
[policy]
mode = "strict"
required_checks = ["lint", "typecheck", "test"]

[[policy.waivers]]
check = "mutation"
reason = "Large refactor covered in nightly CI"
"#,
        )
        .unwrap();

        let mut setting = PolicySetting::default();
        let mut warnings = Vec::new();
        setting.apply(parsed.policy, ".hookah.toml", &mut warnings);

        assert!(warnings.is_empty());
        assert_eq!(setting.policy.mode, PolicyMode::Strict);
        assert_eq!(
            setting.policy.required_checks,
            vec![CheckKind::Lint, CheckKind::Typecheck, CheckKind::Test]
        );
        assert_eq!(
            setting.policy.waivers,
            vec![PolicyWaiver {
                check: CheckKind::Mutation,
                reason: "Large refactor covered in nightly CI".into(),
            }]
        );
        assert_eq!(setting.source.as_deref(), Some(".hookah.toml"));
    }

    #[test]
    fn user_project_section_overrides_repo_files_and_keeps_waivers() {
        let (root, repo, cfg_str) = precedence_fixture("precedence-files");
        let host = host_with(&[("HOOKAH_CONFIG", &cfg_str)]);

        let from_files = resolve(&repo, &host);

        assert_eq!(from_files.policy.policy.mode, PolicyMode::Strict);
        assert_eq!(
            from_files.policy.policy.required_checks,
            vec![CheckKind::Lint, CheckKind::Typecheck, CheckKind::Test]
        );
        assert_eq!(from_files.policy.policy.waivers.len(), 1);
        assert!(
            from_files
                .policy
                .source
                .as_deref()
                .is_some_and(|s| s.contains("[[project]]"))
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn env_var_overrides_mode_from_user_project_section() {
        let (root, repo, cfg_str) = precedence_fixture("precedence-env");
        let host = host_with(&[("HOOKAH_CONFIG", &cfg_str), (POLICY_MODE_VAR, "assist")]);

        let from_env = resolve(&repo, &host);

        assert_eq!(from_env.policy.policy.mode, PolicyMode::Assist);
        assert_eq!(from_env.policy.source.as_deref(), Some(POLICY_MODE_VAR));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn project_and_local_files_override_user_global_defaults() {
        let root = temp_dir("local-override");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let user_cfg = root.join("user.toml");
        fs::write(&user_cfg, "[policy]\nmode = \"strict\"\n").unwrap();
        fs::write(repo.join(PROJECT_FILE), "[policy]\nmode = \"assist\"\n").unwrap();
        fs::write(repo.join(LOCAL_FILE), "[policy]\nmode = \"strict\"\n").unwrap();

        let cfg_str = user_cfg.display().to_string();
        let env = resolve(&repo, &host_with(&[("HOOKAH_CONFIG", &cfg_str)]));

        assert_eq!(env.policy.policy.mode, PolicyMode::Strict);
        assert!(
            env.policy
                .source
                .as_deref()
                .is_some_and(|s| s.ends_with(LOCAL_FILE))
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_toml_policy_entries_warn_and_fall_back_to_assist() {
        let mut setting = PolicySetting::default();
        let mut warnings = Vec::new();
        let parsed = file::parse(
            r#"
[policy]
mode = "paranoid"
required_checks = ["lint", "nonexistent"]

[[policy.waivers]]
check = "nope"
reason = "bad check"

[[policy.waivers]]
check = "test"
reason = "   "
"#,
        )
        .unwrap();

        setting.apply(parsed.policy, ".hookah.toml", &mut warnings);

        assert_eq!(setting.policy.mode, PolicyMode::Assist);
        assert_eq!(setting.policy.required_checks, vec![CheckKind::Lint]);
        assert!(setting.policy.waivers.is_empty());
        assert_eq!(warnings.len(), 4);
    }

    #[test]
    fn invalid_env_policy_mode_warns_and_preserves_existing_mode() {
        let mut setting = PolicySetting {
            policy: CheckPolicy::strict(),
            source: Some(".hookah.toml".into()),
        };
        let mut warnings = Vec::new();

        finalize(
            &mut setting,
            Vec::new(),
            &|_| Some("bogus".into()),
            &mut warnings,
        );

        assert_eq!(setting.policy.mode, PolicyMode::Strict);
        assert_eq!(setting.source.as_deref(), Some(".hookah.toml"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains(POLICY_MODE_VAR));
    }

    #[test]
    fn waiver_missing_check_warns_while_preserving_strict_mode_and_required_checks() {
        let parsed = file::parse(
            r#"
[policy]
mode = "strict"
required_checks = ["lint", "test"]

[[policy.waivers]]
reason = "missing check key"
"#,
        )
        .unwrap();
        let mut setting = PolicySetting::default();
        let mut warnings = Vec::new();

        setting.apply(parsed.policy, ".hookah.toml", &mut warnings);

        assert_eq!(setting.policy.mode, PolicyMode::Strict);
        assert_eq!(
            setting.policy.required_checks,
            vec![CheckKind::Lint, CheckKind::Test]
        );
        assert!(setting.policy.waivers.is_empty());
        assert_eq!(
            warnings,
            vec![".hookah.toml: policy waiver missing check; ignoring it"]
        );
    }

    #[test]
    fn waiver_missing_reason_warns_while_preserving_strict_mode_and_required_checks() {
        let parsed = file::parse(
            r#"
[policy]
mode = "strict"
required_checks = ["lint", "mutation"]

[[policy.waivers]]
check = "mutation"
"#,
        )
        .unwrap();
        let mut setting = PolicySetting::default();
        let mut warnings = Vec::new();

        setting.apply(parsed.policy, ".hookah.toml", &mut warnings);

        assert_eq!(setting.policy.mode, PolicyMode::Strict);
        assert_eq!(
            setting.policy.required_checks,
            vec![CheckKind::Lint, CheckKind::Mutation]
        );
        assert!(setting.policy.waivers.is_empty());
        assert_eq!(
            warnings,
            vec![
                ".hookah.toml: policy waiver for \"mutation\" needs a non-empty reason; ignoring it"
            ]
        );
    }
}
