mod myers;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hookah_application::PortError;
use hookah_domain::session::LineRange;

use super::super::git::{git_command, git_stdout, path_from_git};
use super::super::hunk::parse_hunks;
use super::contents::Blob;
use super::scratch::Scratch;

const DIFF_BASE_FLAGS: &[&str] = &[
    "-c",
    "core.bigFileThreshold=512m",
    "diff",
    "--no-ext-diff",
    "--no-textconv",
];
const PATCH_COMMON_FLAGS: &[&str] = &[
    "--text",
    "--no-color",
    "--output-indicator-new=+",
    "--output-indicator-old=-",
    "--output-indicator-context= ",
    "--inter-hunk-context=0",
    "-U0",
];

pub(super) struct Side {
    pub path: PathBuf,
    pub blob: Blob,
}

pub(super) struct Change {
    pub before: Option<Side>,
    pub after: Option<Side>,
}

#[derive(Clone, Copy)]
pub(super) enum IndexAccess<'a> {
    Committed,
    Copied(&'a Path),
    ReadOnly,
}

pub(super) struct Diff<'a> {
    pub root: &'a Path,
    pub merge_base: &'a str,
    pub head: Option<&'a str>,
    pub index: IndexAccess<'a>,
}

impl Diff<'_> {
    pub fn git(&self, args: &[&str]) -> Result<Vec<u8>, PortError> {
        let mut command = git_command(self.root);
        match self.index {
            IndexAccess::Committed => {}
            IndexAccess::Copied(index) => {
                command.env("GIT_INDEX_FILE", index).args([
                    "-c",
                    "diff.autoRefreshIndex=true",
                    "-c",
                    "core.splitIndex=false",
                ]);
            }
            IndexAccess::ReadOnly => {
                command.env("GIT_OPTIONAL_LOCKS", "0").args([
                    "--no-optional-locks",
                    "-c",
                    "diff.autoRefreshIndex=false",
                    "-c",
                    "core.fsmonitor=false",
                ]);
            }
        }
        git_stdout(command.args(args).output(), args)
    }

    pub fn list_changes(&self) -> Result<Vec<Change>, PortError> {
        let bytes = self
            .raw_diff("--find-renames")
            .or_else(|_| self.raw_diff("--no-renames"))?;
        let changes = read_changes(&bytes)?;
        if matches!(self.index, IndexAccess::ReadOnly) {
            Ok(self.drop_unchanged_working_files(changes))
        } else {
            Ok(changes)
        }
    }

    fn drop_unchanged_working_files(&self, changes: Vec<Change>) -> Vec<Change> {
        let mut regular = Vec::new();
        let mut symlinks = Vec::new();
        for (idx, change) in changes.iter().enumerate() {
            match stat_only_candidate(change) {
                Some((StatCandidateKind::Regular, path, oid)) => regular.push((idx, path, oid)),
                Some((StatCandidateKind::Symlink, path, oid)) => symlinks.push((idx, path, oid)),
                None => {}
            }
        }
        let mut unchanged = self.unchanged_regular_indices(&regular);
        for (idx, path, before_oid) in symlinks {
            if self.is_unchanged_symlink(path, before_oid) {
                unchanged.insert(idx);
            }
        }
        if unchanged.is_empty() {
            return changes;
        }
        changes
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| !unchanged.contains(idx))
            .map(|(_, change)| change)
            .collect()
    }

    fn hash_working_files(&self, paths: &[&Path]) -> Option<Vec<String>> {
        let output = git_command(self.root)
            .args(["--no-optional-locks", "hash-object", "--"])
            .args(paths)
            .output()
            .ok()?;
        output.status.success().then(|| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_owned)
                .collect()
        })
    }

    fn unchanged_regular_indices(&self, candidates: &[(usize, &Path, &str)]) -> BTreeSet<usize> {
        let mut unchanged = BTreeSet::new();
        for chunk in candidates.chunks(64) {
            let paths: Vec<&Path> = chunk.iter().map(|(_, path, _)| *path).collect();
            let Some(hashes) = self.hash_working_files(&paths) else {
                continue;
            };
            if hashes.len() != chunk.len() {
                continue;
            }
            for ((idx, _, before_oid), worktree_oid) in chunk.iter().zip(hashes) {
                if worktree_oid == *before_oid {
                    unchanged.insert(*idx);
                }
            }
        }
        unchanged
    }

    fn is_unchanged_symlink(&self, path: &Path, before_oid: &str) -> bool {
        let full = self.root.join(path);
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            return false;
        };
        if !meta.file_type().is_symlink() {
            return false;
        }
        let Ok(target) = std::fs::read_link(&full) else {
            return false;
        };
        let Ok(stored) = self.git(&["cat-file", "blob", before_oid]) else {
            return false;
        };
        link_target_bytes(&target).as_ref() == stored.as_slice()
    }

    pub fn unchanged_recreated_paths(&self, candidates: &[&Side]) -> BTreeSet<PathBuf> {
        let mut unchanged = BTreeSet::new();
        let mut regular = Vec::new();
        for old in candidates {
            match old.blob.mode.as_str() {
                "120000" if self.is_unchanged_symlink(&old.path, &old.blob.oid) => {
                    unchanged.insert(old.path.clone());
                }
                "100644" | "100755" => regular.push(*old),
                _ => {}
            }
        }
        if regular.is_empty() {
            return unchanged;
        }
        let filemode = self.filemode_enabled();
        let to_hash: Vec<_> = regular
            .iter()
            .enumerate()
            .filter_map(|(idx, old)| {
                let meta = std::fs::symlink_metadata(self.root.join(&old.path)).ok()?;
                (meta.file_type().is_file()
                    && effective_regular_mode(&meta, filemode) == old.blob.mode)
                    .then_some((idx, old.path.as_path(), old.blob.oid.as_str()))
            })
            .collect();
        unchanged.extend(
            self.unchanged_regular_indices(&to_hash)
                .into_iter()
                .map(|idx| regular[idx].path.clone()),
        );
        unchanged
    }

    fn filemode_enabled(&self) -> bool {
        #[cfg(unix)]
        match self.git(&["config", "--bool", "--get", "core.filemode"]) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).trim() == "true",
            Err(_) => true,
        }
        #[cfg(not(unix))]
        false
    }

    fn raw_diff(&self, renames: &str) -> Result<Vec<u8>, PortError> {
        self.diff(&["--raw", "-z", "--no-abbrev", renames], ["."])
    }

    pub fn read_lines(
        &self,
        paths: &BTreeSet<String>,
    ) -> Result<BTreeMap<PathBuf, Vec<LineRange>>, PortError> {
        if paths.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut options = vec![
            "--patch",
            "--find-renames",
            "--submodule=short",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ];
        options.extend(PATCH_COMMON_FLAGS);
        let patch = self.diff(&options, paths.iter().map(String::as_str))?;
        Ok(changed_lines(&patch))
    }

    fn diff<'a>(
        &'a self,
        options: &[&'a str],
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<u8>, PortError> {
        let mut args = Vec::from(DIFF_BASE_FLAGS);
        args.extend(["--relative", "--ignore-submodules=none"]);
        args.extend(options);
        args.push(self.merge_base);
        args.extend(self.head);
        args.push("--");
        args.extend(paths);
        self.git(&args)
    }
}

pub(super) fn recreated_lines(
    root: &Path,
    before: &str,
    after: &str,
) -> Result<Vec<LineRange>, PortError> {
    let Some(scratch) = Scratch::try_new(root)? else {
        return myers::diff_lines_in_memory(before, after);
    };
    let result = (|| {
        let old = scratch.path().join("before");
        let new = scratch.path().join("after");
        std::fs::write(&old, before)?;
        std::fs::write(&new, after)?;
        git_command(root)
            .args(DIFF_BASE_FLAGS)
            .arg("--no-index")
            .args(PATCH_COMMON_FLAGS)
            .arg("--")
            .args([old, new])
            .output()
    })();
    match result {
        Ok(output) if matches!(output.status.code(), Some(0 | 1)) && output.stderr.is_empty() => {
            Ok(parse_hunks(&String::from_utf8_lossy(&output.stdout)))
        }
        _ => Err(PortError::new("Cannot diff recreated source")),
    }
}

#[derive(Clone, Copy)]
enum StatCandidateKind {
    Regular,
    Symlink,
}

fn stat_only_candidate(change: &Change) -> Option<(StatCandidateKind, &Path, &str)> {
    let before = change.before.as_ref()?;
    let after = change.after.as_ref()?;
    if before.path != after.path || before.blob.mode != after.blob.mode {
        return None;
    }
    let unhashed_worktree =
        !after.blob.oid.is_empty() && after.blob.oid.bytes().all(|byte| byte == b'0');
    if !unhashed_worktree {
        return None;
    }
    let kind = match before.blob.mode.as_str() {
        "100644" | "100755" => StatCandidateKind::Regular,
        "120000" => StatCandidateKind::Symlink,
        _ => return None,
    };
    Some((kind, after.path.as_path(), before.blob.oid.as_str()))
}

fn effective_regular_mode(meta: &std::fs::Metadata, filemode: bool) -> &'static str {
    #[cfg(unix)]
    if filemode && (std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100) != 0 {
        return "100755";
    }
    let _ = (meta, filemode);
    "100644"
}

#[cfg(unix)]
fn link_target_bytes(target: &Path) -> std::borrow::Cow<'_, [u8]> {
    use std::os::unix::ffi::OsStrExt;
    std::borrow::Cow::Borrowed(target.as_os_str().as_bytes())
}

#[cfg(not(unix))]
fn link_target_bytes(target: &Path) -> std::borrow::Cow<'_, [u8]> {
    std::borrow::Cow::Owned(target.to_string_lossy().into_owned().into_bytes())
}

fn read_changes(raw: &[u8]) -> Result<Vec<Change>, PortError> {
    let mut fields = raw
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    let mut changes = Vec::new();
    while let Some(header) = fields.next() {
        let header = std::str::from_utf8(header).map_err(|_| invalid_diff())?;
        let mut fields_header = header
            .strip_prefix(':')
            .ok_or_else(invalid_diff)?
            .split_whitespace();
        let before_mode = fields_header.next().ok_or_else(invalid_diff)?;
        let after_mode = fields_header.next().ok_or_else(invalid_diff)?;
        let before_id = fields_header.next().ok_or_else(invalid_diff)?;
        let after_id = fields_header.next().ok_or_else(invalid_diff)?;
        let status = fields_header.next().ok_or_else(invalid_diff)?;
        let old = path_from_git(fields.next().ok_or_else(invalid_diff)?);
        let new = if status.starts_with('R') || status.starts_with('C') {
            path_from_git(fields.next().ok_or_else(invalid_diff)?)
        } else {
            old.clone()
        };
        changes.push(Change {
            before: side(old, before_mode, before_id),
            after: side(new, after_mode, after_id),
        });
    }
    Ok(changes)
}

fn invalid_diff() -> PortError {
    PortError::new("Unexpected Git branch diff output")
}

fn side(path: PathBuf, mode: &str, oid: &str) -> Option<Side> {
    (mode != "000000").then(|| Side {
        path,
        blob: Blob {
            mode: mode.into(),
            oid: oid.into(),
        },
    })
}

fn changed_lines(patch: &[u8]) -> BTreeMap<PathBuf, Vec<LineRange>> {
    let mut ranges = BTreeMap::<_, Vec<_>>::new();
    let mut path = None;
    let mut in_header = false;
    for line in patch.split(|byte| *byte == b'\n') {
        if line.starts_with(b"diff --git ") {
            path = None;
            in_header = true;
        } else if let Some(name) = line.strip_prefix(b"+++ ").filter(|_| in_header) {
            path = target_path(name);
        } else if line.starts_with(b"@@ ") {
            in_header = false;
            if let Some(path) = &path {
                let found = parse_hunks(&String::from_utf8_lossy(line));
                if !found.is_empty() {
                    ranges.entry(path.clone()).or_default().extend(found);
                }
            }
        }
    }
    ranges
}

fn target_path(name: &[u8]) -> Option<PathBuf> {
    let name = name.strip_suffix(b"\t").unwrap_or(name);
    if let Some(quoted) = name.strip_prefix(b"\"") {
        let decoded = unquote(quoted.strip_suffix(b"\"")?)?;
        Some(path_from_git(decoded.strip_prefix(b"b/")?))
    } else {
        Some(path_from_git(name.strip_prefix(b"b/")?))
    }
}

fn unquote(quoted: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(quoted.len());
    let mut bytes = quoted.iter().copied();
    while let Some(byte) = bytes.next() {
        output.push(if byte == b'\\' {
            unescape(&mut bytes)?
        } else {
            byte
        });
    }
    Some(output)
}

fn unescape(bytes: &mut impl Iterator<Item = u8>) -> Option<u8> {
    let first = bytes.next()?;
    if (b'0'..=b'3').contains(&first) {
        return Some(octal(first)? * 64 + octal(bytes.next()?)? * 8 + octal(bytes.next()?)?);
    }
    let escapes = b"abtnvfr\\\"";
    let decoded = b"\x07\x08\t\n\x0b\x0c\r\\\"";
    escapes
        .iter()
        .position(|byte| *byte == first)
        .map(|index| decoded[index])
}

fn octal(byte: u8) -> Option<u8> {
    (b'0'..=b'7').contains(&byte).then(|| byte - b'0')
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn quoted_git_targets_decode_quotes_backslashes_tabs_and_octal_utf8() {
        let patch = br#"diff --git a/file b/file
--- a/file
+++ "b/quote\"backslash\\tab\tcaf\303\251.rs"
@@ -1 +2,2 @@
-old
+new
+another
"#;

        let paths = changed_lines(patch);

        assert_eq!(
            paths,
            BTreeMap::from([(
                PathBuf::from("quote\"backslash\\tab\tcaf\u{e9}.rs"),
                vec![LineRange::new(2, 3).unwrap()],
            )])
        );
    }
}
