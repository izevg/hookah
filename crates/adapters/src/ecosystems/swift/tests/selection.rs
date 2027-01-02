mod baseline;
mod specialization;
use super::*;
use hookah_domain::toolchain::Arg;

fn tests(f: &Fixture, changes: &[PathBuf]) -> TestSelection {
    f.registry.select_tests(&f.project, changes).unwrap()
}

#[test]
fn custom_test_target_classifies_helpers_as_test() {
    let f = Fixture::new();
    let helper = f.path(&["Checks", "Helpers.swift"]);

    let role = f.registry.classify(&f.project, &helper, &ChangedLines::All);

    assert_eq!(role, FileRole::Test);
}

#[test]
fn absolute_test_directories_above_the_package_do_not_affect_roles() {
    let f = Fixture::new();
    let file = f.path(&["Sources", "Core", "Object.swift"]);

    let role = f.registry.classify(&f.project, &file, &ChangedLines::All);

    assert_eq!(role, FileRole::Source);
}

#[test]
fn recognizes_orphan_test_names_without_a_graph() {
    let f = Fixture::new();
    let file = native(&["Extras", "ObjectSpec.swift"]);

    let role = f.registry.classify(&f.project, &file, &ChangedLines::All);

    assert_eq!(role, FileRole::Test);
}

#[test]
fn selects_all_mirrored_suites_in_the_referencing_target() {
    let f = Fixture::new();
    f.write(&["Checks", "ValueTests.swift"], "");
    f.write(
        &["Checks", "Nested", "Money.swift"],
        "final class ValueTest: XCTestCase {}",
    );
    f.write(
        &["Checks", "Specifications.swift"],
        "@Suite struct ValueSpec {}",
    );
    f.write(&["Checks", "Else.swift"], "struct OtherSpec {}");
    let file = f.path(&["Sources", "Core", "Value.swift"]);

    let selection = tests(&f, &[file]);

    assert_eq!(
        selection,
        TestSelection::Targets(vec![
            "^Unit[./]ValueSpec[./]".into(),
            "^Unit[./]ValueTest[./]".into(),
            "^Unit[./]ValueTests[./]".into()
        ])
    );
}

#[test]
fn unmatched_changes_require_module_filter_for_free_functions() {
    let f = Fixture::new();
    f.write(&["Checks", "ValueTests.swift"], "@Test func a() {}");
    let file = native(&["Sources", "Core", "Value.swift"]);

    let selection = tests(&f, &[file]);

    assert_eq!(selection, TestSelection::Targets(vec!["^Unit[./]".into()]));
}

#[test]
fn mixed_target_never_expands_to_directory_excluded_suites() {
    let f = Fixture::new();
    f.write(&["Checks", "Light.swift"], "struct LocalTests {}");
    f.write(&["Checks", "Integration", "ValueTests.swift"], "");
    f.write(&["Checks", "e2e", "Net.swift"], "");
    f.write(&["Checks", "AppUITests.swift"], "");
    f.write(&["Checks", "Perf.swift"], "class PerformanceTests {}");
    let file = f.path(&["Sources", "Core", "Value.swift"]);

    let selection = tests(&f, &[file]);

    assert_eq!(
        selection,
        TestSelection::Targets(vec!["^Unit[./]LocalTests[./]".into()])
    );
}

#[test]
fn changed_test_selects_only_its_own_suite() {
    let f = Fixture::new();
    let test = f.write(&["Checks", "CheckSpec.swift"], "struct CheckSpec {}");

    let selection = tests(&f, &[test]);

    assert_eq!(
        selection,
        TestSelection::Targets(vec!["^Unit[./]CheckSpec[./]".into()])
    );
}

#[test]
fn unrelated_and_generated_changes_do_not_select_any_suite() {
    let f = Fixture::new();
    let files = [
        f.path(&["Sources", "Core", ".build", "X.swift"]),
        f.path(&["Checks", "Integration", "Local.swift"]),
        f.path(&["External", "X.swift"]),
        f.path(&["Sources", "Core", "X.txt"]),
    ];

    let selection = tests(&f, &files);

    assert_eq!(selection, TestSelection::None);
}

#[test]
fn heavy_target_name_overrides_custom_directory() {
    let f = Fixture::new();
    f.write(&["Package.swift"],r#".target(name:"Core"), .testTarget(name:"IntegrationTests", dependencies:["Core"],path:"Quick")"#);
    let file = f.path(&["Sources", "Core", "Quick.swift"]);

    let selection = tests(&f, &[file]);

    assert_eq!(selection, TestSelection::None);
}

#[test]
fn builds_owners_once_and_only_four_direct_dependents() {
    let f = Fixture::new();
    f.write(
        &["Package.swift"],
        r#"
    .target(name:"A"),.target(name:"B",dependencies:["A"]),.target(name:"C",dependencies:["A"]),
    .target(name:"D",dependencies:["A"]),.target(name:"E",dependencies:["A"]),
    .target(name:"F",dependencies:["A"]),.target(name:"G",dependencies:["B"])"#,
    );
    let tool = f.tool("swift build", CheckKind::Typecheck);

    let builds = f.specialize(
        &tool,
        &[
            "Sources/A/X.swift",
            "Sources/A/Y.swift",
            "Sources/B/Pods/X.swift",
        ],
    );

    let args: Vec<_> = builds.iter().map(|t| t.command.expand_args(&[])).collect();
    assert_eq!(
        args,
        [
            ["--target", "A"],
            ["--target", "B"],
            ["--target", "C"],
            ["--target", "D"],
            ["--target", "E"]
        ]
    );
}

#[test]
fn baseline_build_includes_every_target() {
    let f = Fixture::new();
    let tool = f.tool("swift build", CheckKind::Typecheck);
    let baseline = f.registry.baseline_targets_with_coverage(&f.project, &tool);

    let builds = f.registry.specialize(&f.project, &tool, &baseline.targets);

    let names: Vec<_> = builds
        .iter()
        .map(|t| t.command.expand_args(&[]).pop().unwrap())
        .collect();
    assert!(!baseline.incomplete);
    assert_eq!(names, ["Core", "CLI", "Unit", "OtherTests"]);
}

#[test]
fn no_build_for_unowned_source() {
    let f = Fixture::new();
    let tool = f.tool("swift build", CheckKind::Typecheck);

    let builds = f.specialize(&tool, &["Other.swift"]);

    assert!(builds.is_empty());
}

#[test]
fn keeps_custom_tool_with_the_same_kind() {
    let f = Fixture::new();
    let tool = f.tool("custom", CheckKind::Typecheck);

    let builds = f.specialize(&tool, &["Sources/Core/A.swift"]);

    assert_eq!(builds, [tool]);
}

#[test]
fn lint_baseline_ignores_nested_packages_and_generated_directories() {
    let f = Fixture::new();
    f.write(&["Nested", "Package.swift"], "");
    f.write(&["Nested", "Other.swift"], "");
    f.write(&["File.swift"], "");
    f.write(&["File.txt"], "");
    f.write(&["Pods", "Other.swift"], "");
    f.write(&[".git", "Other.swift"], "");
    let tool = f.tool("swiftlint", CheckKind::Lint);

    let baseline = f.registry.baseline_targets_with_coverage(&f.project, &tool);

    assert!(!baseline.incomplete);
    assert_eq!(baseline.targets, ["File.swift", "Package.swift"]);
}

#[test]
fn inaccessible_lint_baseline_is_incomplete() {
    let f = Fixture::new();
    let tool = f.tool("swift format lint", CheckKind::Lint);
    fs::remove_dir_all(&f.project.root).unwrap();

    let baseline = f.registry.baseline_targets_with_coverage(&f.project, &tool);

    assert!(baseline.incomplete);
    assert!(baseline.targets.is_empty());
}

#[test]
fn no_mutation_without_a_classified_test() {
    let f = Fixture::new();
    let source = f.path(&["Sources", "Core", "X.swift"]);

    let selection = f.registry.select_mutants(
        &f.project,
        std::slice::from_ref(&source),
        std::slice::from_ref(&source),
    );

    assert_eq!(selection, MutationSelection::None);
}

#[test]
fn mutation_scopes_only_changed_production_sources() {
    let f = Fixture::new();
    let test = f.path(&["Checks", "Helpers.swift"]);
    let file = native(&["Sources", "Core", "Value.swift"]);
    let sources = [
        f.project.root.join(&file),
        file.clone(),
        test.clone(),
        f.path(&["Sources", "Core", "Pods", "Other.swift"]),
        f.path(&["Package.swift"]),
        f.path(&["Other.swift"]),
        f.path(&["Sources", "Core", "X.txt"]),
    ];

    let selection = f.registry.select_mutants(&f.project, &[test], &sources);

    assert_eq!(
        selection,
        MutationSelection::Targets(vec![file.to_string_lossy().into_owned()])
    );
}

#[test]
fn file_commands_drop_generated_and_external_targets() {
    let f = Fixture::new();
    let mut tool = f.tool("swiftformat", CheckKind::Format);
    tool.command.args.push(Arg::Targets);

    let scoped = f.specialize(
        &tool,
        &[
            "A.swift",
            "../Outside.swift",
            "Pods/X.swift",
            ".build/X.swift",
            "A.h",
        ],
    );

    assert_eq!(
        scoped[0].command.expand_args(&["Other.swift".into()]),
        [f.path(&["A.swift"]).to_string_lossy()]
    );
}

#[test]
fn no_empty_formatter_command() {
    let f = Fixture::new();
    let tool = f.tool("swift format", CheckKind::Format);

    let scoped = f.specialize(&tool, &[".swiftpm/Foo.swift"]);

    assert!(scoped.is_empty());
}

#[test]
fn empty_filters_never_run_the_whole_test_suite() {
    let f = Fixture::new();
    let tool = f.tool("swift test", CheckKind::Test);

    let commands = f.specialize(&tool, &[]);

    assert!(commands.is_empty());
}

#[test]
fn single_target_flat_layout_matches_both_sources_and_tests() {
    let f = Fixture::new();
    f.write(
        &["Package.swift"],
        r#".target(name: "Kit"), .testTarget(name: "Kit-Tests", dependencies: ["Kit"])"#,
    );
    let source = f.write(&["Sources", "Money.swift"], "");
    f.write(&["Tests", "MoneyTests.swift"], "struct MoneyTests {}");

    let selection = tests(&f, &[source]);

    assert_eq!(
        selection,
        TestSelection::Targets(vec!["^Kit_Tests[./]MoneyTests[./]".into()])
    );
}

#[test]
fn a_helper_named_like_the_changed_file_is_not_a_mirrored_suite() {
    let f = Fixture::new();
    let source = f.path(&["Sources", "Core", "Helper.swift"]);
    f.write(&["Checks", "Helpers.swift"], "class Helper {}");

    let selection = tests(&f, &[source]);

    assert_eq!(selection, TestSelection::Targets(vec!["^Unit[./]".into()]));
}

#[test]
fn skips_generated_targets_even_for_a_manifest_edit() {
    let f = Fixture::new();
    f.write(
        &["Package.swift"],
        r#".target(name: "A"), .target(name: "B",path:"Pods/B")"#,
    );
    let tool = f.tool("swift build", CheckKind::Typecheck);
    let manifest = f.path(&["Package.swift"]);

    let builds = f.specialize(&tool, &[manifest.to_str().unwrap()]);

    assert_eq!(builds.len(), 1);
    assert_eq!(builds[0].command.expand_args(&[]), ["--target", "A"]);
}
