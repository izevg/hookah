//! Git's net diff and source snapshots, without checkout or index writes.

mod contents;
mod patch;
mod scratch;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hookah_application::PortError;
use hookah_application::ports::slop::branch::{BranchSnapshot, BranchSource, TouchedFiles};
use hookah_domain::session::LineRange;

use super::git::{GitChanges, git_ok, nul_paths};
use contents::{Blobs, working_source};
use patch::{Change, Diff, IndexAccess, Side};
use scratch::Scratch;

impl BranchSource for GitChanges {
    fn branch_snapshot(
        &self,
        root: &Path,
        base: &str,
        include_uncommitted: bool,
    ) -> Result<BranchSnapshot, PortError> {
        let canonical_root = dunce::canonicalize(root)
            .map_err(|error| PortError::new(format!("Cannot resolve worktree root: {error}")))?;
        let root = canonical_root.as_path();
        if base.trim().is_empty() || base.starts_with('-') {
            return Err(PortError::new(
                "Enter a base ref that does not start with '-'",
            ));
        }
        let base_commit = revision(root, &format!("{base}^{{commit}}"))
            .map_err(|error| PortError::new(format!("Cannot resolve base ref {base}: {error}")))?;
        let head = revision(root, "HEAD^{commit}")?;
        let merge_base =
            git_text(root, &["merge-base", "--", &base_commit, &head]).map_err(|error| {
                PortError::new(format!("No merge base found for {base} and HEAD: {error}"))
            })?;
        let resolved_base = resolved_name(root, base).unwrap_or(base_commit);
        // Git can refresh cached stat data while diffing against the working tree.
        let scratch = if include_uncommitted {
            Scratch::try_new(root)?
        } else {
            None
        };
        let index_copy = scratch
            .as_ref()
            .map(|temp| temp.copy_index(root))
            .transpose()?;
        let index = match (include_uncommitted, index_copy.as_deref()) {
            (false, _) => IndexAccess::Committed,
            (true, Some(copy)) => IndexAccess::Copied(copy),
            (true, None) => IndexAccess::ReadOnly,
        };
        let diff = Diff {
            root,
            merge_base: &merge_base,
            head: (!include_uncommitted).then_some(head.as_str()),
            index,
        };
        let changes = diff.list_changes()?;
        let mut snapshot = BranchSnapshot {
            resolved_base,
            merge_base: merge_base.clone(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            changed_lines: BTreeMap::new(),
            changed_lines_partial: false,
            touched_files: TouchedFiles::default(),
        };
        let blobs = Blobs::read(
            root,
            changes.iter().flat_map(|change| {
                change
                    .before
                    .iter()
                    .chain(change.after.iter().filter(|_| !include_uncommitted))
                    .map(|side| &side.blob)
            }),
        )?;
        if include_uncommitted {
            record_working_tree(&diff, &mut snapshot, &changes, &blobs)?;
        } else {
            for change in &changes {
                record_change(&mut snapshot, change, &blobs, None);
            }
        }
        record_patch_lines(&diff, &changes, &mut snapshot);
        snapshot.touched_files.shared =
            snapshot.touched_files.modified + snapshot.touched_files.renamed;
        snapshot.touched_files.before =
            snapshot.touched_files.shared + snapshot.touched_files.deleted;
        snapshot.touched_files.after = snapshot.touched_files.shared + snapshot.touched_files.added;
        Ok(snapshot)
    }
}

fn resolved_name(root: &Path, base: &str) -> Option<String> {
    let name = git_text(
        root,
        &[
            "rev-parse",
            "--symbolic-full-name",
            "--verify",
            "--end-of-options",
            base,
        ],
    )
    .ok()?;
    if name.is_empty() {
        return None;
    }
    let short = name
        .strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/remotes/"))
        .or_else(|| name.strip_prefix("refs/tags/"));
    Some(short.map_or_else(|| name.clone(), str::to_owned))
}

fn git_text(root: &Path, args: &[&str]) -> Result<String, PortError> {
    String::from_utf8(git_ok(root, args)?)
        .map(|text| text.trim().to_owned())
        .map_err(|_| PortError::new("Git returned non-UTF-8 revision metadata"))
}

fn revision(root: &Path, rev: &str) -> Result<String, PortError> {
    git_text(root, &["rev-parse", "--verify", "--end-of-options", rev])
}

fn record_patch_lines(diff: &Diff<'_>, changes: &[Change], snapshot: &mut BranchSnapshot) {
    let paths = patch_paths(changes, snapshot);
    match diff.read_lines(&paths) {
        Ok(lines) => {
            for (path, ranges) in lines {
                if snapshot.after.get(&path).is_some_and(Result::is_ok) {
                    snapshot.changed_lines.entry(path).or_insert(ranges);
                }
            }
        }
        Err(_) => snapshot.changed_lines_partial = true,
    }
}

fn patch_paths(changes: &[Change], snapshot: &mut BranchSnapshot) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for change in changes {
        let Some(after) = change.after.as_ref() else {
            continue;
        };
        if snapshot.changed_lines.contains_key(&after.path)
            || hookah_slop::snapshot_language(&after.path).is_none()
            || !snapshot.after.get(&after.path).is_some_and(Result::is_ok)
        {
            continue;
        }
        if let Some(before) = change
            .before
            .as_ref()
            .filter(|side| !side.blob.is_submodule())
        {
            if !snapshot.before.get(&before.path).is_some_and(Result::is_ok) {
                snapshot.changed_lines_partial = true;
                continue;
            }
            paths.insert(before.path.to_string_lossy().into_owned());
        }
        paths.insert(after.path.to_string_lossy().into_owned());
    }
    paths
}

fn record_change(
    snapshot: &mut BranchSnapshot,
    change: &Change,
    blobs: &Blobs,
    working_root: Option<&Path>,
) {
    match (&change.before, &change.after) {
        (Some(before), Some(after)) if before.path != after.path => {
            snapshot.touched_files.renamed += 1
        }
        (Some(_), Some(_)) => snapshot.touched_files.modified += 1,
        (Some(_), None) => snapshot.touched_files.deleted += 1,
        (None, Some(_)) => snapshot.touched_files.added += 1,
        (None, None) => {}
    }
    if let Some(side) = change
        .before
        .as_ref()
        .filter(|side| !side.blob.is_submodule())
    {
        let source = blobs.source(&side.path, &side.blob);
        snapshot.before.insert(side.path.clone(), source);
    }
    if let Some(side) = change
        .after
        .as_ref()
        .filter(|side| !side.blob.is_submodule())
    {
        let source = working_root.map_or_else(
            || blobs.source(&side.path, &side.blob),
            |root| working_source(root, &side.path),
        );
        snapshot.after.insert(side.path.clone(), source);
    }
}

fn partition_recreated<'a>(
    changes: &'a [Change],
    untracked: &mut BTreeSet<PathBuf>,
) -> (BTreeSet<usize>, Vec<&'a Side>) {
    let mut indices = BTreeSet::new();
    let mut sides = Vec::new();
    for (idx, change) in changes.iter().enumerate() {
        if let Some(old) = change.before.as_ref().filter(|old| {
            change.after.as_ref().is_none_or(|new| new.path != old.path)
                && untracked.remove(&old.path)
        }) {
            indices.insert(idx);
            sides.push(old);
        }
    }
    (indices, sides)
}

fn record_recreated_change(
    root: &Path,
    snapshot: &mut BranchSnapshot,
    blobs: &Blobs,
    change: &Change,
    unchanged: &BTreeSet<PathBuf>,
) {
    // A staged deletion or rename can leave an untracked file at the old path.
    if let Some(old) = change
        .before
        .as_ref()
        .filter(|old| !unchanged.contains(&old.path))
    {
        record_recreated(root, snapshot, blobs, old);
    }
    if let Some(new) = &change.after {
        if new.blob.is_submodule() {
            snapshot.touched_files.added += 1;
        } else {
            record_added(root, snapshot, new.path.clone());
        }
    }
}

fn record_working_tree(
    diff: &Diff<'_>,
    snapshot: &mut BranchSnapshot,
    changes: &[Change],
    blobs: &Blobs,
) -> Result<(), PortError> {
    let root = diff.root;
    let mut untracked = untracked_paths(diff)?;
    let (recreated, recreated_sides) = partition_recreated(changes, &mut untracked);
    let unchanged = diff.unchanged_recreated_paths(&recreated_sides);
    for (idx, change) in changes.iter().enumerate() {
        if recreated.contains(&idx) {
            record_recreated_change(root, snapshot, blobs, change, &unchanged);
        } else {
            record_change(snapshot, change, blobs, Some(root));
        }
    }
    for path in untracked {
        if !snapshot.after.contains_key(&path) {
            record_added(root, snapshot, path);
        }
    }
    Ok(())
}

fn untracked_paths(diff: &Diff<'_>) -> Result<BTreeSet<PathBuf>, PortError> {
    let output = diff.git(&[
        "ls-files",
        "-z",
        "--others",
        "--exclude-standard",
        "--",
        ".",
    ])?;
    let excluded = Scratch::excluded_prefixes(diff.root);
    Ok(nul_paths(&output)
        .filter(|path| !excluded.iter().any(|prefix| path.starts_with(prefix)))
        .collect())
}

fn record_recreated(root: &Path, snapshot: &mut BranchSnapshot, blobs: &Blobs, old: &Side) {
    let before = (!old.blob.is_submodule()).then(|| blobs.source(&old.path, &old.blob));
    let after = working_source(root, &old.path);
    snapshot.touched_files.modified += 1;
    let pair = before
        .as_ref()
        .and_then(|source| source.as_ref().ok())
        .map(String::as_str)
        .zip(after.as_deref().ok());
    record_recreated_lines(root, snapshot, &old.path, pair);
    if let Some(before) = before {
        snapshot.before.insert(old.path.clone(), before);
    }
    snapshot.after.insert(old.path.clone(), after);
}

fn record_recreated_lines(
    root: &Path,
    snapshot: &mut BranchSnapshot,
    path: &Path,
    pair: Option<(&str, &str)>,
) {
    if hookah_slop::snapshot_language(path).is_none() {
        return;
    }
    match pair.map(|(before, after)| patch::recreated_lines(root, before, after)) {
        Some(Ok(ranges)) if !ranges.is_empty() => {
            snapshot.changed_lines.insert(path.to_owned(), ranges);
        }
        Some(Ok(_)) => {}
        _ => snapshot.changed_lines_partial = true,
    }
}

fn record_added(root: &Path, snapshot: &mut BranchSnapshot, path: PathBuf) {
    snapshot.touched_files.added += 1;
    let source = working_source(root, &path);
    if hookah_slop::snapshot_language(&path).is_some()
        && let Ok(text) = &source
        && let Ok(count) = u32::try_from(text.lines().count())
        && let Some(range) = LineRange::new(1, count)
    {
        snapshot.changed_lines.insert(path.clone(), vec![range]);
    }
    snapshot.after.insert(path, source);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::process::Command;

    use super::contents::Blob;
    use super::*;

    #[test]
    fn branch_snapshot_validates_base_tracks_counts_and_handles_recreated_files() {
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
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("mod.rs"), "fn m() -> i32 { 1 }\n").unwrap();
        std::fs::write(repo.join("mod2.rs"), "fn m2() -> i32 { 1 }\n").unwrap();
        std::fs::write(
            repo.join("old.rs"),
            "fn stable() -> i32 { 10 }\nfn helper() -> i32 { 20 }\n",
        )
        .unwrap();
        std::fs::write(repo.join("del.rs"), "fn d() {}\n").unwrap();
        std::fs::write(repo.join("rec.rs"), "fn r() -> i32 { 1 }\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);

        git(&["checkout", "-q", "-b", "feat"]);
        std::fs::write(repo.join("mod.rs"), "fn m() -> i32 { 2 }\n").unwrap();
        std::fs::write(repo.join("mod2.rs"), "fn m2() -> i32 { 2 }\n").unwrap();
        std::fs::rename(repo.join("old.rs"), repo.join("new.rs")).unwrap();
        std::fs::remove_file(repo.join("del.rs")).unwrap();
        std::fs::write(repo.join("add.rs"), "fn a() {}\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "feat"]);

        // Make an uncommitted working-tree edit to verify committed mode reads HEAD, not disk.
        std::fs::write(repo.join("mod.rs"), "fn m() -> i32 { 99 }\n").unwrap();

        let changes = GitChanges;
        assert_eq!(
            changes
                .branch_snapshot(&repo, "  ", false)
                .unwrap_err()
                .to_string(),
            "Enter a base ref that does not start with '-'"
        );
        assert_eq!(
            changes
                .branch_snapshot(&repo, "-bad", false)
                .unwrap_err()
                .to_string(),
            "Enter a base ref that does not start with '-'"
        );

        let committed = changes.branch_snapshot(&repo, "main", false).unwrap();
        assert_eq!(committed.resolved_base, "main");
        assert_eq!(
            committed.touched_files,
            TouchedFiles {
                added: 1,
                modified: 2,
                deleted: 1,
                renamed: 1,
                shared: 3,
                before: 4,
                after: 4,
            }
        );
        assert_eq!(
            committed
                .after
                .get(Path::new("mod.rs"))
                .unwrap()
                .as_deref()
                .unwrap(),
            "fn m() -> i32 { 2 }\n"
        );

        // Staged deletion of rec.rs + recreated untracked file with new content.
        git(&["rm", "-q", "rec.rs"]);
        std::fs::write(repo.join("rec.rs"), "fn r() -> i32 { 42 }\n").unwrap();
        let working = changes.branch_snapshot(&repo, "main", true).unwrap();
        assert!(!working.changed_lines_partial);
        assert!(working.changed_lines.contains_key(Path::new("rec.rs")));
        assert_eq!(
            working
                .after
                .get(Path::new("mod.rs"))
                .unwrap()
                .as_deref()
                .unwrap(),
            "fn m() -> i32 { 99 }\n"
        );
    }

    #[test]
    fn partition_recreated_and_recreated_helpers_handle_edges() {
        let dir = crate::ecosystems::node::detect::package::scratch::Scratch::new();
        let root = dir.path("r");
        std::fs::create_dir_all(&root).unwrap();

        let mk = |p: &str, mode: &str| Side {
            path: PathBuf::from(p),
            blob: Blob {
                mode: mode.into(),
                oid: "1111".into(),
            },
        };
        let changes = vec![
            Change {
                before: Some(mk("same.rs", "100644")),
                after: Some(mk("same.rs", "100644")),
            },
            Change {
                before: Some(mk("renamed_old.rs", "100644")),
                after: Some(mk("renamed_new.rs", "100644")),
            },
            Change {
                before: Some(mk("deleted.rs", "100644")),
                after: None,
            },
        ];
        let mut untracked = BTreeSet::from([
            PathBuf::from("same.rs"),
            PathBuf::from("renamed_old.rs"),
            PathBuf::from("deleted.rs"),
        ]);
        let (indices, sides) = partition_recreated(&changes, &mut untracked);
        assert_eq!(indices, BTreeSet::from([1, 2]));
        assert_eq!(sides.len(), 2);
        assert!(untracked.contains(Path::new("same.rs")));

        // record_recreated_change increments added when after is a submodule.
        let mut snapshot = BranchSnapshot {
            resolved_base: "main".into(),
            merge_base: "0".into(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            changed_lines: BTreeMap::new(),
            changed_lines_partial: false,
            touched_files: TouchedFiles {
                added: 1,
                ..TouchedFiles::default()
            },
        };
        let sub_change = Change {
            before: None,
            after: Some(mk("submod", "160000")),
        };
        let blobs = Blobs::read(&root, std::iter::empty()).unwrap();
        record_recreated_change(&root, &mut snapshot, &blobs, &sub_change, &BTreeSet::new());
        assert_eq!(snapshot.touched_files.added, 2);

        // record_recreated_lines: equal content leaves changed_lines empty and not partial;
        // missing pair marks changed_lines_partial.
        record_recreated_lines(
            &root,
            &mut snapshot,
            Path::new("eq.rs"),
            Some(("a\n", "a\n")),
        );
        assert!(!snapshot.changed_lines.contains_key(Path::new("eq.rs")));
        assert!(!snapshot.changed_lines_partial);

        record_recreated_lines(&root, &mut snapshot, Path::new("miss.rs"), None);
        assert!(snapshot.changed_lines_partial);

        // patch_paths filters cached, unsupported, and unreadable entries, and flags unreadable before.
        let mut snap = BranchSnapshot {
            resolved_base: "main".into(),
            merge_base: "0".into(),
            before: BTreeMap::from([
                (PathBuf::from("ok.rs"), Ok("fn a() {}\n".into())),
                (PathBuf::from("bad_before.rs"), Err(PortError::new("bin"))),
            ]),
            after: BTreeMap::from([
                (PathBuf::from("ok.rs"), Ok("fn a() { 1 }\n".into())),
                (PathBuf::from("cached.rs"), Ok("fn c() {}\n".into())),
                (PathBuf::from("notes.txt"), Ok("plain\n".into())),
                (PathBuf::from("bad_after.rs"), Err(PortError::new("bin"))),
                (PathBuf::from("bad_before.rs"), Ok("fn b() {}\n".into())),
            ]),
            changed_lines: BTreeMap::from([(
                PathBuf::from("cached.rs"),
                vec![LineRange::new(1, 1).unwrap()],
            )]),
            changed_lines_partial: false,
            touched_files: TouchedFiles::default(),
        };
        let list = vec![
            Change {
                before: Some(mk("ok.rs", "100644")),
                after: Some(mk("ok.rs", "100644")),
            },
            Change {
                before: None,
                after: Some(mk("cached.rs", "100644")),
            },
            Change {
                before: None,
                after: Some(mk("notes.txt", "100644")),
            },
            Change {
                before: None,
                after: Some(mk("bad_after.rs", "100644")),
            },
            Change {
                before: Some(mk("bad_before.rs", "100644")),
                after: Some(mk("bad_before.rs", "100644")),
            },
        ];
        let selected = patch_paths(&list, &mut snap);
        assert_eq!(selected, BTreeSet::from(["ok.rs".to_owned()]));
        assert!(snap.changed_lines_partial);

        // When before is Ok, changed_lines_partial remains false.
        let mut clean_snap = BranchSnapshot {
            resolved_base: "main".into(),
            merge_base: "0".into(),
            before: BTreeMap::from([(PathBuf::from("ok.rs"), Ok("fn a() {}\n".into()))]),
            after: BTreeMap::from([(PathBuf::from("ok.rs"), Ok("fn a() { 1 }\n".into()))]),
            changed_lines: BTreeMap::new(),
            changed_lines_partial: false,
            touched_files: TouchedFiles::default(),
        };
        let ok_only = patch_paths(&list[..1], &mut clean_snap);
        assert_eq!(ok_only, BTreeSet::from(["ok.rs".to_owned()]));
        assert!(!clean_snap.changed_lines_partial);
    }
}
