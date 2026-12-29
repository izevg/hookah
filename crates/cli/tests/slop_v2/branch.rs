use super::{NodeProject, Value, fs, json};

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
        branch["after"]["reasons"]
            .to_string()
            .contains("Changed-line ranges may be incomplete")
    );
    assert_eq!(branch["after"]["summary"]["measured_production_files"], 1);
}

#[test]
fn validates_usage_and_reports_an_empty_diff() {
    let project = NodeProject::new("branch-empty");
    for args in [
        vec!["slop", "--base", "main", "--changed"],
        vec!["slop", "--base", "main", "file.rs"],
        vec!["slop", "--include-uncommitted"],
        vec!["slop", "--base=--upload-pack"],
        vec!["slop", "--base", ""],
    ] {
        let output = project.run(&args, "", true);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(!output.stderr.is_empty());
    }
    let invalid = project.run(&["slop", "--base", "missing-ref"], "", true);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("Cannot resolve base ref missing-ref")
    );
    let value = audit(&project, "HEAD", &[]);
    assert_eq!(value["partial"], false);
    assert_eq!(value["branch"]["changed_lines"], json!({}));
    assert_eq!(value["branch"]["after"]["selection"]["total_files"], 0);
    let human = project.run(&["slop", "--base", "HEAD"], "", true);
    assert!(human.status.success());
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(text.contains("0 before, 0 after, 0 shared"));
    assert!(text.contains("Slop evidence (branch)"));
}
