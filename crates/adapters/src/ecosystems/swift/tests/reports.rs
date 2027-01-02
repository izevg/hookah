use super::super::commands::{literal, report_path};
use super::*;
use crate::store::cache_dir::project_cache_dir;
use hookah_domain::finding::{Location, Severity};

fn output(text: &str) -> ProcessOutput {
    ProcessOutput {
        exit_code: Some(0),
        stdout: text.to_owned(),
        ..Default::default()
    }
}

fn parse(f: &Fixture, tool: &Tool, text: &str) -> Vec<Finding> {
    f.registry.parse(&f.project, tool, &output(text)).unwrap()
}

#[test]
fn compiler_parses_sendable_and_deduplicates_stderr() {
    let f = Fixture::new();
    let tool = f.tool("swift build", CheckKind::Typecheck);
    let file = f.path(&["Sources", "Core", "X.swift"]);
    let text = format!(
        "{}:7:11: error: capture of non-Sendable type: X",
        file.display()
    );
    let out = ProcessOutput {
        exit_code: Some(1),
        stderr: format!("{text}\nX.swift:4:2: note: declaration here"),
        ..output(&text)
    };

    let found = f.registry.parse(&f.project, &tool, &out).unwrap();

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Typecheck,
            Severity::Error,
            Location::at(native(&["Sources", "Core", "X.swift"]), 7, 11),
            "capture of non-Sendable type: X"
        )]
    );
}

#[test]
fn compiler_ignores_all_five_excluded_directories() {
    let f = Fixture::new();
    let tool = f.tool("swift build", CheckKind::Typecheck);
    let text = ".build/X.swift:1:1: error: a\nY/.swiftpm/X.swift:1:2: error: b\nDerivedData/X.swift:2:4: error: c\nPods/X.swift:2:2: error: d\nCarthage/X.swift:1:1: error: e\nX.swift:1:4: warning: isolation";

    let found = parse(&f, &tool, text);

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Typecheck,
            Severity::Warning,
            Location::at("X.swift", 1, 4),
            "isolation"
        )]
    );
}

#[test]
fn swift_format_extracts_the_rule_from_the_diagnostic() {
    let f = Fixture::new();
    let tool = f.tool("swift format lint", CheckKind::Lint);

    let found = parse(
        &f,
        &tool,
        "\x1b[31mX.swift:2:4: warning: [Spacing] insert space\x1b[0m",
    );

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Lint,
            Severity::Warning,
            Location::at("X.swift", 2, 4),
            "[Spacing] insert space"
        )
        .with_rule("Spacing")]
    );
}

#[test]
fn swiftlint_preserves_rules_and_compacts_multiline_text() {
    let f = Fixture::new();
    let tool = f.tool("swiftlint", CheckKind::Lint);
    let text = r#"[{"file":"X.swift","line":4,"character":9,"severity":"Error","rule_id":"force_cast","reason":"Avoid\ncasts"},{"file":"Y.swift","severity":"Warning","reason":"long","rule_id":"length"}]"#;

    let found = parse(&f, &tool, text);

    assert_eq!(
        found,
        [
            Finding::new(
                CheckKind::Lint,
                Severity::Error,
                Location::at("X.swift", 4, 9),
                "[force_cast] Avoid casts"
            )
            .with_rule("force_cast"),
            Finding::new(
                CheckKind::Lint,
                Severity::Warning,
                Location::file("Y.swift"),
                "[length] long"
            )
            .with_rule("length")
        ]
    );
}

#[test]
fn periphery_lists_unused_declaration_and_hints() {
    let f = Fixture::new();
    let tool = f.tool("periphery", CheckKind::Unused);

    let found = parse(
        &f,
        &tool,
        r#"[{"name":"foo()","location":"X.swift:2:10","hints":["unused","redundant"]},{}]"#,
    );

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Unused,
            Severity::Warning,
            Location::at("X.swift", 2, 10),
            "foo(): unused, redundant"
        )]
    );
}

#[test]
fn malformed_success_is_empty() {
    let f = Fixture::new();
    let tool = f.tool("swiftlint", CheckKind::Lint);

    let found = parse(&f, &tool, "[garbage");

    assert!(found.is_empty());
}

#[test]
fn unparsed_failures_are_short_nonblocking_port_errors() {
    let f = Fixture::new();
    let tool = f.tool("swift build", CheckKind::Typecheck);
    let out = ProcessOutput {
        exit_code: Some(1),
        ..output("missing SDK\nextra logs")
    };

    let result = f.registry.parse(&f.project, &tool, &out);

    assert_eq!(
        result.unwrap_err().message(),
        "swift build failed: missing SDK"
    );
}

#[test]
fn muter17_passed_tests_mean_survival_and_filename_maps_to_the_selected_source() {
    let f = Fixture::new();
    let mut tool = f.tool("muter", CheckKind::Mutation);
    tool.command
        .args
        .push(literal(f.path(&["Sources", "X.swift"]).to_string_lossy()));
    let report = r#"{"fileReports":[{"fileName":"X.swift","appliedOperators":[
      {"testSuiteOutcome":"passed","mutationPoint":{"mutationOperatorId":"SwapTernary","position":{"line":9,"column":4}}},
      {"testSuiteOutcome":"failed","mutationPoint":{"position":{"line":10}}},
      {"testSuiteOutcome":"timeout","mutationPoint":{"position":{"line":11}}}]}]}"#;

    let found = parse(&f, &tool, report);

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Mutation,
            Severity::Error,
            Location::at(native(&["Sources", "X.swift"]), 9, 4),
            "mutant survived: SwapTernary"
        )]
    );
}

#[test]
fn muter_ignores_timeout_no_coverage_and_build_error() {
    let f = Fixture::new();
    let tool = f.tool("muter", CheckKind::Mutation);
    let report = r#"{"mutants":[{"file":"X.swift","line":2,"status":"timeout"},{"file":"X.swift","line":3,"status":"noCoverage"},{"file":"X.swift","line":4,"status":"buildError"},{"file":"X.swift","line":5,"status":"survived","operator":"RemoveSideEffects"}]}"#;

    let found = parse(&f, &tool, report);

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Mutation,
            Severity::Error,
            Location::line("X.swift", 5),
            "mutant survived: RemoveSideEffects"
        )]
    );
}

fn report(f: &Fixture) -> (Tool, PathBuf) {
    let template = f.tool("swift test", CheckKind::Test);
    let tool = f.specialize(&template, &["First", "Second"]).remove(0);
    let path = report_path(&f.project.root, &tool).unwrap();
    (tool, path)
}

fn unrelated_tool(f: &Fixture, name: &str, kind: CheckKind) -> (Tool, Tool, PathBuf) {
    let (owner, path) = report(f);
    fs::write(&path, "keep").unwrap();
    let mut unrelated = owner.clone();
    unrelated.kind = kind;
    unrelated.name = name.into();
    (owner, unrelated, path)
}

#[test]
fn a_different_test_runner_cannot_claim_the_report() {
    let f = Fixture::new();
    let (owner, other, _) = unrelated_tool(&f, "other", CheckKind::Test);

    let path = report_path(&f.project.root, &other);

    assert_eq!(path, None);
    f.registry.cleanup_tool(&f.project, &owner);
}

#[test]
fn a_linter_named_swift_test_cannot_claim_the_report() {
    let f = Fixture::new();
    let (owner, other, _) = unrelated_tool(&f, "swift test", CheckKind::Lint);

    let path = report_path(&f.project.root, &other);

    assert_eq!(path, None);
    f.registry.cleanup_tool(&f.project, &owner);
}

#[test]
fn cleanup_ignores_other_test_runners() {
    let f = Fixture::new();
    let (owner, other, path) = unrelated_tool(&f, "other", CheckKind::Test);

    f.registry.cleanup_tool(&f.project, &other);

    assert_eq!(fs::read_to_string(path).unwrap(), "keep");
    f.registry.cleanup_tool(&f.project, &owner);
}

#[test]
fn cleanup_ignores_a_linter_named_swift_test() {
    let f = Fixture::new();
    let (owner, other, path) = unrelated_tool(&f, "swift test", CheckKind::Lint);

    f.registry.cleanup_tool(&f.project, &other);

    assert_eq!(fs::read_to_string(path).unwrap(), "keep");
    f.registry.cleanup_tool(&f.project, &owner);
}

#[test]
fn test_command_uses_a_private_report_and_filters() {
    let f = Fixture::new();
    let (first, one) = report(&f);

    let (second, two) = report(&f);

    assert_ne!(one, two);
    assert!(two.starts_with(project_cache_dir(&f.project.root).unwrap()));
    assert!(!two.starts_with(&f.project.root));
    assert_eq!(
        second.command.expand_args(&[]),
        [
            "--filter",
            "First|Second",
            "--skip",
            "Integration|E2E|UITests|Performance",
            "--xunit-output",
            two.to_str().unwrap()
        ]
    );
    f.registry.cleanup_tool(&f.project, &first);
    f.registry.cleanup_tool(&f.project, &second);
}

#[test]
fn xunit_keeps_failures_and_errors_while_ignoring_passes() {
    let f = Fixture::new();
    let (tool, path) = report(&f);
    fs::write(&path,r#"<testsuites><testsuite><testcase name="pass"/><testcase file="X.swift" line="4" name="bad"><failure message="a &amp; b"/></testcase><testcase name="boom"><error>Y.swift:3:2: thrown</error></testcase></testsuite></testsuites>"#).unwrap();

    let found = parse(&f, &tool, "");

    assert_eq!(
        found,
        [
            failure(Location::line("X.swift", 4), "bad failed: a & b"),
            failure(
                Location::at("Y.swift", 3, 2),
                "boom failed: Y.swift:3:2: thrown"
            )
        ]
    );
    f.registry.cleanup_tool(&f.project, &tool);
}

fn failure(loc: Location, message: &str) -> Finding {
    Finding::new(CheckKind::Test, Severity::Error, loc, message)
}

#[test]
fn malformed_xml_falls_back_to_xctest_and_swift_testing() {
    let f = Fixture::new();
    let (tool, path) = report(&f);
    fs::write(path, "<broken>").unwrap();

    let found = parse(
        &f,
        &tool,
        "X.swift:7: error: XCTAssertTrue failed\nIssue recorded at Y.swift:8:10: failed\n✘ Test x() recorded an issue at Z.swift:1:4: Expectation failed\nZ.swift:1:1: note: ignore",
    );

    assert_eq!(
        found,
        [
            failure(Location::line("X.swift", 7), "XCTAssertTrue failed"),
            failure(Location::at("Y.swift", 8, 10), "failed"),
            failure(Location::at("Z.swift", 1, 4), "Expectation failed")
        ]
    );
    f.registry.cleanup_tool(&f.project, &tool);
}

#[test]
fn cleanup_removes_report_and_invocation_directory() {
    let f = Fixture::new();
    let (tool, path) = report(&f);
    fs::write(&path, "result").unwrap();

    f.registry.cleanup_tool(&f.project, &tool);

    assert!(!path.exists());
    assert!(!path.parent().unwrap().exists());
}

#[test]
fn cleanup_never_deletes_a_project_report() {
    let f = Fixture::new();
    let mut tool = f.tool("swift test", CheckKind::Test);
    let file = f.write(&["swift-other", "results.xml"], "keep");
    tool.command
        .args
        .extend([literal("--xunit-output"), literal(file.to_string_lossy())]);

    f.registry.cleanup_tool(&f.project, &tool);

    assert_eq!(fs::read_to_string(file).unwrap(), "keep");
}

#[test]
fn swift_testing_resolves_unique_basenames_only() {
    let f = Fixture::new();
    let tool = f.tool("swift test", CheckKind::Test);
    f.write(&["Checks", "X.swift"], "");
    f.write(&["Checks", "Y.swift"], "");
    f.write(&["Sources", "Y.swift"], "");

    let found = parse(
        &f,
        &tool,
        "Issue recorded at X.swift:3:4: one\nIssue recorded at Y.swift:5:6: two",
    );

    assert_eq!(
        found,
        [
            failure(Location::at(native(&["Checks", "X.swift"]), 3, 4), "one"),
            failure(Location::at("Y.swift", 5, 6), "two")
        ]
    );
}

#[test]
fn console_recognizes_each_failure_marker_independently() {
    let f = Fixture::new();
    let tool = f.tool("swift test", CheckKind::Test);
    let text = "X.swift:1: error: unexpected exception\nX.swift:2: XCTAssertTrue failed\nX.swift:3: Issue recorded: mismatch";

    let found = parse(&f, &tool, text);

    assert_eq!(
        found,
        [
            failure(Location::line("X.swift", 1), "unexpected exception"),
            failure(Location::line("X.swift", 2), "XCTAssertTrue failed"),
            failure(Location::line("X.swift", 3), "Issue recorded: mismatch"),
        ]
    );
}

#[test]
fn console_keeps_a_relative_path_when_a_longer_path_has_the_same_suffix() {
    let f = Fixture::new();
    let tool = f.tool("swift test", CheckKind::Test);
    f.write(&["Nested", "Sub", "X.swift"], "");
    let reported = native(&["Sub", "X.swift"]);
    let text = format!("{}:4: error: thrown", reported.display());

    let found = parse(&f, &tool, &text);

    assert_eq!(found, [failure(Location::line(reported, 4), "thrown")]);
}

#[test]
fn xunit_without_locations_prefers_a_source_diagnostic() {
    let f = Fixture::new();
    let (tool, path) = report(&f);
    fs::write(
        path,
        r#"<testsuite><testcase name="bad"><failure/></testcase></testsuite>"#,
    )
    .unwrap();

    let found = parse(&f, &tool, "X.swift:3: error: XCTAssertEqual failed");

    assert_eq!(
        found,
        [failure(
            Location::line("X.swift", 3),
            "XCTAssertEqual failed"
        )]
    );
    f.registry.cleanup_tool(&f.project, &tool);
}

#[test]
fn xunit_preserves_failures_with_no_console_output() {
    let f = Fixture::new();
    let (tool, path) = report(&f);
    fs::write(
        path,
        r#"<testsuite><testcase name="bad" classname="Suite"><failure/></testcase></testsuite>"#,
    )
    .unwrap();

    let found = parse(&f, &tool, "");

    assert_eq!(found, [failure(Location::file("Suite"), "bad failed")]);
    f.registry.cleanup_tool(&f.project, &tool);
}
