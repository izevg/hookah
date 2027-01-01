use super::*;

#[test]
fn empty_and_null_header_filters_are_unset() {
    for scalar in ["''", "null", "~"] {
        let meta = parse_clang_tidy_meta(&format!("HeaderFilterRegex: {scalar}"));
        assert_eq!(meta.header_filter, None, "{scalar}");
    }
}

#[test]
fn dump_preserves_block_arguments_across_comments_and_empty_lines() {
    let dump = "---\nHeaderFilterRegex: .*\nExtraArgsBefore: # pre\n  - -Wall\n# next\n  - -Iinc\nExtraArgs:\n  - -g\n\n  -\n  - -O2\n...";
    let config = parse_dumped_tidy_config(dump).unwrap();

    assert_eq!(config.header_filter, EffectiveHeaderFilter::All);
    assert_eq!(config.extra_args_before, ["-Wall", "-Iinc"]);
    assert_eq!(config.extra_args, ["-g", "", "-O2"]);
    assert_eq!(config.raw_fingerprint.as_deref(), Some(dump));
}

#[test]
fn malformed_list_items_and_trailing_flow_text_invalidate_the_dump() {
    assert!(parse_dumped_tidy_config("HeaderFilterRegex: ''\nExtraArgs:\n  -oops").is_none());
    assert!(parse_dumped_tidy_config("HeaderFilterRegex: ''\nExtraArgs: [-O] junk").is_none());
    assert!(parse_dumped_tidy_config("HeaderFilterRegex: ''\nExtraArgs: -O").is_none());
}

#[test]
fn closed_flow_sequences_do_not_accept_nested_items() {
    let config = parse_dumped_tidy_config(
        r#"HeaderFilterRegex: # empty
ExtraArgsBefore: ['-Da,b', "-Dx=\"]", -Iinc] # options
  - ignored
ExtraArgs: [ -g, "-D\x41\u03bb\U00000042" ]
  - ignored"#,
    )
    .unwrap();

    assert_eq!(config.header_filter, EffectiveHeaderFilter::Empty);
    assert_eq!(config.extra_args_before, ["-Da,b", "-Dx=\"]", "-Iinc"]);
    assert_eq!(config.extra_args, ["-g", "-DAλB"]);
}

#[test]
fn fallback_mapping_keeps_nested_fields_and_quoted_commas_together() {
    let meta = parse_clang_tidy_meta(
        r#"{ExtraArgs: [-O2, "-Dstr=\"a,b\""], Checks: {a: b, c: d}, HeaderFilterRegex: 'a,b', InheritParentConfig: true}"#,
    );

    assert_eq!(meta.extra_args, ["-O2", "-Dstr=\"a,b\""]);
    assert_eq!(meta.header_filter.as_deref(), Some("a,b"));
    assert!(meta.inherit_parent);
}

#[test]
fn fallback_block_lists_use_minimum_content_indent_and_ignore_unrelated_lines() {
    let meta = parse_clang_tidy_meta(
        "---\n  ExtraArgsBefore:\n    - -Werror\n# gap\n    - -Iinc\n  ExtraArgs: # after\n    - -O2\n\n    -oops\n    - -g\n  HeaderFilterRegex: src#1 #comment\n...",
    );

    assert_eq!(meta.header_filter.as_deref(), Some("src#1"));
    assert_eq!(meta.extra_args_before, ["-Werror", "-Iinc"]);
    assert_eq!(meta.extra_args, ["-O2", "-g"]);
}

#[test]
fn unindented_comments_and_empty_lines_do_not_terminate_argument_lists() {
    let meta = parse_clang_tidy_meta("ExtraArgs:\n  - -O2\n# gap\n  - -g\n\n  - -Wall");
    assert_eq!(meta.extra_args, ["-O2", "-g", "-Wall"]);
}

#[test]
fn merged_header_filters_are_grouped_sorted_and_unique() {
    let filters = BTreeSet::from(["z$".into(), "^a".into()]);
    assert_eq!(merge_header_filters(&filters).as_deref(), Some("(^a|z$)"));
}

fn config_key() -> TidyConfigKey {
    TidyConfigKey {
        tu_dir: "src".into(),
        program: CLANG_TIDY.into(),
        stamps: vec![],
        effective_env: vec![],
    }
}

#[test]
fn successful_configs_are_reused_only_for_the_same_environment() {
    let cache = TidyConfigCache::default();
    let config = parse_dumped_tidy_config("HeaderFilterRegex: src").unwrap();
    cache.insert(config_key(), config.clone());
    let changed = TidyConfigKey {
        effective_env: vec![("MODE".into(), "test".into())],
        ..config_key()
    };

    assert_eq!(cache.get(&config_key()), Some(config));
    assert_eq!(cache.get(&changed), None);
}

#[test]
fn failures_are_reused_only_within_one_request() {
    let cache = RequestTidyFailureCache::default();
    cache.insert(config_key(), "timeout".into());
    assert_eq!(cache.get(&config_key()).as_deref(), Some("timeout"));
    cache.clear();
    assert_eq!(cache.get(&config_key()), None);
}

#[test]
fn config_stamps_cover_both_names_and_ancestor_directories_nearest_first() {
    let dir = Dir::new("stamps");
    let parent = dir.write(".clang-tidy", "");
    let local = dir.write("src/_clang-tidy", "");
    let configs = collect_clang_tidy_configs(&dir.0, &dir.0.join("src/a.cc"));

    assert!(configs.starts_with(&[local, parent]));
}

#[test]
fn explicit_relative_program_is_checked_even_without_search_directories() {
    let path = "./Cargo.toml";
    assert_eq!(
        resolve_nonempty_tidy_program(path, &[]),
        Some(PathBuf::from(path))
    );
}

#[test]
fn empty_stub_is_not_a_real_program() {
    let dir = Dir::new("stub");
    let stub = dir.bin(CLANG_TIDY);
    assert_eq!(
        resolve_nonempty_tidy_program(stub.to_str().unwrap(), &[]),
        None
    );
}

#[test]
fn expired_dump_deadline_reports_timeout() {
    let dir = Dir::new("timeout");
    let result = query_clang_tidy_dump_config(
        Path::new("unused"),
        &dir.0.join("a.cc"),
        &dir.0,
        vec![],
        DUMP_CONFIG_TIMEOUT,
        Some(Instant::now()),
    );
    assert!(result.is_err_and(|s| s.contains("timed out")));
}

#[cfg(unix)]
#[test]
fn diagnostic_on_stderr_invalidates_an_otherwise_valid_dump() {
    let dir = Dir::new("invalid");
    let program = dir.bin(CLANG_TIDY);
    fs::write(
        &program,
        "#!/bin/sh\necho 'HeaderFilterRegex: .*'\necho 'Error parsing .clang-tidy' >&2\n",
    )
    .unwrap();

    let result = query_clang_tidy_dump_config(
        &program,
        &dir.0.join("a.cc"),
        &dir.0,
        vec![],
        DUMP_CONFIG_TIMEOUT,
        None,
    );
    assert!(result.is_err_and(|s| s.contains("invalid .clang-tidy")));
}

#[test]
fn only_multiple_spelling_directories_require_consistent_source_configs() {
    let dir = Dir::new("spellings");
    let file = dir.write("src/a.cc", "");
    let alias = dir.write("view/a.cc", "");
    dir.write("src/.clang-tidy", "HeaderFilterRegex: src");
    dir.write("view/.clang-tidy", "HeaderFilterRegex: view");
    let host = dir.host_with_bin();
    let tool = dir.tool(CLANG_TIDY, CheckKind::Lint);
    let ctx = TidyConfigLookup {
        project_root: &dir.0,
        tool: &tool,
        host: &host,
        path_dirs: &[],
        tidy_configs: None,
        request_failures: None,
        budget: None,
    };
    let group = TidyGroup {
        tu_path: file.clone(),
        entry_dir: dir.0.clone(),
        entry: CompileEntry {
            file: file.clone(),
            directory: dir.0.clone(),
            directory_was_relative: false,
            arguments: vec![],
        },
        spellings: vec![file, alias],
        covered: vec![],
        header_filters: BTreeSet::new(),
        uncertified_targets: vec![],
    };
    assert!(resolve_tidy_header_plan(&group, &ctx).is_err_and(|err| err.contains("conflicting")));
    dir.write("view/.clang-tidy", "HeaderFilterRegex: src");
    assert!(resolve_tidy_header_plan(&group, &ctx).is_ok());
}
