pub(crate) mod antigravity;
pub(crate) mod model;
pub(crate) mod shell;

use crate::args::HarnessKind;
use hookah_harness::protocol::Harness;

/// Antigravity has its own feedback protocol. All other harnesses implement Harness.
pub(crate) fn adapter(kind: HarnessKind) -> Option<&'static dyn Harness> {
    use hookah_harness::plugins::{hermes::Hermes, openclaw::Openclaw, pi::Pi};
    use hookah_harness::{
        claude::Claude, codex::Codex, cursor::Cursor, kimi::Kimi, opencode::Opencode, qoder::Qoder,
        zcode::ZCode,
    };
    const ADAPTERS: [Option<&dyn Harness>; hookah_setup::Target::ALL.len()] = [
        Some(&Claude),
        Some(&Codex),
        Some(&Qoder),
        Some(&ZCode),
        Some(&Kimi),
        None,
        Some(&Cursor),
        Some(&Opencode),
        Some(&Hermes),
        Some(&Pi),
        Some(&Openclaw),
    ];
    ADAPTERS[kind as usize]
}
