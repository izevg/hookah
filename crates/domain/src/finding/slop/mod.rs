//! Configuration, measurements, and policy for native sloppiness analysis.

mod external;
mod metrics;
mod policy;
mod score;

pub use external::*;
pub use metrics::*;
pub use policy::*;
pub use score::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SlopMode {
    Off,
    #[default]
    Warn,
    Block,
}

impl SlopMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Block => "block",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "off" => Some(Self::Off),
            "warn" => Some(Self::Warn),
            "block" => Some(Self::Block),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SlopProfile {
    Minimal,
    #[default]
    Default,
    Strict,
}

impl SlopProfile {
    pub fn name(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Default => "default",
            Self::Strict => "strict",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "minimal" => Some(Self::Minimal),
            "default" => Some(Self::Default),
            "strict" => Some(Self::Strict),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlopThresholds {
    pub max_cc: u32,
    pub max_nesting: u32,
    pub max_function_sloc: u32,
    pub max_file_sloc: u32,
    pub max_params: u32,
    pub min_clone_tokens: usize,
    pub min_clone_lines: u32,
    pub max_index_delta: u8,
    pub max_tokens_budget: usize,
    pub max_match_work_budget: usize,
    pub max_inline_comment_block: u32,
    pub max_comment_ratio_pct: u32,
}

impl Default for SlopThresholds {
    fn default() -> Self {
        Self {
            max_cc: 10,
            max_nesting: 4,
            max_function_sloc: 80,
            max_file_sloc: 400,
            max_params: 6,
            min_clone_tokens: 100,
            min_clone_lines: 3,
            max_index_delta: 3,
            max_tokens_budget: 2_000_000,
            max_match_work_budget: 100_000_000,
            max_inline_comment_block: 5,
            max_comment_ratio_pct: 40,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlopRules {
    pub comments: bool,
    pub escapes: bool,
    pub complexity: bool,
    pub duplication: bool,
    pub ui_a11y: bool,
}

impl Default for SlopRules {
    fn default() -> Self {
        Self {
            comments: true,
            escapes: true,
            complexity: true,
            duplication: true,
            ui_a11y: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlopConfig {
    pub mode: SlopMode,
    pub profile: SlopProfile,
    pub thresholds: SlopThresholds,
    pub rules: SlopRules,
    pub external: ExternalSlopConfig,
}

impl SlopConfig {
    pub fn for_profile(profile: SlopProfile) -> Self {
        let mut config = Self {
            profile,
            ..Self::default()
        };
        match profile {
            SlopProfile::Minimal => {
                config.rules.comments = false;
                config.rules.duplication = false;
            }
            SlopProfile::Default => {}
            SlopProfile::Strict => {
                config.thresholds.max_cc = 8;
                config.thresholds.max_nesting = 3;
                config.thresholds.max_function_sloc = 60;
                config.thresholds.max_file_sloc = 300;
                config.thresholds.max_params = 5;
            }
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_and_profile_names_are_stable_and_reject_unknown_values() {
        for (name, mode) in [
            ("off", SlopMode::Off),
            ("warn", SlopMode::Warn),
            ("block", SlopMode::Block),
        ] {
            assert_eq!(mode.name(), name);
            assert_eq!(SlopMode::from_name(name), Some(mode));
        }
        for (name, profile) in [
            ("minimal", SlopProfile::Minimal),
            ("default", SlopProfile::Default),
            ("strict", SlopProfile::Strict),
        ] {
            assert_eq!(profile.name(), name);
            assert_eq!(SlopProfile::from_name(name), Some(profile));
        }
        assert_eq!(SlopMode::from_name("unknown"), None);
        assert_eq!(SlopProfile::from_name("unknown"), None);
    }

    #[test]
    fn profiles_change_only_their_documented_thresholds_and_rules() {
        let defaults = SlopConfig::default();
        assert_eq!(SlopConfig::for_profile(SlopProfile::Default), defaults);
        assert_eq!(
            SlopConfig::for_profile(SlopProfile::Minimal),
            SlopConfig {
                profile: SlopProfile::Minimal,
                rules: SlopRules {
                    comments: false,
                    duplication: false,
                    ..defaults.rules.clone()
                },
                ..defaults.clone()
            }
        );
        assert_eq!(
            SlopConfig::for_profile(SlopProfile::Strict),
            SlopConfig {
                profile: SlopProfile::Strict,
                thresholds: SlopThresholds {
                    max_cc: 8,
                    max_nesting: 3,
                    max_function_sloc: 60,
                    max_file_sloc: 300,
                    max_params: 5,
                    ..defaults.thresholds.clone()
                },
                ..defaults
            }
        );
    }
}
