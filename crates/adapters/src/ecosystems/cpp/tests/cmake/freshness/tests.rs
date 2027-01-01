use super::super::tests::BuildTree;
use super::*;

#[test]
fn dependency_words_distinguish_escaped_delimiters_backslashes_and_dollars() {
    let text = "  a$$b $x\tone\\ two h\\#i end\\\\ next x\\\\\\ y \u{2003}z C:\\dir\\";
    let words = split_make_dep_words(text);

    assert_eq!(
        words,
        [
            "a$b",
            "$x",
            "one two",
            "h#i",
            "end\\",
            "next",
            "x\\ y",
            "\u{2003}z",
            "C:\\dir\\"
        ]
    );
}

#[test]
fn windows_executable_matching_accepts_case_and_optional_suffix() {
    let targets = ["UNIT", "unit.exe", "unit.old"].map(|name| windows_target_token(name, "unit"));
    let paths = [
        ("unit", "UNIT.exe"),
        ("unit.exe", "Unit"),
        ("unit", "Unit"),
        ("a", "b"),
    ]
    .map(|(a, b)| windows_executable_path(a, b));

    assert_eq!(targets, [true, true, false]);
    assert_eq!(paths, [true, true, true, false]);
}

#[test]
fn executable_fallback_requires_windows_and_an_extensionless_name() {
    let tree = BuildTree::new();
    let exe = tree.write("unit.exe", "");
    let bare = resolve_existing_executable(&tree.0.join("unit"));
    let other = resolve_existing_executable(&tree.0.join("unit.bin"));

    assert_eq!(bare, cfg!(windows).then_some(exe));
    assert_eq!(other, None);
}

#[test]
fn invalidation_only_removes_regular_objects_and_consumers_inside_the_build() {
    let tree = BuildTree::new();
    let obj = tree.write("build/a.OBJ", "");
    let lib = tree.write("build/lib.a", "");
    let outside = tree.write("source.o", "");
    let build = tree.0.join("build");
    let consumers = BTreeSet::from([lib.clone(), outside.clone(), build.clone()]);

    invalidate_ambiguous_artifacts(&build, &BTreeSet::from([obj.clone()]), &consumers, "unit")
        .unwrap();

    assert!(!obj.exists());
    assert!(!lib.exists());
    assert!(outside.is_file());
    assert!(build.is_dir());
}

#[test]
fn an_unsafe_object_aborts_invalidation_before_consumer_removal() {
    let tree = BuildTree::new();
    let source = tree.write("input.cpp", "");
    let exe = tree.write("unit", "");
    let result = invalidate_ambiguous_artifacts(
        &tree.0,
        &BTreeSet::from([source.clone()]),
        &BTreeSet::from([exe.clone()]),
        "unit",
    );

    assert!(result.unwrap_err().message().contains("unsafe object"));
    assert!(source.exists());
    assert!(exe.exists());
}

#[cfg(unix)]
#[test]
fn a_symlink_can_match_an_artifact_but_cannot_be_removed_as_an_object() {
    let tree = BuildTree::new();
    let obj = tree.write("real.o", "");
    let link = tree.0.join("alias.o");
    std::os::unix::fs::symlink("real.o", &link).unwrap();
    let matched = artifact_matches_abs(&tree.0, "alias.o", &obj);
    let removable = is_safe_removable_object(&tree.0, &link);

    assert!(matched);
    assert!(!removable);
}

#[test]
fn file_change_time_is_available_only_on_unix() {
    let tree = BuildTree::new();
    let meta = fs::metadata(tree.write("a.h", "")).unwrap();

    let changed = metadata_ctime(&meta);

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let since_epoch = changed.unwrap().duration_since(UNIX_EPOCH).unwrap();
        assert_eq!(since_epoch.as_secs(), meta.ctime() as u64);
        assert_eq!(since_epoch.subsec_nanos(), meta.ctime_nsec() as u32);
    }
    #[cfg(not(unix))]
    assert_eq!(changed, None);
}

#[cfg(unix)]
#[test]
fn ancestor_time_excludes_either_root_and_paths_outside_both() {
    let tree = BuildTree::new();
    let root = tree.0.join("src");
    let other = tree.0.join("other");
    let nested = tree.write("src/inc/a.h", "");
    let inside = metadata_ctime(&fs::metadata(root.join("inc")).unwrap()).unwrap();

    let times = [
        ancestor_change_time(&nested, &root, &other),
        ancestor_change_time(&nested, &other, &root),
        ancestor_change_time(&root.join("a.h"), &other, &root),
        ancestor_change_time(&tree.0.join("outside"), &root, &other),
    ];

    assert_eq!(times, [Some(inside), Some(inside), None, None]);
}

#[cfg(unix)]
#[test]
fn raw_parent_traversal_preserves_the_directory_before_normalization() {
    let tree = BuildTree::new();
    let input = tree.write("a.h", "");
    let prefix = tree.0.join("include/generated");
    fs::create_dir_all(&prefix).unwrap();
    let raw = prefix.join("../../a.h");
    let expected = metadata_ctime(&fs::metadata(tree.0.join("include")).unwrap()).unwrap();

    let time = effective_recorded_dep_time(&tree.0, &input, UNIX_EPOCH, &[raw]).unwrap();

    assert_eq!(time.ancestor_ctime, Some(expected));
}

#[cfg(unix)]
#[test]
fn symlink_check_accumulates_changes_and_counts_hops_on_later_components() {
    use std::os::unix::fs::symlink;
    let tree = BuildTree::new();
    tree.write("real/a.h", "");
    symlink("real", tree.0.join("include")).unwrap();
    symlink("middle", tree.0.join("real/link")).unwrap();
    symlink("a.h", tree.0.join("real/middle")).unwrap();
    let path = tree.0.join("include/link");

    let bounded = latest_symlink_change_bounded(&path, 38);
    let recorded = effective_recorded_dep_time(&tree.0, &path, UNIX_EPOCH, &[]).unwrap();

    assert_eq!(bounded, SymlinkCheck::DepthLimitExceeded);
    assert!(recorded.symlink_time.unwrap() > UNIX_EPOCH);
    assert!(recorded.definite_time >= recorded.symlink_time.unwrap());
}
