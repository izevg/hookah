use super::*;

#[test]
fn a_lone_exclamation_mark_is_a_literal_ignore_pattern() {
    let dir = Dir::new("literal-bang");
    dir.write(".clang-format-ignore", "!\n");

    assert!(is_format_ignored(&dir.0, "!"));
    assert!(!is_format_ignored(&dir.0, "!file.cpp"));
}

#[test]
fn formatting_skips_empty_and_duplicate_paths_but_preserves_hash_names() {
    let dir = Dir::new("hash");
    dir.write(".clang-format-ignore", "\n#file.cpp\n");
    let tool = dir.tool(CLANG_FORMAT, CheckKind::Format);
    let spec = specialize_format(
        &dir.project(),
        &tool,
        &["".into(), "#file.cpp".into(), "./#file.cpp".into()],
    );

    assert_eq!(spec.commands.len(), 1);
    assert_eq!(spec.commands[0].covered, ["#file.cpp"]);
}

#[cfg(unix)]
#[test]
fn absolute_ignores_match_either_spelling_but_not_unrelated_symlinks() {
    let dir = Dir::new("absolute");
    let file = dir.write("real.cc", "");
    let alias = dir.0.join("alias.cc");
    std::os::unix::fs::symlink(&file, &alias).unwrap();

    dir.write(".clang-format-ignore", &file.to_string_lossy());
    assert!(is_format_ignored(&dir.0, "alias.cc"));
    dir.write(".clang-format-ignore", &alias.to_string_lossy());
    assert!(is_format_ignored(&dir.0, "alias.cc"));
    dir.write(".clang-format-ignore", "/unrelated.cc");
    assert!(!is_format_ignored(&dir.0, "alias.cc"));
}

#[test]
fn relative_ignore_patterns_skip_empty_and_dot_segments() {
    let dir = Dir::new("relative-segments");
    dir.write(".clang-format-ignore", "src//./generated/*.cpp\n");

    assert!(is_format_ignored(&dir.0, "src/generated/a.cpp"));
    assert!(!is_format_ignored(&dir.0, "src/a.cpp"));
}

#[test]
fn drive_letters_require_windows_mode_and_an_absolute_root() {
    assert_eq!(
        normalize_ignore_pattern_for(r"C:\src\*.cc", true),
        (true, "C:/src/*.cc".into())
    );
    assert!(!normalize_ignore_pattern_for("C:/src", false).0);
    assert!(!normalize_ignore_pattern_for("C:src", true).0);
    assert!(!normalize_ignore_pattern_for("C", true).0);
    assert!(!normalize_ignore_pattern_for("ab/src", true).0);
    assert!(!normalize_ignore_pattern_for("9:/src", true).0);
    assert!(normalize_ignore_pattern_for("/src", false).0);
}

#[test]
fn recursive_globs_and_negated_ranges_preserve_segment_boundaries() {
    let pattern = "**/file?[!a-c].cc";
    assert!(glob_match_path(pattern, "file1d.cc"));
    assert!(glob_match_path(pattern, "a/b/file1z.cc"));
    assert!(!glob_match_path(pattern, "a/b/file1b.cc"));
    assert!(!glob_match_path(pattern, "a/b/file12z.cc"));
}

#[test]
fn incomplete_classes_are_literal_and_closing_brackets_can_be_members() {
    assert!(glob_match_segment("[a-", "[a-"));
    assert!(glob_match_segment("x[", "x["));
    assert!(glob_match_segment("[]a]", "]"));
    assert!(glob_match_segment("[a-]", "-"));
    assert!(!glob_match_segment("[!a]", "a"));
}
