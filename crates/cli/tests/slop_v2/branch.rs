use super::{NodeProject, Value, fs, json};

mod cache;
mod recreated;
mod working;

const CLEAN: &str =
    "fn run() {\n    let first = 1;\n    let next = first + 2;\n    println!(\"{next}\");\n}\n";
const DIRTY: &str =
    "fn run() {\n    let first = 1;\n    let next = first + 2;\n    if next == 0 { todo!(); }\n}\n";

fn audit(project: &NodeProject, base: &str, args: &[&str]) -> Value {
    let mut command = vec!["slop", "--base", base, "--json"];
    command.extend_from_slice(args);
    let output = project.run(&command, "", true);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["v"], 2);
    assert_eq!(value["schema_version"], "2.0.0-evidence");
    assert_eq!(value["scope"], "branch");
    assert_eq!(
        value["root"],
        hookah_domain::path::slashed(&hookah_harness::protocol::canonical_dir(&project.root))
    );
    value
}

#[test]
fn merge_base_ignores_base_only_commits_and_measures_both_names_of_a_rename() {
    let project = NodeProject::new("branch-snapshots");
    project.write(".hookah.toml", "[slop.thresholds]\nmax_cc = 1\n");
    project.write("old.rs", CLEAN);
    project.write("deleted.rs", "fn historical() -> u32 { 97 }\n");
    project.write("shared.rs", CLEAN);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "shared history"]);
    project.git(&["checkout", "-qb", "feature"]);
    project.git(&["mv", "old.rs", "new name.rs"]);
    project.git(&["rm", "deleted.rs"]);
    project.write("shared.rs", DIRTY);
    project.write("added_test.rs", DIRTY);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "feature changes"]);
    project.git(&["checkout", "-q", "main"]);
    project.write("base-only.rs", DIRTY);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "advance upstream"]);
    project.git(&["checkout", "-q", "feature"]);
    project.write("shared.rs", CLEAN);

    let value = audit(&project, "refs/heads/main", &[]);
    let branch = &value["branch"];

    assert_eq!(value["partial"], false);
    assert_eq!(branch["resolved_base"], "main");
    assert_eq!(branch["merge_base"].as_str().unwrap().len(), 40);
    assert_eq!(branch["target"], "head");
    assert_eq!(branch["include_uncommitted"], false);
    assert_eq!(
        branch["touched_files"],
        json!({
            "before": 3, "after": 3, "shared": 2, "added": 1, "deleted": 1, "modified": 1, "renamed": 1
        })
    );
    assert_eq!(
        branch["before"]["selection"]["selected_paths"],
        json!(["deleted.rs", "old.rs", "shared.rs"])
    );
    assert_eq!(
        branch["after"]["selection"]["selected_paths"],
        json!(["added_test.rs", "new name.rs", "shared.rs"])
    );
    assert_eq!(
        branch["changed_lines"],
        json!({"added_test.rs": [[1, 5]], "shared.rs": [[4, 4]]})
    );
    assert_eq!(branch["after"]["summary"]["measured_test_files"], 1);
    assert_eq!(branch["after"]["files_count"], 3);
    assert_eq!(branch["before"]["summary"]["structural_excess"], 0);
    assert_eq!(branch["after"]["summary"]["structural_excess"], 1);
    assert!(
        branch["after"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| {
                line.as_str()
                    .is_some_and(|line| line.starts_with("shared.rs:1:"))
            })
    );
    assert_eq!(
        fs::read_to_string(project.root.join("shared.rs")).unwrap(),
        CLEAN
    );
}

#[test]
fn working_tree_diff_reads_staged_unstaged_and_untracked_sources_against_the_stack_base() {
    let project = NodeProject::new("branch-working");
    project.write("baseline.rs", CLEAN);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "stacked base"]);
    project.git(&["branch", "stack-base"]);
    project.git(&["checkout", "-qb", "top"]);
    project.write("baseline.rs", DIRTY);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "top changes"]);
    project.write("baseline.rs", &format!("\n{DIRTY}"));
    project.write("staged.rs", DIRTY);
    project.git(&["add", "staged.rs"]);
    project.write("untracked.rs", "fn sample() {\n    todo!();\n}");
    project.write("unreadable.rs", CLEAN);
    fs::write(project.root.join("unreadable.rs"), [255]).unwrap();
    fs::write(project.root.join("binary.rs"), b"\0blob").unwrap();

    let committed = audit(&project, "stack-base", &[]);
    let working = audit(&project, "stack-base", &["--include-uncommitted"]);
    let branch = &working["branch"];

    assert_eq!(
        committed["branch"]["changed_lines"],
        json!({"baseline.rs": [[4, 4]]})
    );
    assert_eq!(branch["target"], "working_tree");
    assert_eq!(branch["include_uncommitted"], true);
    assert_eq!(branch["touched_files"]["added"], 4);
    assert_eq!(
        branch["changed_lines"],
        json!({
            "baseline.rs": [[1, 1], [5, 5]], "staged.rs": [[1, 5]], "untracked.rs": [[1, 3]]
        })
    );
    assert_eq!(branch["before"]["partial"], false);
    assert_eq!(branch["after"]["partial"], true);
    let reasons = branch["after"]["reasons"].to_string();
    assert!(reasons.contains("binary.rs: Binary file"), "{reasons}");
    assert!(
        reasons.contains("unreadable.rs: File contents are not UTF-8"),
        "{reasons}"
    );
    let reasons = branch["after"]["reasons"].as_array().unwrap();
    assert!(!reasons.contains(&json!("Binary file")));
    assert!(!reasons.contains(&json!("File contents are not UTF-8")));
}

#[test]
fn a_binary_asset_does_not_make_branch_coverage_partial() {
    let project = NodeProject::new("branch-asset");
    fs::write(project.root.join("logo.png"), b"\0binary").unwrap();
    project.git(&["add", "--", "logo.png"]);
    project.git(&["commit", "-qm", "add logo"]);

    let committed = audit(&project, "HEAD^", &[]);
    let working = audit(&project, "HEAD^", &["--include-uncommitted"]);

    let coverage = |value: Value| {
        json!([
            value["partial"],
            value["branch"]["after"]["reasons"],
            value["branch"]["touched_files"]["added"]
        ])
    };
    assert_eq!(
        [coverage(committed), coverage(working)],
        [json!([false, [], 1]), json!([false, [], 1])]
    );
}

#[test]
fn a_gitlink_does_not_make_branch_coverage_partial_even_with_a_source_extension() {
    let project = NodeProject::new("branch-gitlink");
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&project.root)
        .output()
        .unwrap();
    assert!(head.status.success());
    let oid = std::str::from_utf8(&head.stdout).unwrap().trim();
    project.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{oid},nested.rs"),
    ]);
    project.git(&["commit", "-qm", "add gitlink"]);

    let value = audit(&project, "HEAD^", &[]);

    assert_eq!(value["partial"], false);
    assert_eq!(value["branch"]["after"]["files_count"], 0);
    assert_eq!(value["branch"]["after"]["reasons"], json!([]));
    assert_eq!(value["branch"]["touched_files"]["added"], 1);
}

#[test]
fn oversized_source_files_are_skipped_in_both_branch_targets() {
    let project = NodeProject::new("branch-bounded");
    let oversized = "x".repeat(1024 * 1024 + 1);
    project.write("committed.rs", &oversized);
    project.git(&["add", "--", "committed.rs"]);
    project.git(&["commit", "-qm", "add large source"]);
    project.write("working.rs", &oversized);

    let committed = audit(&project, "HEAD^", &[]);
    let working = audit(&project, "HEAD^", &["--include-uncommitted"]);

    let evidence = |value: Value| {
        let branch = &value["branch"];
        json!([
            value["partial"],
            branch["after"]["summary"]["measured_production_files"],
            branch["changed_lines"],
            branch["after"]["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|reason| reason
                    .as_str()
                    .is_some_and(|text| text.contains("source limit")))
                .collect::<Vec<_>>()
        ])
    };
    let limit = "File exceeds the 1048576-byte branch source limit";
    let committed_reason = format!("committed.rs: {limit}");
    assert_eq!(
        evidence(committed),
        json!([true, 0, {}, [committed_reason]])
    );
    assert_eq!(
        evidence(working),
        json!([
            true,
            0,
            {},
            [committed_reason, format!("working.rs: {limit}")]
        ])
    );
}

#[test]
fn edited_rename_keeps_target_hunks_and_deleted_lines_do_not_become_findings_scope() {
    let project = NodeProject::new("branch-rename-ranges");
    let original = (0..25)
        .map(|n| format!("fn original_{n}() {{ println!(\"{n}\"); }}\n"))
        .collect::<String>();
    project.write("original.rs", &original);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "source"]);
    project.git(&["checkout", "-qb", "patch"]);
    let path = "renamed file.rs";
    project.git(&["mv", "original.rs", path]);
    project.write(
        path,
        &original
            .replace("fn original_2()", "fn updated_2()")
            .replace("fn original_10() { println!(\"10\"); }\n", ""),
    );
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "rename and edit"]);

    let value = audit(&project, "main", &[]);
    let branch = &value["branch"];

    assert_eq!(branch["touched_files"]["renamed"], 1);
    assert_eq!(
        branch["before"]["selection"]["selected_paths"],
        json!(["original.rs"])
    );
    assert_eq!(
        branch["after"]["selection"]["selected_paths"],
        json!([path])
    );
    assert_eq!(branch["changed_lines"], json!({ (path): [[3, 3]] }));
}

#[test]
fn a_staged_rename_with_the_old_file_restored_is_an_addition_in_the_working_tree() {
    let project = NodeProject::new("branch-recreated-rename");
    project.write("old.rs", CLEAN);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "original"]);
    project.git(&["mv", "old.rs", "copy.rs"]);
    project.write("old.rs", CLEAN);

    let value = audit(&project, "HEAD", &["--include-uncommitted"]);
    let branch = &value["branch"];

    assert_eq!(
        branch["touched_files"],
        json!({
            "before": 0, "after": 1, "shared": 0, "added": 1, "deleted": 0, "modified": 0, "renamed": 0
        })
    );
    assert_eq!(branch["changed_lines"], json!({"copy.rs": [[1, 5]]}));
}

#[test]
fn missing_blob_keeps_file_identity_and_reports_incomplete_patch_coverage() {
    let project = NodeProject::new("branch-missing-blob");
    project.write("shared.rs", CLEAN);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "original"]);
    project.git(&["checkout", "-qb", "feature"]);
    project.write("shared.rs", DIRTY);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "new blob"]);
    let output = std::process::Command::new("git")
        .args(["rev-parse", "main:shared.rs"])
        .current_dir(&project.root)
        .output()
        .unwrap();
    let oid = String::from_utf8(output.stdout).unwrap();
    let (directory, name) = oid.trim().split_at(2);
    fs::remove_file(project.root.join(".git/objects").join(directory).join(name)).unwrap();

    let value = audit(&project, "main", &[]);
    let branch = &value["branch"];

    assert_eq!(branch["touched_files"]["shared"], 1);
    assert_eq!(
        branch["before"]["selection"]["selected_paths"],
        json!(["shared.rs"])
    );
    assert_eq!(branch["before"]["partial"], true);
    assert!(
        branch["before"]["reasons"]
            .to_string()
            .contains("Git blob is missing")
    );
    assert!(
        branch["after"]["reasons"].to_string().contains(
            "Changed-line ranges could not be computed completely and may be incomplete."
        )
    );
    assert_eq!(branch["after"]["summary"]["measured_production_files"], 1);
}

macro_rules! rejects_branch_args {
    ($name:ident, $($args:literal),+) => {
        #[test]
        fn $name() {
            let project = NodeProject::new(stringify!($name));

            let output = project.run(&["slop", $($args),+], "", true);

            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert!(!output.stderr.is_empty());
        }
    };
}

rejects_branch_args!(base_conflicts_with_changed, "--base", "main", "--changed");
rejects_branch_args!(base_conflicts_with_paths, "--base", "main", "file.rs");
rejects_branch_args!(working_tree_requires_base, "--include-uncommitted");
rejects_branch_args!(base_rejects_leading_dash, "--base=--upload-pack");
rejects_branch_args!(base_rejects_empty_value, "--base", "");
rejects_branch_args!(
    base_conflicts_with_preceding_session,
    "--session",
    "S",
    "--base",
    "HEAD"
);
rejects_branch_args!(
    base_conflicts_with_following_session,
    "--base",
    "HEAD",
    "--session",
    "S"
);
rejects_branch_args!(
    working_tree_base_conflicts_with_session,
    "--base",
    "HEAD",
    "--session",
    "S",
    "--include-uncommitted"
);

#[test]
fn branch_rejects_an_unknown_ref() {
    let project = NodeProject::new("branch-unknown-ref");

    let invalid = project.run(&["slop", "--base", "missing-ref"], "", true);

    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("Cannot resolve base ref missing-ref")
    );
}

#[test]
fn clean_branch_json_reports_empty_complete_evidence() {
    let project = NodeProject::new("branch-empty-json");

    let value = audit(&project, "HEAD", &[]);

    assert_eq!(value["partial"], false);
    assert_eq!(value["branch"]["changed_lines"], json!({}));
    assert_eq!(value["branch"]["after"]["selection"]["total_files"], 0);
}

#[test]
fn clean_branch_text_renders_empty_counts() {
    let project = NodeProject::new("branch-empty-text");

    let human = project.run(&["slop", "--base", "HEAD"], "", true);

    assert!(human.status.success());
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(text.contains("0 before, 0 after, 0 shared"));
    assert!(text.contains("Slop evidence (branch)"));
}
