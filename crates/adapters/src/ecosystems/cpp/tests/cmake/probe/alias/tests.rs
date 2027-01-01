use super::super::{ObjectDepProbeCache, tests::Dir};
use super::*;

#[test]
fn clean_direct_hit_skips_probe_and_caches_only_project_sources() -> std::io::Result<()> {
    let dir = Dir::new()?;
    let header = dir.0.join("main.h");
    fs::write(&header, "#pragma once\n#include <vector>\n")?;
    let key = canonical_key(&header);
    let deps = BTreeMap::from([
        (key.clone(), vec![header]),
        (PathBuf::from("external.h"), vec![]),
    ]);
    let mut cache = ObjectDepProbeCache::default();

    assert!(!cache.direct_hit_needs_alias_probe(&dir.0, &deps, &key));
    assert_eq!(cache.include_scan, HashMap::from([(key, false)]));
    Ok(())
}

#[test]
fn another_dependency_with_the_same_basename_requires_a_probe() -> std::io::Result<()> {
    let dir = Dir::new()?;
    let deps = BTreeMap::from([(PathBuf::from("external/main.h"), vec![])]);
    assert!(ObjectDepProbeCache::default().direct_hit_needs_alias_probe(
        &dir.0,
        &deps,
        &dir.0.join("main.h")
    ));
    Ok(())
}

#[test]
fn filename_case_follows_the_platform() {
    let name = Some(OsStr::new("Main.h"));
    assert!(same_file_name(name, name));
    assert_eq!(
        same_file_name(name, Some(OsStr::new("main.h"))),
        cfg!(windows)
    );
    assert!(!same_file_name(name, Some(OsStr::new("main.cc"))));
    assert!(!same_file_name(None, None));
}

#[test]
fn transitive_project_source_with_spliced_include_requires_a_probe() -> std::io::Result<()> {
    let dir = Dir::new()?;
    let source = dir.0.join("main.cpp");
    fs::write(&source, "%: inc\\ \t\r\nlud\\\ne/**/\"../other.h\"")?;
    let deps = BTreeMap::from([(canonical_key(&source), vec![source])]);
    assert!(ObjectDepProbeCache::default().direct_hit_needs_alias_probe(
        &dir.0,
        &deps,
        &dir.0.join("main.h")
    ));
    Ok(())
}

#[test]
fn splicing_preserves_ordinary_backslashes_and_bare_carriage_returns() {
    assert_eq!(
        splice_line_continuations("λ\\\nx\\ \t\r\ny\\\rz\\q\\ "),
        "λxy\\\rz\\q\\ "
    );
}

#[test]
fn comment_stripping_preserves_literals_numeric_separators_and_newlines() {
    let input = "λ/* x */x/2 + 1'234.5_f; // end\n\"\\\"//\" '\\''// eof";
    assert_eq!(
        strip_comments_preserving_literals(input).as_deref(),
        Some("λ x/2 + 1'234.5_f; \n\"\\\"//\" '\\''")
    );
}

#[test]
fn digits_inside_identifiers_do_not_start_numeric_literals() {
    assert_eq!(
        strip_comments_preserving_literals("id2'/'/*ok*/").as_deref(),
        Some("id2'/' ")
    );
    assert_eq!(
        strip_comments_preserving_literals("x 12'000").as_deref(),
        Some("x 12'000")
    );
}

#[test]
fn raw_literals_hide_multiline_directives_and_preserve_following_code() {
    let input = "R\"(//)\" L R\"tag(\n#include HEADER\n)tag\" + u8R\"(a)\";";
    assert_eq!(
        strip_comments_preserving_literals(input).as_deref(),
        Some("\"\" L \"\" + u8\"\";")
    );
}

#[test]
fn raw_delimiters_are_bounded_and_prefixes_must_start_at_token_boundaries() {
    assert_eq!(raw_string_opener(br#"R"1234567890123456("#, 0), Some(18));
    assert_eq!(raw_string_opener(br#"R"12345678901234567("#, 0), None);
    assert_eq!(raw_string_opener(br#"R"bad tag("#, 0), None);
    assert_eq!(raw_string_opener(br#"R"unfinished"#, 0), None);
    assert_eq!(raw_string_opener(br#"R_(x)"#, 0), None);
    assert_eq!(raw_string_opener(br#"x"("#, 0), None);
    assert_eq!(raw_string_opener(br#"LR"("#, 1), Some(3));
    assert_eq!(raw_string_opener(br#" uR"("#, 2), Some(4));
    assert_eq!(raw_string_opener(br#"u8R"("#, 2), Some(4));
    assert_eq!(raw_string_opener(br#"idR"("#, 2), None);
    assert_eq!(raw_string_opener(br#"_LR"("#, 2), None);
    assert_eq!(raw_string_opener(br#"xu8R"("#, 3), None);
}

fn needs_probe(source: &str) -> bool {
    let root = Path::new("project");
    source_has_alias_include(source, &root.join("src"), root, root)
}

#[test]
fn ordinary_directives_and_commented_includes_are_safe() {
    assert!(!needs_probe(
        " \t# define VALUE 3\n# pragma once\n#\n%:%:include BAD\n// #include BAD\n#include \"local.h\"\n# include_next <foo.h>"
    ));
}

#[test]
fn ambiguous_directives_and_malformed_literals_require_a_probe() {
    assert!(needs_probe("??/"));
    assert!(needs_probe("??="));
    assert!(needs_probe("#unknown"));
    assert!(needs_probe("#include HEADER"));
    assert!(needs_probe("#include \"foo\" MORE"));
    assert!(needs_probe("#include <>"));
    assert!(needs_probe("#include <dir\\foo>"));
    assert!(needs_probe("#import <../foo>"));
    assert!(needs_probe("/*/"));
    assert!(needs_probe("\"a\nb\""));
    assert!(needs_probe("'x"));
}

#[cfg(unix)]
#[test]
fn include_aliases_are_checked_relative_to_source_and_project_roots() -> std::io::Result<()> {
    let dir = Dir::new()?;
    let src = dir.0.join("src");
    fs::create_dir(&src)?;
    std::os::unix::fs::symlink("target", src.join("local"))?;
    std::os::unix::fs::symlink("target", dir.0.join("shared"))?;

    assert!(source_has_alias_include(
        "#include <local/a.h>",
        &src,
        &dir.0,
        &dir.0
    ));
    assert!(source_has_alias_include(
        "#include \"shared/a.h\"",
        &src,
        &dir.0,
        &dir.0
    ));
    assert!(include_path_has_symlink(
        Path::new("shared/a.h"),
        &src,
        &dir.0,
        &src
    ));
    assert!(include_path_has_symlink(
        &src.join("local/a.h"),
        &src,
        &dir.0,
        &dir.0
    ));
    assert!(!source_has_alias_include(
        "#include \"clean.h\"",
        &src,
        &dir.0,
        &dir.0
    ));
    Ok(())
}
