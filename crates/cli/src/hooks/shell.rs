//! Shell advisories run outside toolchain discovery and model filtering.

use std::path::Path;

use hookah_adapters::config::env::{Host, shell_guard_enabled};
use hookah_domain::shell::{detect_code_write_bypass, format_advisory};
use hookah_harness::protocol::canonical_dir;

pub(crate) fn advisory(command: &str, cwd: Option<&Path>) -> Option<String> {
    let mut bypass = detect_code_write_bypass(command, cwd)?;
    let root = cwd
        .map(canonical_dir)
        .or_else(|| std::env::current_dir().ok());
    if !shell_guard_enabled(root.as_deref(), &Host::from_process()) {
        return None;
    }
    if root.as_deref() != cwd {
        bypass = detect_code_write_bypass(command, root.as_deref()).unwrap_or(bypass);
    }
    Some(format_advisory(&bypass))
}
