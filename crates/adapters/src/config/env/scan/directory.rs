//! Recognize workspace roots and prune generated directories by their contents.
use super::super::{Host, LOCAL_FILE, PROJECT_FILE, resolve};
use super::{ScanItem, Unpruned};
use std::fs::{DirEntry, FileType};
use std::path::{Path, PathBuf};

/// Standard Cache Directory Tagging header (<https://bford.info/cachedir/>), written by Cargo
/// (`target/CACHEDIR.TAG`), pytest, mypy, ruff, and similar build/cache tools.
const CACHEDIR_TAG_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

fn is_valid_cachedir_tag(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; CACHEDIR_TAG_SIGNATURE.len()];
    file.read_exact(&mut buf).is_ok() && buf == *CACHEDIR_TAG_SIGNATURE
}

pub(in crate::config::env) fn same_path_entry(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!(
            (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)),
            (Ok(ma), Ok(mb)) if ma.dev() == mb.dev() && ma.ino() == mb.ino()
        )
    }
    #[cfg(not(unix))]
    {
        let _ = a;
        std::fs::symlink_metadata(b).is_ok()
    }
}

fn entry_matches_name(
    parent: &Path,
    entry: &std::fs::DirEntry,
    name: &str,
    canonical: &str,
    windows: bool,
) -> bool {
    if name == canonical {
        return true;
    }
    name.eq_ignore_ascii_case(canonical)
        && (windows || same_path_entry(&entry.path(), &parent.join(canonical)))
}

fn dir_matches_name(dir: &Path, canonical: &str, windows: bool) -> bool {
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name == canonical {
        return true;
    }
    name.eq_ignore_ascii_case(canonical)
        && (windows
            || dir
                .parent()
                .is_some_and(|parent| same_path_entry(dir, &parent.join(canonical))))
}

#[derive(Clone, Copy)]
enum DirKind {
    Other,
    NodeModules,
    Hg,
    Svn,
}

impl DirKind {
    fn of(dir: &Path, windows: bool) -> Self {
        if dir_matches_name(dir, "node_modules", windows) {
            Self::NodeModules
        } else if dir_matches_name(dir, ".hg", windows) {
            Self::Hg
        } else if dir_matches_name(dir, ".svn", windows) {
            Self::Svn
        } else {
            Self::Other
        }
    }

    fn markers(self, kind: FileType) -> &'static [&'static str] {
        match (self, kind.is_file(), kind.is_dir()) {
            (Self::NodeModules, true, _) => {
                &[".package-lock.json", ".modules.yaml", ".yarn-integrity"]
            }
            (Self::NodeModules, _, true) => &[".bin", ".pnpm", ".cache"],
            (Self::Hg, true, _) => &["requires", "dirstate"],
            (Self::Hg, _, true) => &["store"],
            (Self::Svn, true, _) => &["wc.db", "entries"],
            _ => &[],
        }
    }
}

fn is_generated_or_vcs_marker(
    dir: &Path,
    entry: &std::fs::DirEntry,
    name_str: &str,
    kind: std::fs::FileType,
    dir_kind: DirKind,
    windows: bool,
) -> bool {
    // Per https://bford.info/cachedir/, a cache tag must be a regular file (never a symlink).
    if kind.is_file()
        && entry_matches_name(dir, entry, name_str, "CACHEDIR.TAG", windows)
        && is_valid_cachedir_tag(&entry.path())
    {
        return true;
    }
    if kind.is_file() && entry_matches_name(dir, entry, name_str, "pyvenv.cfg", windows) {
        return true;
    }

    dir_kind
        .markers(kind)
        .iter()
        .any(|marker| entry_matches_name(dir, entry, name_str, marker, windows))
}

fn root_marker(dir: &Path, entry: &DirEntry, name: &str, kind: FileType) -> bool {
    // Root markers must resolve at their canonical spelling on the actual filesystem.
    if entry_matches_name(dir, entry, name, ".git", false) {
        return !kind.is_symlink() || dir.join(".git").exists();
    }
    if matches!(name, PROJECT_FILE | LOCAL_FILE) {
        return kind.is_file() || (kind.is_symlink() && entry.path().is_file());
    }
    let Some(marker) = [PROJECT_FILE, LOCAL_FILE]
        .into_iter()
        .find(|m| name.eq_ignore_ascii_case(m))
    else {
        return false;
    };
    let canonical = dir.join(marker);
    same_path_entry(&entry.path(), &canonical) && canonical.is_file()
}

#[derive(Default)]
struct Directory {
    children: Vec<PathBuf>,
    marks_root: bool,
    generated_or_vcs: bool,
}

impl Directory {
    fn read(item: &ScanItem, windows: bool) -> Option<Self> {
        let entries = std::fs::read_dir(&item.dir).ok()?;
        let dir_kind = if item.nested {
            DirKind::of(&item.dir, windows)
        } else {
            DirKind::Other
        };
        let mut contents = Self::default();
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with('.') && root_marker(&item.dir, &entry, name, kind) {
                    contents.marks_root = true;
                    continue;
                }
                if item.nested && !contents.generated_or_vcs {
                    contents.generated_or_vcs = is_generated_or_vcs_marker(
                        &item.dir, &entry, name, kind, dir_kind, windows,
                    );
                }
            }
            if kind.is_dir() {
                contents.children.push(entry.path());
            }
        }
        Some(contents)
    }
}

/// Scans one directory, returning `true` when an effective model restriction is found and pushing
/// child directories onto `out_queue` / `out_deferred`.
pub(in crate::config::env) fn scan_one_dir(
    item: ScanItem,
    unpruned: &Unpruned,
    home: Option<&str>,
    host: &Host,
    out_queue: &mut Vec<ScanItem>,
    out_deferred: &mut Vec<ScanItem>,
) -> bool {
    let Some(Directory {
        children,
        marks_root,
        generated_or_vcs,
    }) = Directory::read(&item, host.windows)
    else {
        return false;
    };
    if restricted(&item, marks_root, unpruned, home, host) {
        return true;
    }
    let ScanItem {
        root_idx,
        check_unmarked,
        rule_only,
        ..
    } = item;
    let child_check = check_unmarked && !marks_root;
    // Directories verified as caches (`CACHEDIR.TAG`), virtualenvs (`pyvenv.cfg`),
    // package-manager `node_modules`, or `.hg`/`.svn` internals (without their own `.git`
    // or `.hookah*.toml` root marker) are pruned unless a `[[project]]` rule can match
    // below them, in which case they are only probed in `rule_only` mode.
    let pruned = generated_or_vcs && !marks_root;
    for sub in children {
        let child = ScanItem {
            root_idx,
            dir: sub,
            nested: true,
            check_unmarked: child_check,
            rule_only: pruned || rule_only,
        };
        if !pruned || unpruned.allows_static(&child.dir, host.windows) {
            out_queue.push(child);
        } else if unpruned.has_dynamic() {
            out_deferred.push(child);
        }
    }
    false
}

fn restricted(
    item: &ScanItem,
    marks_root: bool,
    unpruned: &Unpruned,
    home: Option<&str>,
    host: &Host,
) -> bool {
    if item.nested
        && (marks_root || (item.check_unmarked && unpruned.matches_unmarked(&item.dir, home, host)))
    {
        let env = resolve(&item.dir, host);
        if !env.models.filter.is_all()
            && (!item.rule_only || unpruned.matches_rule_source(env.models.source.as_deref()))
        {
            return true;
        }
    }

    false
}
