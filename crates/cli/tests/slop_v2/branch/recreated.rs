use std::path::Path;
use std::process::{Command, Output};

#[cfg(unix)]
use super::CLEAN;
use super::cache::{run_with_cache, run_without_cache};
use super::{NodeProject, Value, fs, json};

const INCOMPLETE_CHANGED_LINES_REASON: &str =
    "Changed-line ranges could not be computed completely and may be incomplete.";

fn parse_uncached_ok(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_staging_parity(
    before_uncached_out: &Output,
    before_cached: &Value,
    after_uncached_out: &Output,
    after_cached: &Value,
    expected_modified: u64,
) {
    let before_uncached = parse_uncached_ok(before_uncached_out);
    let after_uncached = parse_uncached_ok(after_uncached_out);
    assert_eq!(before_uncached["partial"], false);
    assert_eq!(before_cached["partial"], false);
    assert_eq!(after_uncached["partial"], false);
    assert_eq!(after_cached["partial"], false);
    assert_eq!(
        before_uncached["branch"]["touched_files"]["modified"],
        expected_modified
    );
    assert_eq!(
        before_cached["branch"]["touched_files"]["modified"],
        expected_modified
    );
    assert_eq!(
        after_uncached["branch"]["touched_files"]["modified"],
        expected_modified
    );
    assert_eq!(
        after_cached["branch"]["touched_files"]["modified"],
        expected_modified
    );
    assert_eq!(before_uncached["branch"], after_uncached["branch"]);
    assert_eq!(before_cached["branch"], after_cached["branch"]);
    assert_eq!(before_uncached["branch"], before_cached["branch"]);
}

fn numbered_comment_lines(prefix: &str, count: usize) -> String {
    (1..=count)
        .map(|index| format!("// {prefix} {index}\n"))
        .collect()
}

#[cfg(unix)]
#[test]
fn unchanged_recreated_symlink_matches_staging_with_and_without_cache() {
    let project = NodeProject::new("branch-recreated-symlink");
    project.git(&["config", "core.filemode", "true"]);
    project.write("regular.rs", CLEAN);
    std::os::unix::fs::symlink("regular.rs", project.root.join("alias.rs")).unwrap();
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "track symlink"]);
    project.git(&["rm", "--cached", "alias.rs"]);

    let before_uncached_out = run_without_cache(&project, &[]);
    let before_cached = run_with_cache(&project, &project.cache);
    project.git(&["add", "--", "alias.rs"]);
    let after_uncached_out = run_without_cache(&project, &[]);
    let after_cached = run_with_cache(&project, &project.cache);

    assert_staging_parity(
        &before_uncached_out,
        &before_cached,
        &after_uncached_out,
        &after_cached,
        0,
    );
}

#[test]
fn unchanged_recreated_binary_matches_staging_with_and_without_cache() {
    let project = NodeProject::new("branch-recreated-binary");
    fs::write(project.root.join("asset.bin"), b"\0unchanged-payload").unwrap();
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "track binary"]);
    project.git(&["rm", "--cached", "asset.bin"]);

    let before_uncached_out = run_without_cache(&project, &[]);
    let before_cached = run_with_cache(&project, &project.cache);
    project.git(&["add", "--", "asset.bin"]);
    let after_uncached_out = run_without_cache(&project, &[]);
    let after_cached = run_with_cache(&project, &project.cache);

    assert_staging_parity(
        &before_uncached_out,
        &before_cached,
        &after_uncached_out,
        &after_cached,
        0,
    );
}

#[cfg(unix)]
#[test]
fn recreated_executable_mode_change_matches_staging_with_and_without_cache() {
    use std::os::unix::fs::PermissionsExt;

    let project = NodeProject::new("branch-recreated-chmod");
    project.git(&["config", "core.filemode", "true"]);
    project.write("run.rs", "fn main() {}\n");
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "track script"]);
    project.git(&["rm", "--cached", "run.rs"]);
    let file = project.root.join("run.rs");
    let mut perms = fs::metadata(&file).unwrap().permissions();
    perms.set_mode(perms.mode() | 0o111);
    fs::set_permissions(&file, perms).unwrap();

    let before_uncached_out = run_without_cache(&project, &[]);
    let before_cached = run_with_cache(&project, &project.cache);
    project.git(&["add", "--", "run.rs"]);
    let after_uncached_out = run_without_cache(&project, &[]);
    let after_cached = run_with_cache(&project, &project.cache);

    assert_staging_parity(
        &before_uncached_out,
        &before_cached,
        &after_uncached_out,
        &after_cached,
        1,
    );
    assert_eq!(before_cached["branch"]["changed_lines"], json!({}));
}

#[test]
fn recreated_source_at_myers_budget_limit_reports_complete_ranges_without_cache() {
    let project = NodeProject::new("branch-myers-budget-control");
    project.write("budget.rs", &numbered_comment_lines("before", 512));
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "add budget source"]);
    project.git(&["rm", "--cached", "budget.rs"]);
    project.write("budget.rs", &numbered_comment_lines("after", 512));

    let output = run_without_cache(&project, &[]);

    let value = parse_uncached_ok(&output);
    assert_eq!(value["partial"], false);
    assert_eq!(value["branch"]["before"]["partial"], false);
    assert_eq!(value["branch"]["after"]["partial"], false);
    assert_eq!(value["branch"]["touched_files"]["modified"], 1);
    assert_eq!(
        value["branch"]["changed_lines"],
        json!({"budget.rs": [[1, 512]]})
    );
    assert_eq!(value["branch"]["after"]["reasons"], json!([]));
}

#[test]
fn recreated_source_over_myers_budget_reports_partial_coverage_without_cache() {
    let project = NodeProject::new("branch-myers-budget-exceeded");
    project.write("budget.rs", &numbered_comment_lines("before", 512));
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "add budget source"]);
    project.git(&["rm", "--cached", "budget.rs"]);
    project.write("budget.rs", &numbered_comment_lines("after", 513));

    let output = run_without_cache(&project, &[]);

    let value = parse_uncached_ok(&output);
    assert_eq!(value["partial"], true);
    assert_eq!(value["branch"]["before"]["partial"], false);
    assert_eq!(value["branch"]["after"]["partial"], true);
    assert_eq!(value["branch"]["touched_files"]["modified"], 1);
    assert_eq!(value["branch"]["changed_lines"], json!({}));
    assert_eq!(
        value["branch"]["after"]["reasons"],
        json!([INCOMPLETE_CHANGED_LINES_REASON])
    );
}

#[cfg(unix)]
struct ModeCaseResult {
    before_uncached: Output,
    before_cached: Value,
    after_uncached: Output,
    after_cached: Value,
    index_mode: String,
}

#[cfg(unix)]
fn git_index_mode(root: &Path, path: &str) -> String {
    let output = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-s", "--", path])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned()
}

#[cfg(unix)]
fn run_recreated_mode_case(
    name: &str,
    initial_mode: u32,
    filemode: bool,
    after_mode: u32,
) -> ModeCaseResult {
    use std::os::unix::fs::PermissionsExt;

    let project = NodeProject::new(name);
    project.git(&["config", "core.filemode", "true"]);
    project.write("run.rs", "fn main() {}\n");
    let file = project.root.join("run.rs");
    fs::set_permissions(&file, fs::Permissions::from_mode(initial_mode)).unwrap();
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "track script"]);
    project.git(&[
        "config",
        "core.filemode",
        if filemode { "true" } else { "false" },
    ]);
    project.git(&["rm", "--cached", "run.rs"]);
    fs::set_permissions(&file, fs::Permissions::from_mode(after_mode)).unwrap();

    let before_uncached = run_without_cache(&project, &[]);
    let before_cached = run_with_cache(&project, &project.cache);
    project.git(&["add", "--", "run.rs"]);
    let index_mode = git_index_mode(&project.root, "run.rs");
    let after_uncached = run_without_cache(&project, &[]);
    let after_cached = run_with_cache(&project, &project.cache);
    ModeCaseResult {
        before_uncached,
        before_cached,
        after_uncached,
        after_cached,
        index_mode,
    }
}

#[cfg(unix)]
#[test]
fn recreated_group_only_exec_bit_is_unchanged_with_filemode_enabled() {
    let case = run_recreated_mode_case("branch-recreated-group-exec", 0o644, true, 0o654);

    assert_staging_parity(
        &case.before_uncached,
        &case.before_cached,
        &case.after_uncached,
        &case.after_cached,
        0,
    );
    assert_eq!(case.index_mode, "100644");
    assert_eq!(case.before_cached["branch"]["changed_lines"], json!({}));
}

#[cfg(unix)]
#[test]
fn recreated_other_only_exec_bit_is_unchanged_with_filemode_enabled() {
    let case = run_recreated_mode_case("branch-recreated-other-exec", 0o644, true, 0o645);

    assert_staging_parity(
        &case.before_uncached,
        &case.before_cached,
        &case.after_uncached,
        &case.after_cached,
        0,
    );
    assert_eq!(case.index_mode, "100644");
    assert_eq!(case.before_cached["branch"]["changed_lines"], json!({}));
}

#[cfg(unix)]
#[test]
fn recreated_owner_exec_removal_is_modified_with_filemode_enabled() {
    let case = run_recreated_mode_case("branch-recreated-owner-removed", 0o755, true, 0o655);

    assert_staging_parity(
        &case.before_uncached,
        &case.before_cached,
        &case.after_uncached,
        &case.after_cached,
        1,
    );
    assert_eq!(case.index_mode, "100644");
    assert_eq!(case.before_cached["branch"]["changed_lines"], json!({}));
}

#[cfg(unix)]
#[test]
fn recreated_executable_is_modified_when_filemode_disabled() {
    let case = run_recreated_mode_case("branch-recreated-filemode-false-exec", 0o755, false, 0o755);

    assert_staging_parity(
        &case.before_uncached,
        &case.before_cached,
        &case.after_uncached,
        &case.after_cached,
        1,
    );
    assert_eq!(case.index_mode, "100644");
    assert_eq!(case.before_cached["branch"]["changed_lines"], json!({}));
}

#[cfg(unix)]
#[test]
fn recreated_regular_chmod_is_unchanged_when_filemode_disabled() {
    let case = run_recreated_mode_case("branch-recreated-filemode-false-reg", 0o644, false, 0o755);

    assert_staging_parity(
        &case.before_uncached,
        &case.before_cached,
        &case.after_uncached,
        &case.after_cached,
        0,
    );
    assert_eq!(case.index_mode, "100644");
    assert_eq!(case.before_cached["branch"]["changed_lines"], json!({}));
}

struct Trace2StartCounts {
    total_starts: usize,
    filemode_starts: usize,
    hash_object_starts: usize,
}

fn create_recreated_batch_project(name: &str, count: usize) -> NodeProject {
    let project = NodeProject::new(name);
    for idx in 0..count {
        project.write(
            &format!("batch_{idx:02}.rs"),
            &format!("fn f_{idx}() -> usize {{ {idx} }}\n"),
        );
    }
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "commit batch files"]);
    project.git(&["rm", "-r", "--cached", "."]);
    project
}

fn run_with_cache_trace(project: &NodeProject, trace_path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hookah"))
        .current_dir(&project.root)
        .args(["slop", "--base", "HEAD", "--include-uncommitted", "--json"])
        .env("HOOKAH_CACHE_DIR", &project.cache)
        .env("HOOKAH_CONFIG", project.cache.join("no-user-config.toml"))
        .env("GIT_TRACE2_EVENT", trace_path)
        .output()
        .unwrap()
}

fn trace2_start_counts(trace_path: &Path) -> Trace2StartCounts {
    let mut counts = Trace2StartCounts {
        total_starts: 0,
        filemode_starts: 0,
        hash_object_starts: 0,
    };
    for line in fs::read_to_string(trace_path).unwrap().lines() {
        let event: Value = serde_json::from_str(line).unwrap();
        if event["event"] != "start" {
            continue;
        }
        counts.total_starts += 1;
        let argv = event["argv"].as_array().into_iter().flatten();
        if argv.clone().any(|arg| arg == "core.filemode") {
            counts.filemode_starts += 1;
        }
        if argv.clone().any(|arg| arg == "hash-object") {
            counts.hash_object_starts += 1;
        }
    }
    counts
}

#[test]
fn recreated_batch_of_64_files_batches_filemode_and_hash_object_in_both_cache_modes() {
    let project = create_recreated_batch_project("branch-recreated-batch-64", 64);
    let base = project.root.parent().unwrap();
    let uncached_trace = base.join("trace-uncached.jsonl");
    let cached_trace = base.join("trace-cached.jsonl");

    let uncached_out = run_without_cache(
        &project,
        &[("GIT_TRACE2_EVENT", uncached_trace.as_os_str())],
    );
    let cached_out = run_with_cache_trace(&project, &cached_trace);
    let uncached = parse_uncached_ok(&uncached_out);
    let cached = parse_uncached_ok(&cached_out);
    let uncached_counts = trace2_start_counts(&uncached_trace);
    let cached_counts = trace2_start_counts(&cached_trace);

    assert_eq!(uncached["partial"], false);
    assert_eq!(cached["partial"], false);
    assert_eq!(uncached["branch"]["touched_files"]["modified"], 0);
    assert_eq!(uncached["branch"]["touched_files"]["after"], 0);
    assert_eq!(cached["branch"]["touched_files"]["modified"], 0);
    assert_eq!(cached["branch"]["touched_files"]["after"], 0);
    assert!(uncached_counts.total_starts > 0);
    assert!(cached_counts.total_starts > 0);
    assert!(
        uncached_counts.filemode_starts <= 1,
        "expected <=1 core.filemode start without cache, got {}",
        uncached_counts.filemode_starts
    );
    assert!(
        cached_counts.filemode_starts <= 1,
        "expected <=1 core.filemode start with cache, got {}",
        cached_counts.filemode_starts
    );
    assert!(
        (1..=2).contains(&uncached_counts.hash_object_starts),
        "expected 1..=2 hash-object starts without cache, got {}",
        uncached_counts.hash_object_starts
    );
    assert!(
        (1..=2).contains(&cached_counts.hash_object_starts),
        "expected 1..=2 hash-object starts with cache, got {}",
        cached_counts.hash_object_starts
    );
}
