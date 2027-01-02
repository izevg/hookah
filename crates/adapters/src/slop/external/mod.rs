//! External sloppiness analyzers (`pyscn` and `polyscan`).
//!
//! Detects locally installed `pyscn` (Python) and `polyscan` (C++, Node, Rust, Java) binaries
//! without installing or fetching packages from the network, builds their structured JSON analysis
//! commands, and parses their output into normalized [`Finding`] values alongside built-in
//! `hookah-slop`.

pub mod detect;
pub mod parse;
mod sections;

pub use detect::{DetectedExternal, POLYSCAN, PYSCN, detect};
pub use parse::{ExternalSlopParsed, health_score, parse, parse_report};

/// Returns whether `name` identifies an external sloppiness analyzer managed by this module.
pub fn is_external_tool(name: &str) -> bool {
    matches!(name, PYSCN | POLYSCAN)
}

#[cfg(test)]
mod tests {
    use hookah_domain::project::{Ecosystem, Project};
    use hookah_domain::slop::{ExternalSlopConfig, ExternalSlopEngine};

    use super::*;

    #[test]
    fn swift_gets_no_external_tool_even_when_engines_are_requested() {
        let project = Project {
            root: "/workspace/Billing".into(),
            ecosystem: Ecosystem::Swift,
            manifests: vec![],
        };
        let config = ExternalSlopConfig {
            engines: Some(vec![
                ExternalSlopEngine::Pyscn,
                ExternalSlopEngine::Polyscan,
            ]),
            ..ExternalSlopConfig::default()
        };

        let result = detect(&project, &config, &[], None);

        assert_eq!(result, DetectedExternal::default());
    }
}
