//! Path ranking, excerpt filtering, and platform-aware path resolution for Clang diagnostics.

use std::cmp::Ordering;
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
    if is_diagnostic_file(&abs_diag) {
        return CandidateRank::ExistingFile;
    }
    CandidateRank::Unverified
}

pub(super) fn raw_path_exists_on_disk(project_root: &Path, cwd: &Path, raw_path: &str) -> bool {
    let abs_diag = absolute_diag_path(project_root, cwd, raw_path);
    is_diagnostic_file(&abs_diag)
}

fn is_diagnostic_file(path: &Path) -> bool {
    if path.is_file() {
        return true;
    }
    dunce::canonicalize(path).is_ok_and(|canon| canon.is_file())
}

pub(super) fn prefers_candidate(
    cand: (CandidateRank, bool, usize),
    best: (CandidateRank, bool, usize),
) -> bool {
    match cand.0.cmp(&best.0) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => {
            cand.0 >= CandidateRank::ExistingFile && cand.1 && (!best.1 || cand.2 > best.2)
        }
    }
}

pub(super) fn is_suspicious_excerpt_prefix(raw_path: &str) -> bool {
    raw_path.starts_with(char::is_whitespace)
        || raw_path.starts_with(['^', '~'])
        || raw_path.contains('|')
        || raw_path.starts_with("In file included from ")
        || raw_path.starts_with("In member function ")
        || raw_path.starts_with("In function ")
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::ecosystems::testing::abs;

    #[test]
    fn ranks_paths_by_exact_alias_then_file_existence() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let aliases = [(canonical_key(&root.join("src/lib.rs")), "mapped.rs".into())];

        let declared = candidate_path_rank(root, root, "src/lib.rs", &aliases);
        let file = candidate_path_rank(root, root, "Cargo.toml", &aliases);
        let missing = candidate_path_rank(root, root, "missing.cpp", &aliases);
        let directory = raw_path_exists_on_disk(root, root, "src");

        assert_eq!(declared, CandidateRank::KnownTarget);
        assert_eq!(file, CandidateRank::ExistingFile);
        assert_eq!(missing, CandidateRank::Unverified);
        assert!(!directory);
    }

    #[test]
    fn candidate_ranking_breaks_ties_only_in_favor_of_verified_column_locations() {
        use CandidateRank::{ExistingFile, KnownTarget, Unverified};

        let decisions = [
            ((KnownTarget, false, 3), (ExistingFile, true, 8)),
            ((ExistingFile, true, 3), (ExistingFile, false, 8)),
            ((ExistingFile, true, 9), (ExistingFile, true, 8)),
            ((ExistingFile, true, 8), (ExistingFile, true, 8)),
            ((ExistingFile, false, 9), (ExistingFile, false, 8)),
            ((Unverified, true, 9), (Unverified, false, 8)),
        ]
        .map(|(candidate, best)| prefers_candidate(candidate, best));

        assert_eq!(decisions, [true, true, true, false, false, false]);
    }

    #[test]
    fn recognizes_clang_excerpt_prefixes_in_unverified_paths() {
        let suspicious = [
            " indented.cpp",
            "^",
            "a|b",
            "In file included from item",
            "In member function f",
            "In function f",
            "main.cpp",
        ]
        .map(is_suspicious_excerpt_prefix);

        assert_eq!(suspicious, [true, true, true, true, true, true, false]);
    }

    #[test]
    fn resolves_existing_aliases_before_using_working_directory() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let cwd = root.join("src");
        let aliases = [(
            canonical_key(&root.join("src/lib.rs")),
            PathBuf::from("mapped.rs"),
        )];

        let mapped = resolve_diag_path(root, &cwd, "lib.rs", &aliases);
        let unmapped = resolve_diag_path(root, &cwd, "missing.cpp", &aliases);
        let absolute = absolute_diag_path(root, Path::new(""), "Cargo.toml");

        assert_eq!(mapped, Path::new("mapped.rs"));
        assert_eq!(unmapped, Path::new("src/missing.cpp"));
        assert_eq!(absolute, root.join("Cargo.toml"));
    }

    #[test]
    fn canonicalizes_existing_parent_traversal_only() {
        let root = dunce::canonicalize(env!("CARGO_MANIFEST_DIR")).unwrap();
        let cwd = root.join("src");
        let parent_path = "../Cargo.toml";
        let plain_path = "lib.rs";

        let traversed = resolve_parent_traversal(&root, &cwd, parent_path, Path::new(parent_path));
        let plain = resolve_parent_traversal(&root, &cwd, plain_path, Path::new(plain_path));

        assert_eq!(traversed.as_deref(), Some(Path::new("Cargo.toml")));
        assert_eq!(plain, None);
    }

    #[test]
    fn path_resolution_handles_relative_working_directories_and_foreign_drive_roots() {
        let native = abs("/ws/project");
        let drive = Path::new("C:/project");
        let relative = Path::new("project");

        let paths = [
            resolve_diag_path(&native, Path::new("src"), "file.cpp", &[]),
            resolve_diag_path(relative, relative, "file.cpp", &[]),
            resolve_diag_path(drive, Path::new("src"), "file.cpp", &[]),
            resolve_diag_path(drive, Path::new("C:/project/src"), "file.cpp", &[]),
        ];

        assert_eq!(
            paths,
            ["src/file.cpp", "file.cpp", "src/file.cpp", "src/file.cpp"].map(PathBuf::from)
        );
    }

    #[cfg(unix)]
    #[test]
    fn windows_path_normalization_does_not_change_a_native_relative_backslash() {
        let raw = r"src\file.cpp";
        let resolved = resolve_diag_path(Path::new("C:/project"), Path::new(""), raw, &[]);

        assert_eq!(resolved, Path::new(raw));
    }
}
