//! External sloppiness analyzers (`pyscn` and `polyscan`).
//!
//! Detects locally installed `pyscn` (Python) and `polyscan` (Node, Rust, Java) binaries without
//! ever installing or fetching packages from the network, builds their structured JSON analysis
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
