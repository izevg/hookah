use std::path::{Component, Path, PathBuf};

use crate::ecosystems::output::normalize;

use super::super::has_windows_drive;

pub(super) fn canonical_key_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = dunce::canonicalize(path) {
        return canonical_key_from_canonical(canon);
    }
    let mut suffix: Vec<Component<'_>> = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(last) = cur.components().next_back() {
            suffix.push(last);
        }
        if let Ok(canon_parent) = dunce::canonicalize(parent) {
            let mut rebuilt = canon_parent;
            for comp in suffix.into_iter().rev() {
                rebuilt.push(comp.as_os_str());
            }
            let has_parent_dir = rebuilt
                .components()
                .any(|comp| matches!(comp, Component::ParentDir));
            return if has_parent_dir {
                canonical_key_from_canonical(rebuilt)
            } else {
                canonical_key_from_canonical(normalize(&rebuilt))
            };
        }
        cur = parent;
    }
    canonical_key(path)
}

pub(super) fn resolve_entry_directory(db_dir: &Path, dir_raw: &str) -> Option<PathBuf> {
    let joined = join_entry_path(db_dir, dir_raw);
    if let Ok(canon) = dunce::canonicalize(&joined) {
        return Some(canon);
    }
    // Never lexically collapse `..` when filesystem canonicalization fails, because a path ending
    // in `<root>/link/..` would silently point to the wrong directory instead of failing closed.
    if joined
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return None;
    }
    Some(normalize(&joined))
}

pub(super) fn is_absolute_entry_path(raw: &str) -> bool {
    Path::new(raw).is_absolute() || has_windows_drive(raw)
}

/// Joins `file` onto `directory` without lexically collapsing `..` segments across symlinks.
pub(crate) fn join_entry_path(directory: &Path, file: &str) -> PathBuf {
    let raw = Path::new(file);
    if is_absolute_entry_path(file) {
        raw.to_path_buf()
    } else {
        directory.join(raw)
    }
}

pub(crate) fn resolve_entry_file(directory: &Path, file: &str) -> PathBuf {
    let joined = join_entry_path(directory, file);
    if joined
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
        && let (Some(parent), Some(name)) = (joined.parent(), joined.file_name())
        && let Ok(canon_parent) = dunce::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    normalize(&joined)
}

/// Normalizes an already-canonicalized path into a lookup key (case-folded on Windows).
pub(crate) fn canonical_key_from_canonical(resolved: PathBuf) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(
            resolved
                .to_string_lossy()
                .replace('\\', "/")
                .to_ascii_lowercase(),
        )
    } else {
        resolved
    }
}

/// Normalizes a path into a canonical lookup key, resolving symlinks when the path exists.
pub(crate) fn canonical_key(path: &Path) -> PathBuf {
    let resolved = dunce::canonicalize(path).unwrap_or_else(|_| normalize(path));
    canonical_key_from_canonical(resolved)
}
