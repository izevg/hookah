//! Codex CLI harness adapter.
//!
//! Command hooks configured in `config.toml` `[hooks]` or `hooks.json`: `PostToolUse` for
//! `apply_patch` runs the edit phase and `Stop` runs the stop phase. See
//! `docs/setup/hooks/cli/codex.md`.

pub mod payload;
pub mod response;

/// The Codex CLI adapter.
#[derive(Debug, Clone, Copy, Default)]
pub struct Codex;

command_hook!(Codex);
