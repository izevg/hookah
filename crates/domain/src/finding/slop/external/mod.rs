//! Configuration and report types for external sloppiness analyzers (`pyscn`, `polyscan`).

use crate::finding::Finding;
use crate::project::Ecosystem;
use crate::session::Phase;
use crate::verdict::CheckStatus;

/// Supported external sloppiness analyzer engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternalSlopEngine {
    /// `pyscn` for Python projects.
    Pyscn,
    /// `polyscan` for TypeScript/JavaScript, Rust, and Java projects.
    Polyscan,
}

impl ExternalSlopEngine {
    /// Stable lowercase identifier used in configuration, tool names, and rule prefixes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Pyscn => "pyscn",
            Self::Polyscan => "polyscan",
        }
    }

    /// Parses an engine name from configuration.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "pyscn" => Some(Self::Pyscn),
            "polyscan" => Some(Self::Polyscan),
            _ => None,
        }
    }

    /// Returns whether this engine analyzes projects in `ecosystem`.
    pub fn supports(self, ecosystem: Ecosystem) -> bool {
        match self {
            Self::Pyscn => ecosystem == Ecosystem::Python,
            Self::Polyscan => matches!(
                ecosystem,
                Ecosystem::Node | Ecosystem::Rust | Ecosystem::Java
            ),
        }
    }

    /// Returns the matching external engine for `ecosystem`, if any.
    pub fn for_ecosystem(ecosystem: Ecosystem) -> Option<Self> {
        match ecosystem {
            Ecosystem::Python => Some(Self::Pyscn),
            Ecosystem::Node | Ecosystem::Rust | Ecosystem::Java => Some(Self::Polyscan),
            Ecosystem::Php => None,
        }
    }
}

/// Which hook phases execute external sloppiness analyzers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ExternalSlopPhase {
    /// Run external sloppiness analyzers only in the stop phase (default, keeping edits fast).
    #[default]
    Stop,
    /// Run external sloppiness analyzers in both edit and stop phases.
    Both,
}

impl ExternalSlopPhase {
    /// Stable lowercase identifier used in configuration.
    pub fn name(self) -> &'static str {
        if self == Self::Both { "both" } else { "stop" }
    }

    /// Parses a phase setting from configuration.
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Stop, Self::Both]
            .into_iter()
            .find(|phase| phase.name() == name)
    }

    /// Returns whether external analyzers run during `phase`.
    pub fn runs_in(self, phase: Phase) -> bool {
        self == Self::Both || phase == Phase::Stop
    }
}

/// Configuration for external sloppiness analyzers under `[slop.external]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSlopConfig {
    /// Whether external analyzers are enabled (default `true`).
    pub enabled: bool,
    /// Optional explicit allowlist of engines. `None` auto-detects project-configured engines.
    pub engines: Option<Vec<ExternalSlopEngine>>,
    /// Hook phases where external analyzers execute (default `stop`).
    pub phase: ExternalSlopPhase,
}

impl Default for ExternalSlopConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            engines: None,
            phase: ExternalSlopPhase::Stop,
        }
    }
}

impl ExternalSlopConfig {
    /// Returns whether `engine` is allowed by `enabled` and the optional `engines` allowlist.
    pub fn allows(&self, engine: ExternalSlopEngine) -> bool {
        self.enabled
            && self
                .engines
                .as_ref()
                .is_none_or(|list| list.contains(&engine))
    }

    /// Returns whether `engine` was explicitly listed in `engines` while external slop is enabled.
    pub fn explicitly_requested(&self, engine: ExternalSlopEngine) -> bool {
        self.enabled
            && self
                .engines
                .as_ref()
                .is_some_and(|list| list.contains(&engine))
    }

    /// Returns whether external analyzers should run during `phase`.
    pub fn runs_in(&self, phase: Phase) -> bool {
        self.enabled && self.phase.runs_in(phase)
    }
}

/// Side-by-side result from one external sloppiness analyzer in `hookah slop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSlopReport {
    /// Engine name (`pyscn` or `polyscan`).
    pub engine: String,
    /// Execution status.
    pub status: CheckStatus,
    /// Optional health score (0-100, higher is healthier) reported by the engine.
    pub health_score: Option<u8>,
    /// Total normalized findings emitted by this engine.
    pub findings_count: usize,
    /// Normalized findings emitted by this engine.
    pub findings: Vec<Finding>,
    /// Diagnostic detail when skipped, timed out, or errored.
    pub detail: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_names_and_ecosystems_match_specification() {
        assert_eq!(ExternalSlopEngine::Pyscn.name(), "pyscn");
        assert_eq!(
            ExternalSlopEngine::from_name("pyscn"),
            Some(ExternalSlopEngine::Pyscn)
        );
        assert_eq!(ExternalSlopEngine::Polyscan.name(), "polyscan");
        assert_eq!(
            ExternalSlopEngine::from_name("polyscan"),
            Some(ExternalSlopEngine::Polyscan)
        );
        assert_eq!(ExternalSlopEngine::from_name("unknown"), None);

        assert!(ExternalSlopEngine::Pyscn.supports(Ecosystem::Python));
        assert!(!ExternalSlopEngine::Pyscn.supports(Ecosystem::Rust));
        assert!(ExternalSlopEngine::Polyscan.supports(Ecosystem::Node));
        assert!(ExternalSlopEngine::Polyscan.supports(Ecosystem::Rust));
        assert!(ExternalSlopEngine::Polyscan.supports(Ecosystem::Java));
        assert!(!ExternalSlopEngine::Polyscan.supports(Ecosystem::Python));
        assert_eq!(ExternalSlopEngine::for_ecosystem(Ecosystem::Php), None);
    }

    #[test]
    fn phase_defaults_to_stop_only_and_both_includes_edit() {
        let cfg = ExternalSlopConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.engines, None);
        assert_eq!(cfg.phase, ExternalSlopPhase::Stop);
        assert!(!cfg.runs_in(Phase::Edit));
        assert!(cfg.runs_in(Phase::Stop));

        let both = ExternalSlopConfig {
            phase: ExternalSlopPhase::Both,
            ..Default::default()
        };
        assert!(both.runs_in(Phase::Edit));
        assert!(both.runs_in(Phase::Stop));
    }

    #[test]
    fn allowlist_and_disabled_gate_engine_activation() {
        let disabled = ExternalSlopConfig {
            enabled: false,
            engines: Some(vec![ExternalSlopEngine::Pyscn]),
            phase: ExternalSlopPhase::Both,
        };
        assert!(!disabled.allows(ExternalSlopEngine::Pyscn));
        assert!(!disabled.explicitly_requested(ExternalSlopEngine::Pyscn));
        assert!(!disabled.runs_in(Phase::Stop));

        let allowlist = ExternalSlopConfig {
            enabled: true,
            engines: Some(vec![ExternalSlopEngine::Pyscn]),
            phase: ExternalSlopPhase::Stop,
        };
        assert!(allowlist.allows(ExternalSlopEngine::Pyscn));
        assert!(allowlist.explicitly_requested(ExternalSlopEngine::Pyscn));
        assert!(!allowlist.allows(ExternalSlopEngine::Polyscan));
        assert!(!allowlist.explicitly_requested(ExternalSlopEngine::Polyscan));
    }
}
