//! Configuration and report types for external sloppiness analyzers (`pyscn`, `polyscan`).

use std::path::Path;

use crate::finding::Finding;
use crate::project::Ecosystem;
use crate::session::Phase;
use crate::verdict::CheckStatus;

/// Supported external sloppiness analyzer engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternalSlopEngine {
    /// `pyscn` for Python projects.
    Pyscn,
    /// `polyscan` for C++, TypeScript/JavaScript, Rust, and Java projects.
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
                Ecosystem::Cpp | Ecosystem::Node | Ecosystem::Rust | Ecosystem::Java
            ),
        }
    }

    /// Returns the matching external engine for `ecosystem`, if any.
    pub fn for_ecosystem(ecosystem: Ecosystem) -> Option<Self> {
        match ecosystem {
            Ecosystem::Python => Some(Self::Pyscn),
            Ecosystem::Cpp | Ecosystem::Node | Ecosystem::Rust | Ecosystem::Java => {
                Some(Self::Polyscan)
            }
            Ecosystem::CSharp | Ecosystem::Php | Ecosystem::Swift => None,
        }
    }

    /// Returns whether this engine supports analyzing `path` based on its file extension.
    pub fn supports_file(self, path: &Path) -> bool {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        let ext = ext.to_ascii_lowercase();
        let exts: &[&str] = match self {
            Self::Pyscn => &["py", "pyi"],
            Self::Polyscan => &[
                "ts", "tsx", "js", "jsx", "mjs", "cjs", "rs", "java", "go", "cc", "cpp", "cxx",
                "h", "hh", "hpp", "hxx", "ipp", "inl",
            ],
        };
        exts.contains(&ext.as_str())
    }

    /// Filters explicit target paths to those supported by `tool_name`, preserving `"."` and
    /// unknown tool names unchanged.
    pub fn filter_targets(tool_name: &str, targets: &[String]) -> Vec<String> {
        let Some(engine) = Self::from_name(tool_name) else {
            return targets.to_vec();
        };
        targets
            .iter()
            .filter(|target| target.as_str() == "." || engine.supports_file(Path::new(target)))
            .cloned()
            .collect()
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
    fn engine_names_round_trip_and_reject_unknown() {
        let parsed = (
            ExternalSlopEngine::from_name(ExternalSlopEngine::Pyscn.name()),
            ExternalSlopEngine::from_name(ExternalSlopEngine::Polyscan.name()),
            ExternalSlopEngine::from_name("unknown"),
        );

        assert_eq!(
            parsed,
            (
                Some(ExternalSlopEngine::Pyscn),
                Some(ExternalSlopEngine::Polyscan),
                None,
            )
        );
    }

    #[test]
    fn engine_ecosystem_mapping_matches_supported_languages() {
        let mapped = (
            ExternalSlopEngine::for_ecosystem(Ecosystem::Cpp),
            ExternalSlopEngine::for_ecosystem(Ecosystem::Python),
            ExternalSlopEngine::for_ecosystem(Ecosystem::Node),
            ExternalSlopEngine::for_ecosystem(Ecosystem::Rust),
            ExternalSlopEngine::for_ecosystem(Ecosystem::Java),
            ExternalSlopEngine::for_ecosystem(Ecosystem::Php),
        );

        assert_eq!(
            mapped,
            (
                Some(ExternalSlopEngine::Polyscan),
                Some(ExternalSlopEngine::Pyscn),
                Some(ExternalSlopEngine::Polyscan),
                Some(ExternalSlopEngine::Polyscan),
                Some(ExternalSlopEngine::Polyscan),
                None,
            )
        );
    }

    #[test]
    fn engine_supports_reflects_target_ecosystems() {
        let support = (
            ExternalSlopEngine::Pyscn.supports(Ecosystem::Python),
            ExternalSlopEngine::Pyscn.supports(Ecosystem::Cpp),
            ExternalSlopEngine::Pyscn.supports(Ecosystem::Rust),
            ExternalSlopEngine::Polyscan.supports(Ecosystem::Cpp),
            ExternalSlopEngine::Polyscan.supports(Ecosystem::Node),
            ExternalSlopEngine::Polyscan.supports(Ecosystem::Python),
        );

        assert_eq!(support, (true, false, false, true, true, false));
    }

    #[test]
    fn csharp_has_no_external_slop_engine() {
        let ecosystem = Ecosystem::CSharp;

        let engine = ExternalSlopEngine::for_ecosystem(ecosystem);
        let supported = [
            ExternalSlopEngine::Pyscn.supports(ecosystem),
            ExternalSlopEngine::Polyscan.supports(ecosystem),
        ];

        assert_eq!(engine, None);
        assert_eq!(supported, [false, false]);
    }

    #[test]
    fn swift_has_no_external_slop_engine() {
        let ecosystem = Ecosystem::Swift;

        let engine = ExternalSlopEngine::for_ecosystem(ecosystem);

        assert_eq!(engine, None);
    }

    #[test]
    fn pyscn_does_not_support_swift() {
        let engine = ExternalSlopEngine::Pyscn;

        let supported = engine.supports(Ecosystem::Swift);

        assert!(!supported);
    }

    #[test]
    fn polyscan_does_not_support_swift() {
        let engine = ExternalSlopEngine::Polyscan;

        let supported = engine.supports(Ecosystem::Swift);

        assert!(!supported);
    }

    #[test]
    fn engine_supports_file_filters_by_supported_extensions() {
        let support = (
            ExternalSlopEngine::Pyscn.supports_file(Path::new("pkg/a.py")),
            ExternalSlopEngine::Pyscn.supports_file(Path::new("pkg/a.pyi")),
            ExternalSlopEngine::Pyscn.supports_file(Path::new("README.md")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("src/a.ts")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("src/a.rs")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("src/a.cpp")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("pkg/a.py")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("README.md")),
        );

        assert_eq!(support, (true, true, false, true, true, true, false, false));
    }

    #[test]
    fn polyscan_supports_upstream_cpp_extensions_and_excludes_c_and_tpp() {
        let supported = (
            ExternalSlopEngine::Polyscan.supports_file(Path::new("src/a.cpp")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("src/a.cc")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("src/a.cxx")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("include/a.hpp")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("include/a.hh")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("include/a.hxx")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("include/a.h")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("include/a.ipp")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("include/a.inl")),
        );
        let excluded = (
            ExternalSlopEngine::Polyscan.supports_file(Path::new("src/a.c")),
            ExternalSlopEngine::Polyscan.supports_file(Path::new("include/a.tpp")),
        );

        assert_eq!(
            supported,
            (true, true, true, true, true, true, true, true, true)
        );
        assert_eq!(excluded, (false, false));
    }

    #[test]
    fn default_config_runs_external_slop_in_stop_phase_only() {
        let cfg = ExternalSlopConfig::default();

        let runs = (
            cfg.enabled,
            cfg.runs_in(Phase::Edit),
            cfg.runs_in(Phase::Stop),
        );

        assert_eq!(runs, (true, false, true));
        assert_eq!(cfg.engines, None);
        assert_eq!(cfg.phase, ExternalSlopPhase::Stop);
    }

    #[test]
    fn both_phase_config_runs_external_slop_in_edit_and_stop() {
        let cfg = ExternalSlopConfig {
            phase: ExternalSlopPhase::Both,
            ..Default::default()
        };

        let runs = (cfg.runs_in(Phase::Edit), cfg.runs_in(Phase::Stop));

        assert_eq!(runs, (true, true));
    }

    #[test]
    fn disabled_config_blocks_allowlisted_engine_and_phases() {
        let cfg = ExternalSlopConfig {
            enabled: false,
            engines: Some(vec![ExternalSlopEngine::Pyscn]),
            phase: ExternalSlopPhase::Both,
        };

        let gates = (
            cfg.allows(ExternalSlopEngine::Pyscn),
            cfg.explicitly_requested(ExternalSlopEngine::Pyscn),
            cfg.runs_in(Phase::Stop),
        );

        assert_eq!(gates, (false, false, false));
    }

    #[test]
    fn allowlist_enables_only_listed_engine() {
        let cfg = ExternalSlopConfig {
            enabled: true,
            engines: Some(vec![ExternalSlopEngine::Pyscn]),
            phase: ExternalSlopPhase::Stop,
        };

        let gates = (
            cfg.allows(ExternalSlopEngine::Pyscn),
            cfg.explicitly_requested(ExternalSlopEngine::Pyscn),
            cfg.allows(ExternalSlopEngine::Polyscan),
            cfg.explicitly_requested(ExternalSlopEngine::Polyscan),
        );

        assert_eq!(gates, (true, true, false, false));
    }

    #[test]
    fn filter_targets_keeps_dot_and_supported_files_for_known_engine() {
        let targets = vec![
            ".".into(),
            "src/lib.rs".into(),
            "pkg/app.py".into(),
            "README.md".into(),
        ];

        let filtered = ExternalSlopEngine::filter_targets("polyscan", &targets);

        assert_eq!(filtered, vec![".".to_string(), "src/lib.rs".to_string()]);
    }

    #[test]
    fn filter_targets_preserves_targets_for_unknown_tool() {
        let targets = vec!["README.md".into(), "pkg/app.py".into()];

        let filtered = ExternalSlopEngine::filter_targets("custom-tool", &targets);

        assert_eq!(filtered, targets);
    }

    #[test]
    fn phase_names_return_stable_lowercase_identifiers() {
        let names = (
            ExternalSlopPhase::Stop.name(),
            ExternalSlopPhase::Both.name(),
        );

        assert_eq!(names, ("stop", "both"));
    }

    #[test]
    fn phase_from_name_parses_known_values_and_rejects_unknown() {
        let parsed = (
            ExternalSlopPhase::from_name("stop"),
            ExternalSlopPhase::from_name("both"),
            ExternalSlopPhase::from_name("edit"),
        );

        assert_eq!(
            parsed,
            (
                Some(ExternalSlopPhase::Stop),
                Some(ExternalSlopPhase::Both),
                None,
            )
        );
    }
}
