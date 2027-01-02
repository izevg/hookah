//! Cursor harness adapter (the IDE agent and the `cursor-agent` CLI).
//!
//! Command hooks configured in `.cursor/hooks.json`: `sessionStart` starts the baseline,
//! `afterFileEdit` runs the edit phase, and `stop` runs the stop phase. `afterFileEdit` cannot
//! talk to the model, so `stop` is the enforcement point. See `docs/setup/hooks/ide/cursor.md`.

pub mod payload;
pub mod response;

/// The Cursor adapter.
#[derive(Debug, Clone, Copy, Default)]
pub struct Cursor;

command_hook!(Cursor);
