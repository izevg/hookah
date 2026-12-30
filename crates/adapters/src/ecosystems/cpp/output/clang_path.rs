//! Path ranking, excerpt filtering, and platform-aware path resolution for Clang diagnostics.

use std::path::{Path, PathBuf};

use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::output::{normalize, relative};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CandidateRank {
    Unverified = 0,
    ExistingFile = 1,
    KnownTarget = 2,
}

pub(super) fn candidate_path_rank(
    project_root: &Path,
    cwd: &Path,
    raw_path: &str,
    aliases: &[(PathBuf, PathBuf)],
) -> CandidateRank {
    let abs_diag = absolute_diag_path(project_root, cwd, raw_path);
    let key = canonical_key(&abs_diag);
    if aliases.iter().any(|(alias_key, _)| *alias_key == key) {
        return CandidateRank::KnownTarget;
    }
    if abs_diag.is_file() || dunce::canonicalize(&abs_diag).is_ok_and(|canon| canon.is_file()) {
        return CandidateRank::ExistingFile;
    }
    CandidateRank::Unverified
}

pub(super) fn raw_path_exists_on_disk(project_root: &Path, cwd: &Path, raw_path: &str) -> bool {
    let abs_diag = absolute_diag_path(project_root, cwd, raw_path);
    abs_diag.is_file() || dunce::canonicalize(&abs_diag).is_ok_and(|canon| canon.is_file())
}

pub(super) fn prefers_candidate(
    cand: (CandidateRank, bool, usize),
    best: (CandidateRank, bool, usize),
) -> bool {
    if cand.0 != best.0 {
        return cand.0 > best.0;
    }
    cand.0 >= CandidateRank::ExistingFile && cand.1 && (!best.1 || cand.2 > best.2)
}

pub(super) fn is_suspicious_excerpt_prefix(raw_path: &str) -> bool {
    raw_path.starts_with(char::is_whitespace)
        || raw_path.starts_with(['^', '~'])
        || raw_path.contains('|')
        || raw_path.starts_with("In file included from ")
        || raw_path.starts_with("In member function ")
        || raw_path.starts_with("In function ")
}

pub(super) fn is_non_diagnostic_line(line: &str) -> bool {
    if line.is_empty() {
        return true;
    }
    let trimmed = line.trim_start();
    if trimmed.is_empty()
        || trimmed.starts_with(['|', '^', '~'])
        || line.starts_with("In file included from ")
        || line.starts_with("In member function ")
        || line.starts_with("In function ")
    {
        return true;
    }
    is_numbered_gutter(trimmed)
}

fn is_numbered_gutter(line: &str) -> bool {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && line[digits..].trim_start().starts_with('|')
}

pub(super) fn resolve_diag_path(
    project_root: &Path,
    cwd: &Path,
    raw_file: &str,
    canonical_aliases: &[(PathBuf, PathBuf)],
) -> PathBuf {
    if let Some(mapped) = lookup_canonical_alias(project_root, cwd, raw_file, canonical_aliases) {
        return mapped;
    }
    let root_text = project_root.to_string_lossy();
    if is_windows_drive_path(raw_file) && is_windows_drive_path(&root_text) {
        return relative_windows_paths(&root_text, raw_file);
    }
    let path = Path::new(raw_file);
    if path.is_absolute() {
        return relative(project_root, raw_file);
    }
    if let Some(canon_rel) = resolve_parent_traversal(project_root, cwd, raw_file, path) {
        return canon_rel;
    }
    let joined = if !cwd.as_os_str().is_empty() && cwd != project_root {
        normalize(&cwd.join(path))
    } else {
        normalize(path)
    };
    let joined_text = joined.to_string_lossy();
    if is_windows_drive_path(&joined_text) && is_windows_drive_path(&root_text) {
        return relative_windows_paths(&root_text, &joined_text);
    }
    relative(project_root, &joined_text)
}

fn lookup_canonical_alias(
    project_root: &Path,
    cwd: &Path,
    raw_file: &str,
    canonical_aliases: &[(PathBuf, PathBuf)],
) -> Option<PathBuf> {
    if canonical_aliases.is_empty() {
        return None;
    }
    let abs_diag = absolute_diag_path(project_root, cwd, raw_file);
    dunce::canonicalize(&abs_diag).ok()?;
    let key = canonical_key(&abs_diag);
    canonical_aliases
        .iter()
        .find(|(alias_key, _)| *alias_key == key)
        .map(|(_, mapped_rel)| mapped_rel.clone())
}

fn resolve_parent_traversal(
    project_root: &Path,
    cwd: &Path,
    raw_file: &str,
    path: &Path,
) -> Option<PathBuf> {
    let has_parent = path
        .components()
        .any(|comp| matches!(comp, std::path::Component::ParentDir));
    if !has_parent {
        return None;
    }
    let abs_diag = absolute_diag_path(project_root, cwd, raw_file);
    let canon = dunce::canonicalize(&abs_diag).ok()?;
    Some(relative(project_root, &canon.to_string_lossy()))
}

pub(super) fn absolute_diag_path(project_root: &Path, cwd: &Path, raw_file: &str) -> PathBuf {
    let path = Path::new(raw_file);
    if path.is_absolute() {
        path.to_path_buf()
    } else if !cwd.as_os_str().is_empty() {
        cwd.join(path)
    } else {
        project_root.join(path)
    }
}

pub(super) fn is_windows_drive_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

pub(super) fn relative_windows_paths(root: &str, file: &str) -> PathBuf {
    let norm_root = root.replace('\\', "/");
    let norm_root = norm_root.trim_end_matches('/');
    let norm_file = file.replace('\\', "/");
    let root_lower = norm_root.to_ascii_lowercase();
    let file_lower = norm_file.to_ascii_lowercase();
    if let Some(rest) = file_lower.strip_prefix(&root_lower)
        && rest.starts_with('/')
    {
        return normalize(Path::new(&norm_file[norm_root.len() + 1..]));
    }
    normalize(Path::new(&norm_file))
}
