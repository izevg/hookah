use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use hookah_domain::light::{CheckPolicy, FindingWaiver, PolicyMode, PolicyWaiver};
use hookah_domain::toolchain::CheckKind;

use super::{POLICY_MODE_VAR, PolicySetting, finalize};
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
    let dir = std::env::temp_dir().join(format!("hookah-policy-cfg-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn apply_policy(toml: &str) -> (PolicySetting, Vec<String>) {
    let parsed = file::parse(toml).unwrap();
    let mut setting = PolicySetting::default();
    let mut warnings = Vec::new();
    setting.apply(parsed.policy, ".hookah.toml", &mut warnings);
    (setting, warnings)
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
    let (setting, warnings) = apply_policy(
        r#"
[policy]
mode = "strict"
required_checks = ["lint", "typecheck", "test"]

[[policy.waivers]]
check = "mutation"
reason = "Large refactor covered in nightly CI"
"#,
    );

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
    let (setting, warnings) = apply_policy(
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
    );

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
    let (setting, warnings) = apply_policy(
        r#"
[policy]
mode = "strict"
required_checks = ["lint", "test"]

[[policy.waivers]]
reason = "missing check key"
"#,
    );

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
    let (setting, warnings) = apply_policy(
        r#"
[policy]
mode = "strict"
required_checks = ["lint", "mutation"]

[[policy.waivers]]
check = "mutation"
"#,
    );

    assert_eq!(setting.policy.mode, PolicyMode::Strict);
    assert_eq!(
        setting.policy.required_checks,
        vec![CheckKind::Lint, CheckKind::Mutation]
    );
    assert!(setting.policy.waivers.is_empty());
    assert_eq!(
        warnings,
        vec![".hookah.toml: policy waiver for \"mutation\" needs a non-empty reason; ignoring it"]
    );
}

#[test]
fn required_checks_only_layer_updates_policy_source() {
    let (setting, warnings) = apply_policy("[policy]\nrequired_checks = [\"lint\"]\n");

    assert_eq!(setting.policy.required_checks, vec![CheckKind::Lint]);
    assert_eq!(setting.source.as_deref(), Some(".hookah.toml"));
    assert!(warnings.is_empty());
}

#[test]
fn waivers_only_layer_updates_policy_source() {
    let (setting, warnings) = apply_policy("[policy]\nwaivers = [\"pyscn/dead-code\"]\n");

    assert_eq!(
        setting.policy.finding_waivers,
        vec![FindingWaiver::rule("pyscn/dead-code")]
    );
    assert_eq!(setting.source.as_deref(), Some(".hookah.toml"));
    assert!(warnings.is_empty());
}

#[test]
fn duplicate_required_checks_are_deduplicated() {
    let (setting, warnings) = apply_policy("[policy]\nrequired_checks = [\"lint\", \"lint\"]\n");

    assert_eq!(setting.policy.required_checks, vec![CheckKind::Lint]);
    assert!(warnings.is_empty());
}

#[test]
fn detailed_waiver_with_only_rule_is_parsed() {
    let (setting, warnings) = apply_policy("[[policy.waivers]]\nrule = \"pyscn/complexity\"\n");

    assert_eq!(
        setting.policy.finding_waivers,
        vec![FindingWaiver {
            rule: Some("pyscn/complexity".into()),
            tool: None,
            path: None,
            reason: None,
        }]
    );
    assert!(warnings.is_empty());
}

#[test]
fn detailed_waiver_with_only_tool_is_parsed() {
    let (setting, warnings) = apply_policy("[[policy.waivers]]\ntool = \"polyscan\"\n");

    assert_eq!(
        setting.policy.finding_waivers,
        vec![FindingWaiver {
            rule: None,
            tool: Some("polyscan".into()),
            path: None,
            reason: None,
        }]
    );
    assert!(warnings.is_empty());
}

#[test]
fn detailed_waiver_with_only_path_is_parsed() {
    let (setting, warnings) = apply_policy("[[policy.waivers]]\npath = \"src/legacy/**\"\n");

    assert_eq!(
        setting.policy.finding_waivers,
        vec![FindingWaiver {
            rule: None,
            tool: None,
            path: Some("src/legacy/**".into()),
            reason: None,
        }]
    );
    assert!(warnings.is_empty());
}
