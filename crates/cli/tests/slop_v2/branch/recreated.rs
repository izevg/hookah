use std::process::Output;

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
