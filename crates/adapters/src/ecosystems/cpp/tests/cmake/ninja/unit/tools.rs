use super::super::unit::{Fixture, ToolRunner, successful_output};
use super::*;

#[test]
fn ninja_tool_arguments_select_a_nondefault_manifest_by_filename() {
    let build = Path::new("build with spaces");
    let manifest = build.join("build-debug.ninja");

    let args = ninja_tool_args(build, &manifest, "compdb");

    assert_eq!(
        args,
        [
            "-C",
            "build with spaces",
            "-f",
            "build-debug.ninja",
            "-t",
            "compdb"
        ]
        .map(|arg| Arg::Literal(arg.into()))
    );
}

#[test]
fn dependency_query_preserves_records_and_ignores_orphan_lines() {
    let fixture = Fixture::new();
    let runner = ToolRunner(Ok(successful_output(concat!(
        "main.o: #deps 2, deps mtime 100 (VALID)\r\n",
        "    src/main.cpp\r\n",
        "    src/common header.h\r\n",
        "\r\n",
        "    orphan.h\r\n",
        "./old.o: #deps 1, deps mtime 101 (STALE)\n",
        "    src/old.cpp\n",
    ))));

    let records =
        query_ninja_deps(&fixture.build, &fixture.build.join("build.ninja"), &runner).unwrap();

    assert_eq!(records.len(), 2);
    assert!(records["rel:main.o"].valid);
    assert_eq!(
        records["rel:main.o"].raw_deps,
        ["src/main.cpp", "src/common header.h"]
    );
    assert!(!records["rel:old.o"].valid);
    assert_eq!(records["rel:old.o"].raw_deps, ["src/old.cpp"]);
}

#[test]
fn compdb_query_indexes_commands_and_defaults_an_empty_directory_to_the_build_tree() {
    let fixture = Fixture::new();
    let runner = ToolRunner(Ok(successful_output(
        r#"[
            {"directory":"","command":"c++ -c main.cpp","output":"./main.o"},
            {"directory":"subdir","command":"c++ -c other.cpp","output":"other.o"},
            {"directory":"","command":" ","output":"blank.o"},
            {"directory":"","command":"c++ --version"}
        ]"#,
    )));

    let commands =
        query_ninja_compdb(&fixture.build, &fixture.build.join("build.ninja"), &runner).unwrap();

    assert_eq!(
        commands,
        HashMap::from([
            (
                "rel:main.o".into(),
                (fixture.build.clone(), "c++ -c main.cpp".into())
            ),
            (
                "rel:other.o".into(),
                (PathBuf::from("subdir"), "c++ -c other.cpp".into())
            ),
        ])
    );
}

#[test]
fn configured_existing_ninja_program_takes_precedence() {
    let fixture = Fixture::new();
    let ninja = fixture.write("custom-ninja", "");
    fixture.write(
        "CMakeCache.txt",
        &format!("CMAKE_MAKE_PROGRAM:FILEPATH={}\n", ninja.display()),
    );

    let program = resolve_ninja_program(&fixture.build);

    assert_eq!(PathBuf::from(program), ninja);
}

#[test]
fn missing_configured_ninja_program_falls_back_to_path_lookup() {
    let fixture = Fixture::new();
    fixture.write("CMakeCache.txt", "CMAKE_MAKE_PROGRAM:FILEPATH=\n");

    assert_eq!(resolve_ninja_program(&fixture.build), "ninja");
}

#[test]
fn timed_out_ninja_output_is_rejected_even_with_zero_exit_status() {
    let fixture = Fixture::new();
    let mut output = successful_output("partial result");
    output.timed_out = true;
    let runner = ToolRunner(Ok(output));

    let result = run_ninja_tool(
        &fixture.build,
        &fixture.build.join("build.ninja"),
        "deps",
        &runner,
    );

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("failed or returned incomplete output")
    );
}

#[test]
fn incomplete_ninja_output_is_rejected_even_with_zero_exit_status() {
    let fixture = Fixture::new();
    let mut output = successful_output("partial result");
    output.output_incomplete = true;
    let runner = ToolRunner(Ok(output));

    let result = run_ninja_tool(
        &fixture.build,
        &fixture.build.join("build.ninja"),
        "deps",
        &runner,
    );

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("failed or returned incomplete output")
    );
}

#[test]
fn nonzero_ninja_exit_is_rejected_even_with_complete_output() {
    let fixture = Fixture::new();
    let mut output = successful_output("complete result");
    output.exit_code = Some(1);
    let runner = ToolRunner(Ok(output));

    let result = run_ninja_tool(
        &fixture.build,
        &fixture.build.join("build.ninja"),
        "deps",
        &runner,
    );

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("failed or returned incomplete output")
    );
}

#[test]
fn recorded_dependency_resolves_to_an_existing_file_under_the_build_tree() {
    let fixture = Fixture::new();
    let header = fixture.write("src/header.h", "");

    let paths = resolve_ninja_depfile_entry(&fixture.build, "src/header.h").unwrap();

    assert_eq!(
        paths,
        (canonical_key_from_canonical(header.clone()), header)
    );
}

#[test]
fn recorded_dependency_rejects_missing_files() {
    let fixture = Fixture::new();

    let result = resolve_ninja_depfile_entry(&fixture.build, "missing.h");

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("cannot resolve Ninja dependency path")
    );
}

#[test]
fn missing_manifest_dependency_with_parent_component_cannot_be_normalized() {
    let fixture = Fixture::new();

    let result = resolve_ninja_dep_entry(&fixture.build, "unbuilt/../missing.h");

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("cannot resolve Ninja dependency path")
    );
}

#[cfg(not(windows))]
#[test]
fn drive_prefixed_dependency_is_not_rebased_into_a_unix_build_directory() {
    let fixture = Fixture::new();
    let raw = "q:/hookah-drive-dep/missing.h";

    let (_, candidate) = resolve_ninja_dep_entry(&fixture.build, raw).unwrap();

    assert_eq!(candidate, Path::new(raw));
}
