//! `ProjectLocator` over the real filesystem.
//!
//! Walks parent directories from the changed file and collects every recognized manifest. The
//! walk ends after the directory holding `.git` (inclusive), before `$HOME` (exclusive), or at
//! the filesystem root. A file that no longer exists is handled by starting at its nearest
//! existing ancestor directory.
//!
//! Post-MVP: cache results by manifest mtime so repeated hook calls skip the walk.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::ProjectLocator;
use hookah_domain::project::Manifest;

use crate::config::env::{self, Host, LOCAL_FILE, PROJECT_FILE};
use crate::ecosystems::cpp::compilation::database::canonical_key;

use super::manifest::manifests_in;

/// Locates manifests by walking up the real filesystem.
#[derive(Debug, Clone)]
pub struct FsLocator {
    home: Option<PathBuf>,
}

impl Default for FsLocator {
    fn default() -> Self {
        Self::new()
    }
}

impl FsLocator {
    /// A locator that stops at the home directory: `$HOME`, or `%USERPROFILE%` on Windows.
    pub fn new() -> Self {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        Self {
            home: std::env::var_os(var)
                .filter(|h| !h.is_empty())
                .map(PathBuf::from),
        }
    }

    /// A locator with an explicit home boundary (or none).
    pub fn with_home(home: Option<PathBuf>) -> Self {
        Self { home }
    }
}

impl ProjectLocator for FsLocator {
    fn manifests_above(&self, file: &Path) -> Result<Vec<Manifest>, PortError> {
        let file = std::path::absolute(file)
            .map_err(|e| PortError::new(format!("cannot resolve {}: {e}", file.display())))?;
        let mut found = Vec::new();
        let Some(start) = file.parent() else {
            return Ok(found);
        };
        for dir in start.ancestors() {
            // A deleted file may sit in a deleted directory: skip until one exists.
            if !dir.is_dir() {
                continue;
            }
            if self.home.as_deref() == Some(dir) {
                break;
            }
            found.extend(manifests_in(dir));
            if dir.join(".git").exists() {
                break;
            }
        }
        Ok(found)
    }

    fn nested_roots(&self, dir: &Path, max_depth: usize) -> Result<Vec<PathBuf>, PortError> {
        let dir = std::path::absolute(dir)
            .map_err(|e| PortError::new(format!("cannot resolve {}: {e}", dir.display())))?;
        let host = Host::from_process();
        let mut excluded = BTreeSet::new();
        record_configured_build_dir(&dir, &host, &mut excluded);
        let mut found = Vec::new();
        let mut level = vec![dir];
        for _ in 0..max_depth {
            let mut next = Vec::new();
            for parent in &level {
                for child in subdirectories(parent) {
                    if excluded.contains(&canonical_key(&child)) {
                        continue;
                    }
                    if child.join(PROJECT_FILE).is_file() || child.join(LOCAL_FILE).is_file() {
                        record_configured_build_dir(&child, &host, &mut excluded);
                    }
                    if !manifests_in(&child).is_empty() {
                        found.push(child.clone());
                    }
                    next.push(child);
                }
            }
            level = next;
        }
        Ok(found)
    }
}

fn record_configured_build_dir(root: &Path, host: &Host, excluded: &mut BTreeSet<PathBuf>) {
    let resolved = env::resolve(root, host);
    if let Some(build_dir) = resolved.cpp.config.build_dir {
        excluded.insert(canonical_key(&resolved.root.join(build_dir)));
    }
}

/// Directory names never searched for nested projects: dependencies, build output, caches.
const SKIPPED: [&str; 9] = [
    "node_modules",
    "target",
    "venv",
    "dist",
    "build",
    "__pycache__",
    "vendor",
    "CMakeFiles",
    "_deps",
];

/// The subdirectories of `dir` worth searching, sorted by name; hidden ones, `SKIPPED`, and
/// generated C++ build directories (`cmake-build-*`) are left out, and so are symlinks.
fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.')
                && !name.starts_with("cmake-build-")
                && !SKIPPED.contains(&name.as_ref())
        })
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn nested_roots_skip_build_dirs_configured_by_either_file() {
        let root = Fixture(std::env::temp_dir().join(format!(
            "hookah-locator-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        let shared = root.0.join("shared");
        let local = root.0.join("local");
        let shared_output = shared.join("generated");
        let local_output = local.join("generated");
        fs::create_dir_all(&shared_output).unwrap();
        fs::create_dir_all(&local_output).unwrap();
        let config = "[cpp]\nbuild_dir = 'generated'\n";
        fs::write(shared.join(PROJECT_FILE), config).unwrap();
        fs::write(local.join(LOCAL_FILE), config).unwrap();
        fs::write(
            shared_output.join("CMakeLists.txt"),
            "project(shared_output)",
        )
        .unwrap();
        fs::write(local_output.join("CMakeLists.txt"), "project(local_output)").unwrap();

        let found = FsLocator::with_home(None).nested_roots(&root.0, 2).unwrap();

        assert_eq!(found, [shared]);
    }
}
