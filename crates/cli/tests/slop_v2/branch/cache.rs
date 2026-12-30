use std::path::{Path, PathBuf};
use std::process::Command;

use super::{CLEAN, DIRTY, NodeProject, Value, fs, json};

fn run_with_cache(project: &NodeProject, cache: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_hookah"))
        .current_dir(&project.root)
        .args(["slop", "--base", "HEAD", "--include-uncommitted", "--json"])
        .env("HOOKAH_CACHE_DIR", cache)
        .env("HOOKAH_CONFIG", project.cache.join("no-user-config.toml"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn single_branch_scratch_dir(cache: &Path) -> PathBuf {
    let dirs: Vec<PathBuf> = fs::read_dir(cache)
        .unwrap()
        .flatten()
        .map(|entry| entry.path().join("branch-scratch"))
        .filter(|dir| dir.is_dir())
        .collect();
    assert_eq!(dirs.len(), 1, "expected one branch-scratch dir: {dirs:?}");
    dirs.into_iter().next().unwrap()
}

#[test]
fn in_tree_cache_on_clean_worktree_excludes_branch_scratch_and_concurrent_siblings() {
    let project = NodeProject::new("branch-in-tree-cache-clean");
    let in_tree_cache = project.root.join("review-cache");

    let initial = run_with_cache(&project, &in_tree_cache);
    let scratch_parent = single_branch_scratch_dir(&in_tree_cache);
    let concurrent = scratch_parent.join("hookah-branch-concurrent/index");
    fs::create_dir_all(concurrent.parent().unwrap()).unwrap();
    fs::write(&concurrent, b"concurrent-index").unwrap();

    let with_concurrent = run_with_cache(&project, &in_tree_cache);

    for value in [&initial, &with_concurrent] {
        assert_eq!(value["partial"], false);
        assert_eq!(value["branch"]["touched_files"]["added"], 0);
        assert_eq!(value["branch"]["touched_files"]["after"], 0);
        assert_eq!(
            value["branch"]["after"]["selection"]["selected_paths"],
            json!([])
        );
    }
}

#[test]
fn in_tree_cache_keeps_real_untracked_source_while_excluding_branch_scratch() {
    let project = NodeProject::new("branch-in-tree-cache-untracked");
    let in_tree_cache = project.root.join("review-cache");

    let _ = run_with_cache(&project, &in_tree_cache);
    let scratch_parent = single_branch_scratch_dir(&in_tree_cache);
    let concurrent = scratch_parent.join("hookah-branch-concurrent/index");
    fs::create_dir_all(concurrent.parent().unwrap()).unwrap();
    fs::write(&concurrent, b"concurrent-index").unwrap();
    project.write("added.rs", CLEAN);

    let value = run_with_cache(&project, &in_tree_cache);

    assert_eq!(value["partial"], false);
    assert_eq!(value["branch"]["touched_files"]["added"], 1);
    assert_eq!(value["branch"]["touched_files"]["after"], 1);
    assert_eq!(
        value["branch"]["after"]["selection"]["selected_paths"],
        json!(["added.rs"])
    );
}

fn setup_no_cache_project() -> NodeProject {
    let project = NodeProject::new("branch-no-cache-working");
    project.write("clean.rs", CLEAN);
    project.write("tracked.rs", CLEAN);
    project.write("old.rs", CLEAN);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "baseline"]);

    let stale = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_577_836_800);
    fs::File::open(project.root.join("clean.rs"))
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(stale))
        .unwrap();
    project.write("staged.rs", DIRTY);
    project.git(&["add", "staged.rs"]);
    project.write("tracked.rs", DIRTY);
    project.write("untracked.rs", CLEAN);
    project.git(&["rm", "old.rs"]);
    project.write("old.rs", DIRTY);
    project
}

fn assert_index_unchanged(index: &Path, before_bytes: &[u8], before_meta: &fs::Metadata) {
    let after_bytes = fs::read(index).unwrap();
    let after_meta = fs::metadata(index).unwrap();
    assert_eq!(before_bytes, after_bytes);
    assert_eq!(
        before_meta.modified().unwrap(),
        after_meta.modified().unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(before_meta.ino(), after_meta.ino());
    }
}

#[test]
fn working_tree_comparison_succeeds_without_cache_or_home_and_leaves_index_and_tmp_untouched() {
    let project = setup_no_cache_project();
    let index = project.root.join(".git/index");
    let before_bytes = fs::read(&index).unwrap();
    let before_meta = fs::metadata(&index).unwrap();
    let base = project.root.parent().unwrap();
    let isolated_tmp = base.join("isolated-tmp");
    fs::create_dir_all(&isolated_tmp).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_hookah"))
        .current_dir(&project.root)
        .args(["slop", "--base", "HEAD", "--include-uncommitted", "--json"])
        .env_remove("HOOKAH_CACHE_DIR")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("HOME")
        .env_remove("LOCALAPPDATA")
        .env_remove("USERPROFILE")
        .env("HOOKAH_CONFIG", base.join("no-user-config.toml"))
        .env("TMPDIR", &isolated_tmp)
        .env("TMP", &isolated_tmp)
        .env("TEMP", &isolated_tmp)
        .output()
        .unwrap();
    let tmp_entries: Vec<_> = fs::read_dir(&isolated_tmp).unwrap().collect();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["partial"], false);
    assert_eq!(
        value["branch"]["touched_files"],
        json!({
            "before": 2,
            "after": 4,
            "shared": 2,
            "added": 2,
            "deleted": 0,
            "modified": 2,
            "renamed": 0
        })
    );
    assert_eq!(
        value["branch"]["changed_lines"],
        json!({
            "old.rs": [[4, 4]],
            "staged.rs": [[1, 5]],
            "tracked.rs": [[4, 4]],
            "untracked.rs": [[1, 5]]
        })
    );
    assert_index_unchanged(&index, &before_bytes, &before_meta);
    assert!(
        tmp_entries.is_empty(),
        "isolated TMPDIR was written: {tmp_entries:?}"
    );
}
