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
    #[serde(default)]
    pub policy: PolicySection,
    /// Source writes through the shell are reported by default.
    #[serde(default)]
    pub shell_guard: ShellGuardSection,
}

/// Per-layer setting for the shell advisory.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ShellGuardSection {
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
    #[serde(default)]
    pub policy: PolicySection,
}

/// Check policy settings (`[policy]`) provided by a single config layer.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct PolicySection {
    pub mode: Option<String>,
    pub waivers: Option<Vec<WaiverEntry>>,
}

/// One waiver entry in `[policy].waivers` or `[[policy.waivers]]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum WaiverEntry {
    Rule(String),
    Detailed {
        rule: Option<String>,
        tool: Option<String>,
        path: Option<String>,
        reason: Option<String>,
    },
}

impl PolicySection {
    pub(super) fn apply(
        self,
        target: &mut hookah_domain::verdict::CheckPolicy,
        source: &str,
        warnings: &mut Vec<String>,
    ) -> bool {
        let mut applied = false;
        if let Some(raw_mode) = self.mode {
            if let Some(mode) = hookah_domain::verdict::PolicyMode::from_name(raw_mode.trim()) {
                target.mode = mode;
                applied = true;
            } else {
                warnings.push(format!(
                    "{source}: invalid policy.mode {raw_mode:?}; ignoring it"
                ));
            }
        }
        if let Some(entries) = self.waivers {
            let mut parsed = Vec::new();
            for entry in entries {
                let waiver = into_waiver(entry);
                if waiver.is_empty() {
                    warnings.push(format!("{source}: empty policy.waivers entry; ignoring it"));
                } else {
                    parsed.push(waiver);
                }
            }
            target.waivers = parsed;
            applied = true;
        }
        applied
    }
}

fn into_waiver(entry: WaiverEntry) -> hookah_domain::verdict::Waiver {
    let clean = |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    match entry {
        WaiverEntry::Rule(rule) => hookah_domain::verdict::Waiver {
            rule: clean(Some(rule)),
            ..Default::default()
        },
        WaiverEntry::Detailed {
            rule,
            tool,
            path,
            reason,
        } => hookah_domain::verdict::Waiver {
            rule: clean(rule),
            tool: clean(tool),
            path: clean(path),
            reason: clean(reason),
        },
    }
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
    ($section:ident => $target:ident { $($field:ident: $type:ty),+ $(,)? }) => {
        #[derive(Debug, Default, PartialEq, Eq, Deserialize)]
        #[serde(default)]
        pub struct $section {
            $(pub $field: Option<$type>),+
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
    max_index_delta: u8,
    max_tokens_budget: usize,
    max_match_work_budget: usize,
    max_inline_comment_block: u32,
    max_comment_ratio_pct: u32,
});

slop_overrides!(SlopRulesSection => SlopRules {
    comments: bool,
    escapes: bool,
    complexity: bool,
    duplication: bool,
    ui_a11y: bool,
});

/// Parses `text`; the error is a one-line reason.
pub fn parse(text: &str) -> Result<ConfigFile, String> {
    toml_edit::de::from_str(text).map_err(|e| e.to_string().replace('\n', " ").trim().to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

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
}
