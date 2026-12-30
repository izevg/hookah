use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::working::trace2_scratch_paths;
use super::{CLEAN, DIRTY, NodeProject, Value, fs, json};

pub(super) fn run_with_cache(project: &NodeProject, cache: &Path) -> Value {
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

pub(super) fn run_without_cache(project: &NodeProject, extra_env: &[(&str, &OsStr)]) -> Output {
    let base = project.root.parent().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hookah"));
    command
        .current_dir(&project.root)
        .args(["slop", "--base", "HEAD", "--include-uncommitted", "--json"])
        .env_remove("HOOKAH_CACHE_DIR")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("HOME")
        .env_remove("LOCALAPPDATA")
        .env_remove("USERPROFILE")
        .env("HOOKAH_CONFIG", base.join("no-user-config.toml"));
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.output().unwrap()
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

    assert_eq!(initial["partial"], false);
    assert_eq!(initial["branch"]["touched_files"]["added"], 0);
    assert_eq!(initial["branch"]["touched_files"]["after"], 0);
    assert_eq!(
        initial["branch"]["after"]["selection"]["selected_paths"],
        json!([])
    );
    assert_eq!(with_concurrent["partial"], false);
    assert_eq!(with_concurrent["branch"]["touched_files"]["added"], 0);
    assert_eq!(with_concurrent["branch"]["touched_files"]["after"], 0);
    assert_eq!(
        with_concurrent["branch"]["after"]["selection"]["selected_paths"],
        json!([])
    );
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
    fs::OpenOptions::new()
        .write(true)
        .open(project.root.join("clean.rs"))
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
    let trace_path = base.join("git-trace2.jsonl");

    let output = run_without_cache(
        &project,
        &[
            ("TMPDIR", isolated_tmp.as_os_str()),
            ("TMP", isolated_tmp.as_os_str()),
            ("TEMP", isolated_tmp.as_os_str()),
            ("GIT_TRACE2_EVENT", trace_path.as_os_str()),
            ("GIT_TRACE2_ENV_VARS", OsStr::new("GIT_INDEX_FILE")),
        ],
    );
    let tmp_entries: Vec<_> = fs::read_dir(&isolated_tmp).unwrap().collect();
    let trace_text = fs::read_to_string(&trace_path).unwrap();
    let (index_paths, no_index_paths) = trace2_scratch_paths(&trace_path);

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
    assert!(
        !trace_text.trim().is_empty(),
        "expected git trace2 events in no-cache mode"
    );
    assert!(
        index_paths.is_empty(),
        "unexpected GIT_INDEX_FILE in no-cache mode: {index_paths:?}"
    );
    assert!(
        no_index_paths.is_empty(),
        "unexpected diff --no-index in no-cache mode: {no_index_paths:?}"
    );
}

fn build_large_source_with_hotspot() -> (String, usize) {
    let mut lines = Vec::with_capacity(2000);
    for idx in 1..=20 {
        lines.push(format!("// header line {idx}\n"));
    }
    lines.push("fn interior_hotspot(v: i32) -> i32 {\n".to_owned());
    lines.push("    if v > 0 {\n".to_owned());
    lines.push("        if v > 1 {\n".to_owned());
    lines.push("            if v > 2 { return 3; }\n".to_owned());
    lines.push("        }\n".to_owned());
    lines.push("    }\n".to_owned());
    lines.push("    if v < 0 { return -1; }\n".to_owned());
    lines.push("    0\n".to_owned());
    lines.push("}\n".to_owned());
    let mut filler = 1usize;
    while lines.len() < 2000 {
        lines.push(format!("fn filler_{filler}() -> usize {{ {filler} }}\n"));
        filler += 1;
    }
    let count = lines.len();
    (lines.concat(), count)
}

#[test]
fn large_recreated_file_reports_exact_distant_hunks_with_and_without_cache() {
    let project = NodeProject::new("branch-large-recreated");
    let (original, original_lines) = build_large_source_with_hotspot();
    project.write(".hookah.toml", "[slop.thresholds]\nmax_cc = 2\n");
    project.write("big.rs", &original);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "add big source"]);
    project.git(&["rm", "--cached", "big.rs"]);
    project.write("big.rs", &format!("// first\n{original}// last\n"));
    let last_line = original_lines + 2;

    let uncached_output = run_without_cache(&project, &[]);
    let cached = run_with_cache(&project, &project.cache);

    assert!(
        uncached_output.status.success(),
        "{}",
        String::from_utf8_lossy(&uncached_output.stderr)
    );
    let uncached: Value = serde_json::from_slice(&uncached_output.stdout).unwrap();
    let expected_ranges = json!({"big.rs": [[1, 1], [last_line, last_line]]});
    assert_eq!(uncached["partial"], false);
    assert_eq!(cached["partial"], false);
    assert_eq!(uncached["branch"]["touched_files"]["modified"], 1);
    assert_eq!(cached["branch"]["touched_files"]["modified"], 1);
    assert_eq!(uncached["branch"]["changed_lines"], expected_ranges);
    assert_eq!(cached["branch"]["changed_lines"], expected_ranges);
}

#[cfg(unix)]
fn touch_symlink(root: &Path, name: &str) {
    let status = Command::new("touch")
        .args(["-h", "-t", "202001010000", name])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success(), "touch -h failed on {name}");
}

#[cfg(unix)]
#[test]
fn tracked_symlink_with_stale_mtime_is_clean_with_and_without_cache() {
    let project = NodeProject::new("branch-stale-symlink");
    project.write("a.rs", CLEAN);
    std::os::unix::fs::symlink("a.rs", project.root.join("link.rs")).unwrap();
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "track symlink"]);
    touch_symlink(&project.root, "link.rs");
    let index = project.root.join(".git/index");
    let before_bytes = fs::read(&index).unwrap();
    let before_meta = fs::metadata(&index).unwrap();

    let uncached_output = run_without_cache(&project, &[]);
    let after_uncached_bytes = fs::read(&index).unwrap();
    let after_uncached_meta = fs::metadata(&index).unwrap();
    let cached = run_with_cache(&project, &project.cache);

    assert!(
        uncached_output.status.success(),
        "{}",
        String::from_utf8_lossy(&uncached_output.stderr)
    );
    let uncached: Value = serde_json::from_slice(&uncached_output.stdout).unwrap();
    assert_eq!(uncached["partial"], false);
    assert_eq!(cached["partial"], false);
    assert_eq!(uncached["branch"]["touched_files"]["modified"], 0);
    assert_eq!(cached["branch"]["touched_files"]["modified"], 0);
    assert_eq!(uncached["branch"]["touched_files"]["after"], 0);
    assert_eq!(cached["branch"]["touched_files"]["after"], 0);
    assert_eq!(
        uncached["branch"]["after"]["selection"]["selected_paths"],
        json!([])
    );
    assert_eq!(
        cached["branch"]["after"]["selection"]["selected_paths"],
        json!([])
    );
    assert_eq!(before_bytes, after_uncached_bytes);
    assert_eq!(
        before_meta.modified().unwrap(),
        after_uncached_meta.modified().unwrap()
    );
    assert_index_unchanged(&index, &before_bytes, &before_meta);
}

#[cfg(unix)]
#[test]
fn retargeted_tracked_symlink_reports_modification_with_and_without_cache() {
    let project = NodeProject::new("branch-retargeted-symlink");
    project.write("a.rs", CLEAN);
    project.write("b.rs", DIRTY);
    std::os::unix::fs::symlink("a.rs", project.root.join("link.rs")).unwrap();
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "track symlink"]);
    fs::remove_file(project.root.join("link.rs")).unwrap();
    std::os::unix::fs::symlink("b.rs", project.root.join("link.rs")).unwrap();

    let uncached_output = run_without_cache(&project, &[]);
    let cached = run_with_cache(&project, &project.cache);

    assert!(
        uncached_output.status.success(),
        "{}",
        String::from_utf8_lossy(&uncached_output.stderr)
    );
    let uncached: Value = serde_json::from_slice(&uncached_output.stdout).unwrap();
    assert_eq!(uncached["branch"]["touched_files"]["modified"], 1);
    assert_eq!(cached["branch"]["touched_files"]["modified"], 1);
    assert_eq!(uncached["branch"], cached["branch"]);
}
