use super::{CLEAN, DIRTY, NodeProject, Value, audit, fs, json};

fn recreated_source(action: &[&str]) -> Value {
    let project = NodeProject::new("branch-recreated-source");
    project.write("old.rs", CLEAN);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "original"]);
    project.git(action);
    project.write("old.rs", DIRTY);
    audit(&project, "HEAD", &["--include-uncommitted"])
}

#[test]
fn staged_removal_with_edited_recreation_uses_exact_target_hunks() {
    let value = recreated_source(&["rm", "old.rs"]);

    assert_eq!(value["partial"], false);
    assert_eq!(value["branch"]["touched_files"]["modified"], 1);
    assert_eq!(
        value["branch"]["changed_lines"],
        json!({"old.rs": [[4, 4]]})
    );
}

#[test]
fn staged_rename_with_edited_recreation_records_a_hunk_and_an_addition() {
    let value = recreated_source(&["mv", "old.rs", "new.rs"]);

    assert_eq!(value["partial"], false);
    assert_eq!(value["branch"]["touched_files"]["modified"], 1);
    assert_eq!(value["branch"]["touched_files"]["added"], 1);
    assert_eq!(
        value["branch"]["changed_lines"],
        json!({"new.rs": [[1, 5]], "old.rs": [[4, 4]]})
    );
}

#[test]
fn working_tree_comparison_preserves_index_with_stale_stat_and_staged_edits() {
    let project = NodeProject::new("branch-index-isolation");
    project.write("clean.rs", CLEAN);
    project.git(&["add", "clean.rs"]);
    project.git(&["commit", "-qm", "clean source"]);
    project.write("staged.rs", DIRTY);
    project.git(&["add", "staged.rs"]);
    let stale = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_577_836_800);
    fs::File::open(project.root.join("clean.rs"))
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(stale))
        .unwrap();
    let index = project.root.join(".git/index");
    let before = fs::read(&index).unwrap();
    let metadata = fs::metadata(&index).unwrap();

    let value = audit(&project, "HEAD", &["--include-uncommitted"]);
    let after = fs::read(&index).unwrap();
    let after_metadata = fs::metadata(&index).unwrap();

    assert_eq!(before, after);
    assert_eq!(
        metadata.modified().unwrap(),
        after_metadata.modified().unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(metadata.ino(), after_metadata.ino());
    }
    assert_eq!(
        value["branch"]["after"]["selection"]["selected_paths"],
        json!(["staged.rs"])
    );
    assert_eq!(value["branch"]["touched_files"]["modified"], 0);
}

fn text_changes_under_git_settings(config: impl FnOnce(&NodeProject)) -> Value {
    let project = NodeProject::new("branch-text-patch");
    project.write("app.ts", "export const item: unknown = 1;\n");
    project.write("mode.ts", "export const mode = true;\n");
    project.write("old.ts", "export const rename = true;\n");
    project.write(
        "shorter.ts",
        "export const keep = true;\nexport const remove = true;\n",
    );
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "original"]);
    project.write("app.ts", "export const item: any = 1;\n");
    project.write("shorter.ts", "export const keep = true;\n");
    project.git(&["add", "-A"]);
    project.git(&["mv", "old.ts", "new.ts"]);
    project.git(&["update-index", "--chmod=+x", "mode.ts"]);
    project.git(&["commit", "-qm", "edited tree"]);
    config(&project);
    audit(&project, "HEAD^", &[])
}

#[test]
fn tiny_big_file_threshold_keeps_text_hunks() {
    let value = text_changes_under_git_settings(|project| {
        project.git(&["config", "core.bigFileThreshold", "1"])
    });

    assert_eq!(value["partial"], false);
    assert_eq!(
        value["branch"]["changed_lines"],
        json!({"app.ts": [[1, 1]]})
    );
    assert_eq!(value["branch"]["touched_files"]["renamed"], 1);
    assert_eq!(value["branch"]["touched_files"]["modified"], 3);
}

#[test]
fn disabled_diff_attribute_keeps_text_hunks() {
    let value =
        text_changes_under_git_settings(|project| project.write(".gitattributes", "*.ts -diff\n"));

    assert_eq!(value["partial"], false);
    assert_eq!(
        value["branch"]["changed_lines"],
        json!({"app.ts": [[1, 1]]})
    );
    assert_eq!(value["branch"]["touched_files"]["renamed"], 1);
    assert_eq!(value["branch"]["touched_files"]["modified"], 3);
}

#[test]
fn non_source_text_has_no_changed_ranges_with_or_without_staging() {
    let project = NodeProject::new("branch-non-source");
    project.write("second.txt", "first\nsecond\n");

    let untracked = audit(&project, "HEAD", &["--include-uncommitted"]);
    project.git(&["add", "second.txt"]);
    let staged = audit(&project, "HEAD", &["--include-uncommitted"]);

    assert_eq!(untracked["branch"]["changed_lines"], json!({}));
    assert_eq!(untracked["branch"], staged["branch"]);
}
