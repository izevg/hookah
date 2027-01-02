//! ZCode native command hooks for a session start, a successful file edit, and a stop.

mod payload;
mod response;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;

/// The ZCode adapter.
#[derive(Debug, Clone, Copy, Default)]
pub struct ZCode;

command_hook!(ZCode);
