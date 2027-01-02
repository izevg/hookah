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
        Ok(output) => parse_recreated_output(&output),
        Err(_) => Err(PortError::new("Cannot diff recreated source")),
    }
}

fn parse_recreated_output(output: &std::process::Output) -> Result<Vec<LineRange>, PortError> {
    if matches!(output.status.code(), Some(0 | 1)) && output.stderr.is_empty() {
        Ok(parse_hunks(&String::from_utf8_lossy(&output.stdout)))
    } else {
        Err(PortError::new("Cannot diff recreated source"))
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
    if after.blob.oid.is_empty() || !after.blob.oid.bytes().all(|byte| byte == b'0') {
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

fn link_target_bytes(target: &Path) -> std::borrow::Cow<'_, [u8]> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::borrow::Cow::Borrowed(target.as_os_str().as_bytes())
    }
    #[cfg(not(unix))]
    {
        std::borrow::Cow::Owned(target.to_string_lossy().into_owned().into_bytes())
    }
}

fn read_changes(raw: &[u8]) -> Result<Vec<Change>, PortError> {
    let mut fields = raw
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    let mut changes = Vec::new();
    while let Some(header) = fields.next() {
        let mut header = std::str::from_utf8(header)
            .ok()
            .and_then(|header| header.strip_prefix(':'))
            .ok_or_else(invalid_diff)?
            .split_whitespace();
        let mut next = || header.next().ok_or_else(invalid_diff);
        let (before_mode, after_mode, before_id, after_id, status) =
            (next()?, next()?, next()?, next()?, next()?);
        let old = path_from_git(fields.next().ok_or_else(invalid_diff)?);
        let new = if status.starts_with(['R', 'C']) {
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
    let mut bytes = quoted.iter().copied();
    std::iter::from_fn(|| {
        bytes.next().map(|byte| match byte {
            b'\\' => unescape(&mut bytes),
            byte => Some(byte),
        })
    })
    .collect()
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
        .zip(decoded)
        .find_map(|(&code, &byte)| (code == first).then_some(byte))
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

    #[test]
    fn raw_diff_rejects_invalid_headers_and_truncated_path_fields() {
        let malformed: &[&[u8]] = &[
            b"\xff\0file.rs\0",
            b"100644 100644 aaaa bbbb M\0file.rs\0",
            b":100644 100644 aaaa bbbb\0file.rs\0",
            b":100644 100644 aaaa bbbb M\0",
            b":100644 100644 aaaa bbbb R100\0old.rs\0",
        ];

        let errors: Vec<_> = malformed
            .iter()
            .map(|raw| read_changes(raw).err().map(|error| error.to_string()))
            .collect();

        assert_eq!(
            errors,
            vec![Some("Unexpected Git branch diff output".to_string()); 5]
        );
    }

    #[test]
    fn stat_only_candidate_read_changes_and_link_target_cover_all_variants() {
        let make = |bp: &str, bm: &str, bo: &str, ap: &str, am: &str, ao: &str| Change {
            before: side(PathBuf::from(bp), bm, bo),
            after: side(PathBuf::from(ap), am, ao),
        };
        let z = "0000000000000000000000000000000000000000";
        let real = "1111111111111111111111111111111111111111";

        assert!(matches!(
            stat_only_candidate(&make("a.rs", "100644", real, "a.rs", "100644", z)),
            Some((StatCandidateKind::Regular, p, oid)) if p == Path::new("a.rs") && oid == real
        ));
        assert!(matches!(
            stat_only_candidate(&make("x.sh", "100755", real, "x.sh", "100755", z)),
            Some((StatCandidateKind::Regular, _, _))
        ));
        assert!(matches!(
            stat_only_candidate(&make("l", "120000", real, "l", "120000", z)),
            Some((StatCandidateKind::Symlink, _, _))
        ));
        assert!(stat_only_candidate(&make("s", "160000", real, "s", "160000", z)).is_none());
        assert!(stat_only_candidate(&make("a.rs", "100644", real, "b.rs", "100644", z)).is_none());
        assert!(stat_only_candidate(&make("a.rs", "100644", real, "a.rs", "100755", z)).is_none());
        assert!(
            stat_only_candidate(&make("a.rs", "100644", real, "a.rs", "100644", real)).is_none()
        );
        assert!(stat_only_candidate(&make("a.rs", "100644", real, "a.rs", "100644", "")).is_none());

        assert_eq!(
            link_target_bytes(Path::new("dir/target.rs")).as_ref(),
            b"dir/target.rs"
        );

        // read_changes handles M, R100, and C100 records.
        let raw = b":100644 100644 aaaa bbbb M\0m.rs\0:100644 100644 aaaa bbbb R100\0old.rs\0new.rs\0:100644 100644 aaaa bbbb C100\0src.rs\0dst.rs\0";
        let changes = read_changes(raw).unwrap();
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0].after.as_ref().unwrap().path, Path::new("m.rs"));
        assert_eq!(
            changes[1].before.as_ref().unwrap().path,
            Path::new("old.rs")
        );
        assert_eq!(changes[1].after.as_ref().unwrap().path, Path::new("new.rs"));
        assert_eq!(
            changes[2].before.as_ref().unwrap().path,
            Path::new("src.rs")
        );
        assert_eq!(changes[2].after.as_ref().unwrap().path, Path::new("dst.rs"));
    }

    #[cfg(unix)]
    #[test]
    fn diff_working_tree_helpers_drop_unchanged_and_honor_filemode_and_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let dir = crate::ecosystems::node::detect::package::scratch::Scratch::new();
        let repo = dir.path("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("same.rs"), "fn same() {}\n").unwrap();
        std::fs::write(repo.join("changed.rs"), "fn v1() {}\n").unwrap();
        std::fs::write(repo.join("exec.sh"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(repo.join("exec.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink("same.rs", repo.join("link_same")).unwrap();
        std::os::unix::fs::symlink("same.rs", repo.join("link_diff")).unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);

        // effective_regular_mode distinguishes owner exec bit (0o100) from group/other bits.
        std::fs::write(repo.join("group_exec"), "x").unwrap();
        std::fs::set_permissions(
            repo.join("group_exec"),
            std::fs::Permissions::from_mode(0o611),
        )
        .unwrap();
        let exec_meta = std::fs::symlink_metadata(repo.join("exec.sh")).unwrap();
        let reg_meta = std::fs::symlink_metadata(repo.join("same.rs")).unwrap();
        let gexec_meta = std::fs::symlink_metadata(repo.join("group_exec")).unwrap();
        assert_eq!(effective_regular_mode(&exec_meta, true), "100755");
        assert_eq!(effective_regular_mode(&exec_meta, false), "100644");
        assert_eq!(effective_regular_mode(&reg_meta, true), "100644");
        assert_eq!(effective_regular_mode(&gexec_meta, true), "100644");

        // Modify working tree: changed.rs and link_diff actually change; same.rs and link_same do not.
        std::fs::write(repo.join("changed.rs"), "fn v2() {}\n").unwrap();
        std::fs::remove_file(repo.join("link_diff")).unwrap();
        std::os::unix::fs::symlink("changed.rs", repo.join("link_diff")).unwrap();

        let head = git(&["rev-parse", "HEAD"]);
        let same_oid = git(&["rev-parse", "HEAD:same.rs"]);
        let changed_oid = git(&["rev-parse", "HEAD:changed.rs"]);
        let exec_oid = git(&["rev-parse", "HEAD:exec.sh"]);
        let link_same_oid = git(&["rev-parse", "HEAD:link_same"]);
        let link_diff_oid = git(&["rev-parse", "HEAD:link_diff"]);
        let diff = Diff {
            root: &repo,
            merge_base: &head,
            head: None,
            index: IndexAccess::ReadOnly,
        };

        // hash_working_files & unchanged_regular_indices.
        let hashes = diff
            .hash_working_files(&[Path::new("same.rs"), Path::new("changed.rs")])
            .unwrap();
        assert_eq!(hashes.len(), 2);
        assert_eq!(hashes[0], same_oid);
        assert_ne!(hashes[1], changed_oid);

        let unchanged_idx = diff.unchanged_regular_indices(&[
            (0, Path::new("same.rs"), same_oid.as_str()),
            (1, Path::new("changed.rs"), changed_oid.as_str()),
        ]);
        assert_eq!(unchanged_idx, BTreeSet::from([0]));

        // is_unchanged_symlink.
        assert!(diff.is_unchanged_symlink(Path::new("link_same"), &link_same_oid));
        assert!(!diff.is_unchanged_symlink(Path::new("link_diff"), &link_diff_oid));
        assert!(!diff.is_unchanged_symlink(Path::new("same.rs"), &same_oid));

        // drop_unchanged_working_files keeps only actually modified files.
        let z = "0000000000000000000000000000000000000000";
        let changes = vec![
            Change {
                before: side(PathBuf::from("same.rs"), "100644", &same_oid),
                after: side(PathBuf::from("same.rs"), "100644", z),
            },
            Change {
                before: side(PathBuf::from("changed.rs"), "100644", &changed_oid),
                after: side(PathBuf::from("changed.rs"), "100644", z),
            },
            Change {
                before: side(PathBuf::from("link_same"), "120000", &link_same_oid),
                after: side(PathBuf::from("link_same"), "120000", z),
            },
            Change {
                before: side(PathBuf::from("link_diff"), "120000", &link_diff_oid),
                after: side(PathBuf::from("link_diff"), "120000", z),
            },
        ];
        let kept = diff.drop_unchanged_working_files(changes);
        let kept_paths: Vec<_> = kept
            .iter()
            .map(|c| c.after.as_ref().unwrap().path.as_path())
            .collect();
        assert_eq!(
            kept_paths,
            vec![Path::new("changed.rs"), Path::new("link_diff")]
        );

        // filemode_enabled and unchanged_recreated_paths.
        git(&["config", "core.filemode", "true"]);
        assert!(diff.filemode_enabled());
        // Strip exec bit on exec.sh -> with filemode=true it is NOT unchanged, with filemode=false it IS unchanged.
        std::fs::set_permissions(repo.join("exec.sh"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        let s_same = Side {
            path: PathBuf::from("same.rs"),
            blob: Blob {
                mode: "100644".into(),
                oid: same_oid.clone(),
            },
        };
        let s_exec = Side {
            path: PathBuf::from("exec.sh"),
            blob: Blob {
                mode: "100755".into(),
                oid: exec_oid.clone(),
            },
        };
        let s_link_same = Side {
            path: PathBuf::from("link_same"),
            blob: Blob {
                mode: "120000".into(),
                oid: link_same_oid.clone(),
            },
        };
        let s_link_diff = Side {
            path: PathBuf::from("link_diff"),
            blob: Blob {
                mode: "120000".into(),
                oid: link_diff_oid.clone(),
            },
        };
        let rec_true =
            diff.unchanged_recreated_paths(&[&s_same, &s_exec, &s_link_same, &s_link_diff]);
        assert!(rec_true.contains(Path::new("same.rs")));
        assert!(rec_true.contains(Path::new("link_same")));
        assert!(!rec_true.contains(Path::new("exec.sh")));
        assert!(!rec_true.contains(Path::new("link_diff")));

        git(&["config", "core.filemode", "false"]);
        assert!(!diff.filemode_enabled());
        let s_exec_as_reg = Side {
            path: PathBuf::from("exec.sh"),
            blob: Blob {
                mode: "100644".into(),
                oid: exec_oid,
            },
        };
        let rec_false = diff.unchanged_recreated_paths(&[&s_exec_as_reg]);
        assert!(rec_false.contains(Path::new("exec.sh")));

        // recreated_lines succeeds on valid root and errors when root cannot run git.
        let ranges = recreated_lines(&repo, "a\nb\n", "a\nB\n").unwrap();
        assert_eq!(ranges, vec![LineRange::new(2, 2).unwrap()]);
        assert!(recreated_lines(&dir.path("missing-repo"), "a\n", "b\n").is_err());

        // parse_recreated_output requires BOTH exit code 0|1 AND empty stderr.
        use std::os::unix::process::ExitStatusExt;
        let mk_out = |code: i32, stdout: &[u8], stderr: &[u8]| std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
        };
        assert!(parse_recreated_output(&mk_out(1, b"@@ -1 +1 @@\n", b"")).is_ok());
        assert!(parse_recreated_output(&mk_out(1, b"@@ -1 +1 @@\n", b"err")).is_err());
        assert!(parse_recreated_output(&mk_out(2, b"", b"")).is_err());
    }
}
