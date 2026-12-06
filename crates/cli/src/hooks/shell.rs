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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn advisory_relativizes_targets_against_the_canonical_root() {
        use std::os::unix::fs::symlink;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "hookah-shell-advisory-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let real = base.join("real");
        let link = base.join("link");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join(".hookah.toml"), "[shell_guard]\nenabled = true\n").unwrap();
        symlink(&real, &link).unwrap();

        let canonical = canonical_dir(&real);
        let command = format!("echo x > {}", canonical.join("src/demo.rs").display());
        let message = advisory(&command, Some(&link)).unwrap();
        assert!(message.contains("src/demo.rs"), "{message}");
        assert!(
            !message.contains(&canonical.display().to_string()),
            "{message}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
