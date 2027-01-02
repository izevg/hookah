use super::*;

#[test]
fn alias_cache_adds_the_unselected_tu_once_and_clears_after_use() {
    let dir = Dir::new("aliases");
    let tu = dir.write("main.cpp", "");
    let header = dir.write("main.h", "");
    let cache = TargetAliasCache::default();
    let mut tool = dir.tool(CLANG_TIDY, CheckKind::Lint);
    tool.command.args = vec![Arg::Literal("main.cpp".into())];
    cache.record(
        &dir.0,
        &tu,
        &["main.h".into()],
        TidyHeaderFilterMode::OnlyCoveredAndTu,
        vec![],
    );

    assert_eq!(
        cache.lookup_for_tool(&tool).aliases,
        [
            (canonical_key(&header), PathBuf::from("main.h")),
            (canonical_key(&tu), PathBuf::from("main.cpp")),
        ]
    );
    cache.clear_for_tool(&tool);
    assert!(cache.lookup_for_tool(&tool).aliases.is_empty());
}

#[test]
fn dash_prefixed_tu_requires_a_separator_and_empty_paths_are_rejected() {
    let dir = Dir::new("last-arg");
    let tool = dir.tool(CLANG, CheckKind::Typecheck);
    let path = |args: &[&str]| {
        let literals = args.iter().map(|s| Arg::Literal((*s).into())).collect();
        tu_path_from_tool(&literal_tool(&tool, &dir.0, literals))
    };

    assert_eq!(path(&[""]), None);
    assert_eq!(path(&["-Wall"]), None);
    assert_eq!(path(&["--", "-a.cpp"]), Some(dir.0.join("-a.cpp")));
}

#[test]
fn header_filter_preserves_custom_and_unrestricted_project_scopes() {
    let dir = Dir::new("filter-modes");
    let header = dir.write("a.h", "");
    let source = dir.write("a.cpp", "");
    dir.bin("clang++");
    dir.write(
        "compile_commands.json",
        &serde_json::json!([
            {"directory":dir.0, "file":source, "arguments":["clang++","a.cpp"]}
        ])
        .to_string(),
    );
    let runner = FixedDepRunner(format!(". {}\n", header.display()), header);
    let aliases = TargetAliasCache::default();
    let services = TidyServices {
        caches: CppCaches {
            aliases: Some(&aliases),
            ..CppCaches::default()
        },
        probe_runner: Some(&runner),
    };
    for pattern in [".*", "user-pattern", "''"] {
        dir.write(".clang-tidy", &format!("HeaderFilterRegex: {pattern}"));

        let spec = specialize_tidy_with_services(
            &dir.project(),
            &dir.host_with_bin(),
            &dir.tool(CLANG_TIDY, CheckKind::Lint),
            &["a.h".into()],
            &services,
        );

        let tool = &spec.commands[0].tool;
        let args = tool.command.expand_args(&[]);
        let filter = args[2].strip_prefix("--header-filter=").unwrap();
        let mode = aliases.lookup_for_tool(tool).filter_mode;
        if pattern == ".*" {
            assert_eq!(filter, ".*");
        } else {
            assert!(filter.contains(r"a\.h"));
            assert_eq!(filter.contains("user-pattern"), pattern == "user-pattern");
        }
        assert_eq!(
            mode == TidyHeaderFilterMode::OnlyCoveredAndTu,
            pattern == "''"
        );
    }
}

#[test]
fn ctest_specialization_requires_the_ordered_barrier() {
    let dir = Dir::new("ctest");
    let result = specialize_with_coverage(
        &dir.project(),
        &dir.host_with_bin(),
        &dir.tool(CTEST, CheckKind::Test),
        &["a.cpp".into()],
        CppCaches::default(),
    );

    assert!(result.commands.is_empty());
    assert_eq!(result.skipped[0].targets, ["a.cpp"]);
    assert!(result.skipped[0].reason.contains("ordered build"));
}

#[test]
fn semantic_tools_group_repeated_targets_in_first_seen_order_after_rejection() {
    let dir = Dir::new("group-order");
    dir.bin("clang++");
    let rows = ["a.cc", "b.cc", "bad.cc"].map(|file| {
        let input = if file == "bad.cc" { "wrong.cc" } else { file };
        serde_json::json!({"directory":dir.0,"file":file,"arguments":["clang++",input]})
    });
    dir.write(
        "build/compile_commands.json",
        &serde_json::json!(rows).to_string(),
    );
    let targets = ["bad.cc", "b.cc", "bad.cc", "a.cc", "b.cc"].map(String::from);

    for (name, kind) in [(CLANG, CheckKind::Typecheck), (CLANG_TIDY, CheckKind::Lint)] {
        let spec = specialize_with_coverage(
            &dir.project(),
            &dir.host_with_bin(),
            &dir.tool(name, kind),
            &targets,
            CppCaches::default(),
        );

        assert_eq!(spec.commands.len(), 2, "{name}");
        assert_eq!(spec.commands[0].covered, ["b.cc"]);
        assert_eq!(spec.commands[1].covered, ["a.cc"]);
        assert_eq!(spec.skipped.len(), 1);
        assert_eq!(spec.skipped[0].targets, ["bad.cc"]);
    }
}

#[test]
fn shared_skip_reasons_group_distinct_targets_only() {
    let mut skipped = vec![];
    push_skipped(&mut skipped, "a.h".into(), "missing".into());
    push_skipped(&mut skipped, "b.h".into(), "missing".into());
    push_skipped(&mut skipped, "a.h".into(), "missing".into());
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].targets, ["a.h", "b.h"]);
}

#[test]
fn polyscan_excludes_nested_build_outputs_and_unsupported_inputs() {
    let dir = Dir::new("nested");
    dir.write("child/.hookah.toml", "[cpp]\nbuild_dir = \"out\"\n");
    dir.write("child/out/generated.cpp", "");
    dir.write("child/source.cpp", "");
    let tool = dir.tool(ExternalSlopEngine::Polyscan.name(), CheckKind::Slop);
    let spec = specialize_with_coverage(
        &dir.project(),
        &dir.host_with_bin(),
        &tool,
        &[
            ".".into(),
            "readme.md".into(),
            "child/out/generated.cpp".into(),
            "child/source.cpp".into(),
        ],
        CppCaches::default(),
    );

    assert_eq!(spec.commands.len(), 1);
    assert_eq!(spec.commands[0].covered, ["child/source.cpp"]);
    assert_eq!(
        spec.commands[0].tool.command.expand_args(&[]),
        ["child/source.cpp"]
    );
}

#[test]
fn polyscan_keeps_sources_when_the_project_is_inside_a_parent_build_directory() {
    let dir = Dir::new("parent-build");
    dir.write(".hookah.toml", "[cpp]\nbuild_dir = \"out\"\n");
    dir.write("out/project/src/main.cpp", "");
    let project = Project {
        root: dir.0.join("out/project"),
        ..dir.project()
    };
    let tool = dir.tool(ExternalSlopEngine::Polyscan.name(), CheckKind::Slop);

    let spec = specialize_with_coverage(
        &project,
        &dir.host_with_bin(),
        &tool,
        &["src/main.cpp".into()],
        CppCaches::default(),
    );

    assert_eq!(spec.commands.len(), 1);
    assert_eq!(spec.commands[0].covered, ["src/main.cpp"]);
}

#[test]
fn other_slop_engines_keep_the_original_targets() {
    let dir = Dir::new("other-engine");
    let tool = dir.tool("other", CheckKind::Slop);
    let spec = specialize_with_coverage(
        &dir.project(),
        &dir.host_with_bin(),
        &tool,
        &[".".into()],
        CppCaches::default(),
    );

    assert_eq!(spec.commands[0].covered, ["."]);
}

#[test]
fn relative_database_is_normalized_for_one_run_and_removed_afterwards() {
    let dir = Dir::new("relative-db");
    let tu = dir.write("a.cc", "");
    let original = dir.write(
        "build/compile_commands.json",
        r#"[{"directory":".","file":"../a.cc","arguments":["clang++","../a.cc"]}]"#,
    );
    let spec = specialize_with_coverage(
        &dir.project(),
        &dir.host_with_bin(),
        &dir.tool(CLANG_TIDY, CheckKind::Lint),
        &["a.cc".into()],
        CppCaches::default(),
    );
    let tool = &spec.commands[0].tool;
    let db = tidy_db_dir_from_args(&tool.command.args).unwrap();
    let cache = project_cache_dir(&dir.0).unwrap();
    assert_eq!(db.parent(), Some(cache.as_path()));
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(db.join("compile_commands.json")).unwrap())
            .unwrap();
    assert_eq!(
        json[0]["directory"],
        dir.0.join("build").to_string_lossy().as_ref()
    );
    assert_eq!(json[0]["file"], tu.to_string_lossy().as_ref());

    cleanup_tidy_db(&dir.0, tool);

    assert!(!db.exists());
    assert!(original.is_file());
    fs::remove_dir(cache).unwrap();
}

#[test]
fn temporary_name_outside_cache_does_not_authorize_cleanup() {
    let dir = Dir::new("external-db");
    let file = dir.write("tidy-db-manual/compile_commands.json", "[]");
    let mut tool = dir.tool(CLANG_TIDY, CheckKind::Lint);
    tool.command.args = vec![
        Arg::Literal("-p".into()),
        Arg::Literal(dir.0.join("tidy-db-manual").to_string_lossy().into_owned()),
    ];

    cleanup_tidy_db(&dir.0, &tool);

    assert!(file.exists());
    fs::remove_dir(project_cache_dir(&dir.0).unwrap()).unwrap();
}

#[test]
fn source_with_one_spelling_does_not_require_dump_config() {
    let dir = Dir::new("single");
    dir.write("a.cc", "");
    let build = dir.0.join("build");
    dir.write(
        "build/compile_commands.json",
        &serde_json::json!([
            {"directory": build, "file": "../a.cc", "arguments": ["clang++", "../a.cc"]}
        ])
        .to_string(),
    );
    let mut tool = dir.tool(CLANG_TIDY, CheckKind::Lint);
    tool.command.timeout = Duration::ZERO;
    tool.command.program = dir
        .write("fake-tidy", "unavailable")
        .to_string_lossy()
        .into_owned();

    let spec = specialize_with_coverage(
        &dir.project(),
        &dir.host_with_bin(),
        &tool,
        &["a.cc".into()],
        CppCaches::default(),
    );

    assert_eq!(spec.commands[0].covered, ["a.cc"]);
    assert_eq!(
        tidy_db_dir_from_args(&spec.commands[0].tool.command.args),
        Some(build)
    );
}

#[cfg(unix)]
fn partial_probe_context(name: &str, kind: CheckKind) -> TargetRunContext {
    let dir = Dir::new("partial");
    let header = dir.write("a.h", "");
    let source = dir.write("a.cpp", "#include \"a.h\"");
    let script = format!(
        "#!/bin/sh\nprintf '%s' '\n#include \"{0}\" /* clang -E -dI */\n# 1 \"{1}\"\n# 1 \"{0}\" 1\n'\nexit 1\n",
        header.display(),
        source.display()
    );
    fs::write(dir.bin("clang++"), script).unwrap();
    dir.write(
        "build/compile_commands.json",
        &serde_json::json!([
            {"directory": dir.0, "file": source, "arguments": ["clang++", "a.cpp"]}
        ])
        .to_string(),
    );
    let aliases = TargetAliasCache::default();
    let spec = specialize_with_coverage(
        &dir.project(),
        &dir.host_with_bin(),
        &dir.tool(name, kind),
        &["a.cpp".into(), "a.h".into(), "a.h".into()],
        CppCaches {
            aliases: Some(&aliases),
            ..CppCaches::default()
        },
    );

    assert_eq!(spec.commands.len(), 1);
    assert_eq!(spec.commands[0].covered, ["a.cpp", "a.h"]);
    aliases.lookup_for_tool(&spec.commands[0].tool)
}

#[cfg(unix)]
#[test]
fn clang_groups_uncertified_headers_once_with_the_source() {
    let ctx = partial_probe_context(CLANG, CheckKind::Typecheck);
    assert_eq!(ctx.uncertified_targets, ["a.h"]);
    assert_eq!(ctx.aliases.len(), 2);
}

#[cfg(unix)]
#[test]
fn tidy_groups_uncertified_headers_once_with_the_source() {
    let ctx = partial_probe_context(CLANG_TIDY, CheckKind::Lint);
    assert_eq!(ctx.uncertified_targets, ["a.h"]);
    assert_eq!(ctx.aliases.len(), 2);
}
