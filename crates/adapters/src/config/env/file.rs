//! One config file: the TOML shape and its parser.
//!
//! The same shape serves all three sources. A project file (`.hookah.toml`,
//! `.hookah.local.toml`) uses `[env]`, `[shell_guard]`, and `[slop]`; the user config also uses
//! `[[project]]` sections, each with a
//! `path` and an `[project.env]`. A source ignores the part it does not use. Unknown keys are
//! ignored, so a file written for a newer `hookah` still gives an older one its `[env]`.

use std::collections::BTreeMap;

use serde::Deserialize;

/// A parsed config file.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ConfigFile {
    /// Variables for the project the file belongs to.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional model filter (`models = ["claude-sonnet-*", "gpt-5*"]`).
    ///
    /// In a project file (`.hookah.toml`, `.hookah.local.toml`) this applies to the project; in
    /// the user config it is the global default for every project unless overridden.
    #[serde(default)]
    pub models: Option<Vec<String>>,
    /// Per-project sections of the user config, in file order.
    #[serde(default)]
    pub project: Vec<ProjectSection>,
    /// Self-update switches of the user config.
    #[serde(default)]
    pub update: UpdateSection,
    #[serde(default)]
    pub slop: SlopSection,
    /// Verification policy settings (`[policy]`).
    #[serde(default)]
    pub policy: PolicySection,
    /// Source writes through the shell are reported by default.
    #[serde(default)]
    pub shell_guard: ShellGuardSection,
    /// Typed C/C++ toolchain and test mapping settings (`[cpp]`), decoded independently so a
    /// type error inside `[cpp]` never discards unrelated policy, env, model, or slop settings.
    #[serde(skip)]
    pub cpp: crate::config::cpp::CppSection,
    /// Session-start harness recommendation hints are enabled by default.
    #[serde(default)]
    pub hints: HintsSection,
}

/// Per-layer setting for the shell advisory.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ShellGuardSection {
    pub enabled: Option<bool>,
}

/// Per-layer setting for session-start harness hints (`[hints]`).
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
pub struct HintsSection {
    pub enabled: Option<bool>,
}

/// The `[update]` table of the user config.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UpdateSection {
    /// `false` switches every update check and install off.
    pub check: Option<bool>,
    /// `false` keeps the check and only notifies, never installs by itself.
    pub auto: Option<bool>,
}

/// A `[[project]]` section: settings for every project whose path matches.
#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct ProjectSection {
    /// Path prefix or glob, matched over the canonical project root.
    pub path: String,
    /// Optional model filter for matching projects.
    #[serde(default)]
    pub models: Option<Vec<String>>,
    /// Variables to set.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub slop: SlopSection,
    /// Verification policy overrides for matching projects (`[project.policy]`).
    #[serde(default)]
    pub policy: PolicySection,
    /// Typed C/C++ overrides for matching projects (`[project.cpp]`), decoded independently.
    #[serde(skip)]
    pub cpp: crate::config::cpp::CppSection,
}

/// Verification policy settings provided by one config layer.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct PolicySection {
    pub mode: Option<String>,
    pub required_checks: Option<Vec<String>>,
    pub waivers: Option<Vec<PolicyWaiverEntry>>,
}

/// One waiver entry in `[policy].waivers` or `[[policy.waivers]]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum PolicyWaiverEntry {
    Rule(String),
    Detailed(PolicyWaiverSection),
}

/// Detailed waiver entry supporting check-kind waivers (`check`, `reason`) and finding waivers
/// (`rule`, `tool`, `path`, `reason`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct PolicyWaiverSection {
    pub check: Option<String>,
    pub rule: Option<String>,
    pub tool: Option<String>,
    pub path: Option<String>,
    pub reason: Option<String>,
}

/// Sloppiness settings provided by a single config layer.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SlopSection {
    pub mode: Option<String>,
    pub profile: Option<String>,
    pub thresholds: Option<SlopThresholdsSection>,
    pub rules: Option<SlopRulesSection>,
    pub external: Option<SlopExternalSection>,
}

/// External sloppiness analyzer settings provided by a single config layer.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SlopExternalSection {
    pub enabled: Option<bool>,
    pub engines: Option<Vec<String>>,
    pub phase: Option<String>,
}

impl SlopExternalSection {
    pub(super) fn apply(
        self,
        target: &mut hookah_domain::slop::ExternalSlopConfig,
        source: &str,
        warnings: &mut Vec<String>,
    ) -> bool {
        let mut applied = false;
        if let Some(enabled) = self.enabled {
            target.enabled = enabled;
            applied = true;
        }
        if let Some(raw_engines) = self.engines {
            applied |= apply_engines(target, raw_engines, source, warnings);
        }
        if let Some(phase) = self.phase {
            applied |= apply_phase(target, &phase, source, warnings);
        }
        applied
    }
}

fn apply_engines(
    target: &mut hookah_domain::slop::ExternalSlopConfig,
    raw_engines: Vec<String>,
    source: &str,
    warnings: &mut Vec<String>,
) -> bool {
    let had_entries = !raw_engines.is_empty();
    let mut parsed = Vec::new();
    for raw in raw_engines {
        match hookah_domain::slop::ExternalSlopEngine::from_name(raw.trim()) {
            Some(engine) if !parsed.contains(&engine) => parsed.push(engine),
            Some(_) => {}
            None => warnings.push(format!(
                "{source}: invalid slop.external.engines entry {raw:?}; ignoring it"
            )),
        }
    }
    if !had_entries || !parsed.is_empty() {
        target.engines = Some(parsed);
        return true;
    }
    false
}

fn apply_phase(
    target: &mut hookah_domain::slop::ExternalSlopConfig,
    raw: &str,
    source: &str,
    warnings: &mut Vec<String>,
) -> bool {
    if let Some(phase) = hookah_domain::slop::ExternalSlopPhase::from_name(raw.trim()) {
        target.phase = phase;
        return true;
    }
    warnings.push(format!(
        "{source}: invalid slop.external.phase {raw:?}; ignoring it"
    ));
    false
}

macro_rules! slop_overrides {
    ($section:ident => $target:ident { $($field:ident: $type:ty),+ $(,)? } $($extra:tt)*) => {
        #[derive(Debug, Default, PartialEq, Eq, Deserialize)]
        #[serde(default)]
        pub struct $section {
            $(pub $field: Option<$type>,)+
            $($extra)*
        }

        impl $section {
            pub(super) fn apply(self, target: &mut hookah_domain::slop::$target) -> bool {
                let mut applied = false;
                $(
                    if let Some(value) = self.$field {
                        target.$field = value;
                        applied = true;
                    }
                )+
                applied
            }
        }
    };
}

slop_overrides!(SlopThresholdsSection => SlopThresholds {
    max_cc: u32,
    max_nesting: u32,
    max_function_sloc: u32,
    max_file_sloc: u32,
    max_params: u32,
    min_clone_tokens: usize,
    min_clone_lines: u32,
    max_tokens_budget: usize,
    max_match_work_budget: usize,
    max_inline_comment_block: u32,
    max_comment_ratio_pct: u32,
}
    #[serde(deserialize_with = "present")]
    pub max_index_delta: bool,
);

fn present<'de, D: serde::Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(value).map(|_| true)
}

slop_overrides!(SlopRulesSection => SlopRules {
    comments: bool,
    escapes: bool,
    complexity: bool,
    duplication: bool,
    ui_a11y: bool,
});

/// Parses `text`; the error is a one-line reason.
///
/// The `[cpp]` and `[project.cpp]` tables are decoded independently after the main structure so
/// a type error in a C/C++ field emits a field-level diagnostic without discarding valid policy,
/// env, model, or slop settings.
pub fn parse(text: &str) -> Result<ConfigFile, String> {
    let mut parsed: ConfigFile = toml_edit::de::from_str(text)
        .map_err(|e| e.to_string().replace('\n', " ").trim().to_string())?;
    if let Ok(doc) = text.parse::<toml_edit::DocumentMut>() {
        if let Some(cpp_item) = doc.get("cpp") {
            parsed.cpp = crate::config::cpp::parse_cpp_item(cpp_item);
        }
        decode_project_cpp_sections(&doc, &mut parsed.project);
    }
    Ok(parsed)
}

fn decode_project_cpp_sections(doc: &toml_edit::DocumentMut, sections: &mut [ProjectSection]) {
    let Some(project_item) = doc.get("project") else {
        return;
    };
    if let Some(tables) = project_item.as_array_of_tables() {
        for (section, table) in sections.iter_mut().zip(tables.iter()) {
            if let Some(cpp_item) = table.get("cpp") {
                section.cpp = crate::config::cpp::parse_cpp_item(cpp_item);
            }
        }
    } else if let Some(array) = project_item.as_array() {
        for (section, value) in sections.iter_mut().zip(array.iter()) {
            if let Some(table) = value.as_inline_table()
                && let Some(cpp_val) = table.get("cpp")
            {
                section.cpp = match cpp_val.as_inline_table() {
                    Some(cpp_table) => crate::config::cpp::parse_cpp_table(cpp_table),
                    None => crate::config::cpp::CppSection {
                        parse_warnings: vec!["cpp must be a table; ignoring it".into()],
                        ..crate::config::cpp::CppSection::default()
                    },
                };
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn reports_non_table_cpp_in_both_project_list_syntaxes() {
        let array = "project = [{ path = '/example', cpp = false }]";
        let tables = "[[project]]\npath = '/example'\ncpp = false";

        let warnings = [array, tables].map(|text| {
            let mut config = parse(text).unwrap();
            std::mem::take(&mut config.project[0].cpp.parse_warnings)
        });

        assert_eq!(
            warnings,
            [(); 2].map(|()| vec!["cpp must be a table; ignoring it".to_owned()])
        );
    }

    #[test]
    fn reads_env_and_project_sections() {
        let file = parse(
            "[env]\nA = \"1\"\n[[project]]\npath = \"/x/**\"\n[project.env]\nB = \"2\"\n[[project]]\npath = \"/y\"\n",
        )
        .unwrap();
        assert_eq!(file.env["A"], "1");
        assert_eq!(file.project.len(), 2);
        assert_eq!(file.project[0].path, "/x/**");
        assert_eq!(file.project[0].env["B"], "2");
        assert!(file.project[1].env.is_empty());
    }

    #[test]
    fn an_empty_file_and_unknown_keys_are_fine() {
        assert_eq!(parse("").unwrap(), ConfigFile::default());
        assert_eq!(
            parse("future = 1\n[tools]\nx = 2\n").unwrap(),
            ConfigFile::default()
        );
    }

    #[test]
    fn reads_the_update_table() {
        let file = parse("[update]\ncheck = false\nauto = true\nfuture = 1\n").unwrap();
        assert_eq!(file.update.check, Some(false));
        assert_eq!(file.update.auto, Some(true));
        assert_eq!(
            parse("[update]\n").unwrap().update,
            UpdateSection::default()
        );
        assert_eq!(parse("").unwrap().update.check, None);
        assert!(parse("[update]\ncheck = \"no\"\n").is_err());
    }

    #[test]
    fn reads_models_at_top_level_and_in_project_sections() {
        let file = parse(
            "models = [\"claude-sonnet-*\", \"gpt-5*\"]\n[[project]]\npath = \"/x\"\nmodels = []\n",
        )
        .unwrap();
        assert_eq!(
            file.models,
            Some(vec!["claude-sonnet-*".into(), "gpt-5*".into()])
        );
        assert_eq!(file.project[0].models, Some(vec![]));
        assert!(parse("models = \"gpt-5\"\n").is_err());
        assert!(parse("models = [1]\n").is_err());
    }

    #[test]
    fn malformed_input_is_an_error() {
        assert!(parse("[env\nA=1").is_err());
        assert!(parse("[env]\nA = 1\n").is_err(), "values must be strings");
        assert!(parse("[[project]]\n").is_err(), "a section needs a path");
        assert!(!parse("[env]\nA = 1\n").unwrap_err().contains('\n'));
    }

    #[test]
    fn retired_threshold_records_presence_even_when_the_value_is_false() {
        let config = parse("[slop.thresholds]\nmax_index_delta = false").unwrap();

        assert!(config.slop.thresholds.unwrap().max_index_delta);
    }

    #[test]
    fn retired_threshold_still_rejects_a_malformed_value() {
        let mut malformed = serde_json::Deserializer::from_str("[");

        assert!(present(&mut malformed).is_err());
    }

    #[test]
    fn slop_external_engines_only_reports_applied() {
        use hookah_domain::slop::{ExternalSlopConfig, ExternalSlopEngine};

        let section = SlopExternalSection {
            enabled: None,
            engines: Some(vec!["pyscn".into()]),
            phase: None,
        };
        let mut target = ExternalSlopConfig::default();
        let mut warnings = Vec::new();

        let applied = section.apply(&mut target, ".hookah.toml", &mut warnings);

        assert!(applied);
        assert_eq!(target.engines, Some(vec![ExternalSlopEngine::Pyscn]));
        assert!(warnings.is_empty());
    }

    #[test]
    fn slop_external_phase_only_reports_applied() {
        use hookah_domain::slop::{ExternalSlopConfig, ExternalSlopPhase};

        let section = SlopExternalSection {
            enabled: None,
            engines: None,
            phase: Some("both".into()),
        };
        let mut target = ExternalSlopConfig::default();
        let mut warnings = Vec::new();

        let applied = section.apply(&mut target, ".hookah.toml", &mut warnings);

        assert!(applied);
        assert_eq!(target.phase, ExternalSlopPhase::Both);
        assert!(warnings.is_empty());
    }

    #[test]
    fn slop_external_explicit_empty_engines_overrides_with_empty_list() {
        use hookah_domain::slop::ExternalSlopConfig;

        let section = SlopExternalSection {
            enabled: None,
            engines: Some(Vec::new()),
            phase: None,
        };
        let mut target = ExternalSlopConfig::default();
        let mut warnings = Vec::new();

        let applied = section.apply(&mut target, ".hookah.toml", &mut warnings);

        assert!(applied);
        assert_eq!(target.engines, Some(Vec::new()));
        assert!(warnings.is_empty());
    }

    #[test]
    fn slop_external_all_invalid_engines_preserves_existing_engines_and_warns() {
        use hookah_domain::slop::{ExternalSlopConfig, ExternalSlopEngine};

        let section = SlopExternalSection {
            enabled: None,
            engines: Some(vec!["bogus".into()]),
            phase: None,
        };
        let mut target = ExternalSlopConfig {
            engines: Some(vec![ExternalSlopEngine::Pyscn]),
            ..ExternalSlopConfig::default()
        };
        let mut warnings = Vec::new();

        let applied = section.apply(&mut target, ".hookah.toml", &mut warnings);

        assert!(!applied);
        assert_eq!(target.engines, Some(vec![ExternalSlopEngine::Pyscn]));
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn slop_external_duplicate_engines_are_deduplicated() {
        use hookah_domain::slop::{ExternalSlopConfig, ExternalSlopEngine};

        let section = SlopExternalSection {
            enabled: None,
            engines: Some(vec!["pyscn".into(), "pyscn".into()]),
            phase: None,
        };
        let mut target = ExternalSlopConfig::default();
        let mut warnings = Vec::new();

        let applied = section.apply(&mut target, ".hookah.toml", &mut warnings);

        assert!(applied);
        assert_eq!(target.engines, Some(vec![ExternalSlopEngine::Pyscn]));
        assert!(warnings.is_empty());
    }

    #[test]
    fn invalid_cpp_type_does_not_reject_policy_or_env_in_project_or_user_sections() {
        let toml = r#"
[env]
A = "1"
[policy]
mode = "strict"
required_checks = ["typecheck"]
[cpp]
lint = 2
build_dir = "build"

[[project]]
path = "/x/**"
[project.policy]
mode = "strict"
required_checks = ["lint"]
[project.cpp]
typecheck = false
lint = "clang-tidy"
"#;

        let file = parse(toml).unwrap();

        assert_eq!(file.env["A"], "1");
        assert_eq!(file.policy.mode.as_deref(), Some("strict"));
        assert_eq!(file.cpp.lint, None);
        assert_eq!(file.cpp.build_dir.as_deref(), Some("build"));
        assert_eq!(file.cpp.parse_warnings.len(), 1);
        assert_eq!(file.project[0].policy.mode.as_deref(), Some("strict"));
        assert_eq!(file.project[0].cpp.typecheck, None);
        assert_eq!(file.project[0].cpp.lint.as_deref(), Some("clang-tidy"));
        assert_eq!(file.project[0].cpp.parse_warnings.len(), 1);
    }
}
