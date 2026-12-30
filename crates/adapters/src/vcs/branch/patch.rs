use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hookah_application::PortError;
use hookah_domain::session::LineRange;

use super::super::git::{git_command, git_stdout, path_from_git};
use super::super::hunk::parse_hunks;
use super::contents::Blob;
use super::scratch::Scratch;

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
        let candidates: Vec<(usize, &Path, &str)> = changes
            .iter()
            .enumerate()
            .filter_map(|(idx, change)| {
                let (path, oid) = stat_only_candidate(change)?;
                Some((idx, path, oid))
            })
            .collect();
        if candidates.is_empty() {
            return changes;
        }
        let unchanged = self.unchanged_candidate_indices(&candidates);
        changes
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| !unchanged.contains(idx))
            .map(|(_, change)| change)
            .collect()
    }

    fn unchanged_candidate_indices(&self, candidates: &[(usize, &Path, &str)]) -> BTreeSet<usize> {
        let mut unchanged = BTreeSet::new();
        for chunk in candidates.chunks(64) {
            let Ok(output) = git_command(self.root)
                .args(["--no-optional-locks", "hash-object", "--"])
                .args(chunk.iter().map(|(_, path, _)| *path))
                .output()
            else {
                continue;
            };
            if !output.status.success() {
                continue;
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            let hashes: Vec<&str> = stdout.lines().collect();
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
        let patch = self.diff(
            &[
                "--patch",
                "--text",
                "--find-renames",
                "--no-color",
                "--submodule=short",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--output-indicator-new=+",
                "--output-indicator-old=-",
                "--output-indicator-context= ",
                "--inter-hunk-context=0",
                "-U0",
            ],
            paths.iter().map(String::as_str),
        )?;
        Ok(changed_lines(&patch))
    }

    fn diff<'a>(
        &'a self,
        options: &[&'a str],
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<u8>, PortError> {
        let mut args = vec![
            "-c",
            "core.bigFileThreshold=512m",
            "diff",
            "--relative",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
        ];
        args.extend(options);
        args.push(self.merge_base);
        args.extend(self.head);
        args.push("--");
        args.extend(paths);
        self.git(&args)
    }
}

const MAX_LCS_CELLS: usize = 2_000_000;

pub(super) fn recreated_lines(
    root: &Path,
    before: &str,
    after: &str,
) -> Result<Vec<LineRange>, PortError> {
    let Some(scratch) = Scratch::try_new(root)? else {
        return Ok(diff_lines_in_memory(before, after));
    };
    let result = (|| {
        let old = scratch.path().join("before");
        let new = scratch.path().join("after");
        std::fs::write(&old, before)?;
        std::fs::write(&new, after)?;
        git_command(root)
            .args([
                "-c",
                "core.bigFileThreshold=512m",
                "diff",
                "--no-index",
                "--text",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--output-indicator-new=+",
                "--output-indicator-old=-",
                "--output-indicator-context= ",
                "--inter-hunk-context=0",
                "-U0",
                "--",
            ])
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

fn diff_lines_in_memory(before: &str, after: &str) -> Vec<LineRange> {
    let before: Vec<&str> = before.split_inclusive('\n').collect();
    let after: Vec<&str> = after.split_inclusive('\n').collect();
    let prefix = before
        .iter()
        .zip(&after)
        .take_while(|(left, right)| left == right)
        .count();
    let before_tail = &before[prefix..];
    let after_tail = &after[prefix..];
    let suffix = before_tail
        .iter()
        .rev()
        .zip(after_tail.iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let before_mid = &before_tail[..before_tail.len() - suffix];
    let after_mid = &after_tail[..after_tail.len() - suffix];
    if after_mid.is_empty() {
        return Vec::new();
    }
    if before_mid.is_empty() || before_mid.len().saturating_mul(after_mid.len()) > MAX_LCS_CELLS {
        return range_for_slice(prefix, 0, after_mid.len())
            .into_iter()
            .collect();
    }
    lcs_changed_ranges(prefix, before_mid, after_mid)
}

fn lcs_table(before: &[&str], after: &[&str]) -> Vec<u32> {
    let rows = before.len();
    let cols = after.len();
    let stride = cols + 1;
    let mut dp = vec![0u32; (rows + 1) * stride];
    for i in (0..rows).rev() {
        for j in (0..cols).rev() {
            dp[i * stride + j] = if before[i] == after[j] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }
    dp
}

fn lcs_changed_ranges(prefix: usize, before: &[&str], after: &[&str]) -> Vec<LineRange> {
    let rows = before.len();
    let cols = after.len();
    let stride = cols + 1;
    let dp = lcs_table(before, after);
    let mut ranges = Vec::new();
    let mut run_start = None;
    let (mut i, mut j) = (0, 0);
    while i < rows && j < cols {
        if before[i] == after[j] {
            if let Some(start) = run_start.take() {
                ranges.extend(range_for_slice(prefix, start, j));
            }
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            i += 1;
        } else {
            run_start.get_or_insert(j);
            j += 1;
        }
    }
    if let Some(start) = run_start.or_else(|| (j < cols).then_some(j)) {
        ranges.extend(range_for_slice(prefix, start, cols));
    }
    ranges
}

fn range_for_slice(prefix: usize, start: usize, end_exclusive: usize) -> Option<LineRange> {
    if start >= end_exclusive {
        return None;
    }
    let first = u32::try_from(prefix.checked_add(start)?.checked_add(1)?).ok()?;
    let last = u32::try_from(prefix.checked_add(end_exclusive)?).ok()?;
    LineRange::new(first, last)
}

fn stat_only_candidate(change: &Change) -> Option<(&Path, &str)> {
    let before = change.before.as_ref()?;
    let after = change.after.as_ref()?;
    let is_regular = before.blob.mode == "100644" || before.blob.mode == "100755";
    let same_regular =
        is_regular && before.path == after.path && before.blob.mode == after.blob.mode;
    let unhashed_worktree =
        !after.blob.oid.is_empty() && after.blob.oid.bytes().all(|byte| byte == b'0');
    (same_regular && unhashed_worktree).then_some((after.path.as_path(), before.blob.oid.as_str()))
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

    #[test]
    fn in_memory_diff_returns_empty_for_identical_text() {
        let text = "line 1\nline 2\nline 3\n";

        assert_eq!(diff_lines_in_memory(text, text), Vec::new());
    }

    #[test]
    fn in_memory_diff_returns_empty_for_pure_deletion() {
        let before = "alpha\nbeta\ngamma\ndelta\n";
        let after = "alpha\ndelta\n";

        assert_eq!(diff_lines_in_memory(before, after), Vec::new());
    }

    #[test]
    fn in_memory_diff_reports_exact_range_for_insertion() {
        let before = "alpha\ndelta\n";
        let after = "alpha\nbeta\ngamma\ndelta\n";

        assert_eq!(
            diff_lines_in_memory(before, after),
            vec![LineRange::new(2, 3).unwrap()]
        );
    }

    #[test]
    fn in_memory_diff_reports_exact_range_for_replacement() {
        let before = "fn run() {\n    let a = 1;\n    println!(\"{a}\");\n}\n";
        let after = "fn run() {\n    let a = 1;\n    if a == 0 { todo!(); }\n}\n";

        assert_eq!(
            diff_lines_in_memory(before, after),
            vec![LineRange::new(3, 3).unwrap()]
        );
    }

    #[test]
    fn in_memory_diff_coalesces_multiple_changed_hunks() {
        let before = "a\nb\nc\nd\ne\n";
        let after = "a\nB\nc\nD1\nD2\ne\n";

        assert_eq!(
            diff_lines_in_memory(before, after),
            vec![LineRange::new(2, 2).unwrap(), LineRange::new(4, 5).unwrap(),]
        );
    }
}
