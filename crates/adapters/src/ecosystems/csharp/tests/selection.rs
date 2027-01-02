use super::*;
mod mutation;
mod suites;

#[test]
fn project_fallback_in_a_mixed_suite_includes_only_light_classes() {
    let tree = Fixture::new();
    tree.tests("");
    tree.write("Spec/Functional/Suite.cs", "class Expensive {}");
    tree.write("Spec/Checks.cs", "class FastTests {}");

    let args = selected(&tree, "Lib", "Foo.cs");

    assert!(args[4].ends_with("&(FullyQualifiedName~FastTests.)"));
}

#[test]
fn project_with_only_heavy_paths_is_skipped() {
    let tree = Fixture::new();
    tree.tests("");
    tree.write("Spec/Acceptance/Suite.cs", "class Expensive {}");

    let ids = CSharpEcosystem
        .select_tests(&tree.project("Lib"), &[tree.0.join("Lib/Foo.cs")])
        .unwrap();

    assert_eq!(ids, TestSelection::None);
}

fn selected(tree: &Fixture, dir: &str, file: &str) -> Vec<String> {
    let project = tree.project(dir);
    let TestSelection::Targets(ids) = CSharpEcosystem
        .select_tests(&project, &[project.root.join(file)])
        .unwrap()
    else {
        panic!("expected a related suite")
    };
    let runner = tree.tool(dir, CheckKind::Test);
    let commands = CSharpEcosystem.specialize(&project, &runner, &ids);
    assert_eq!(commands.len(), 1);
    commands[0].command.expand_args(&ids)
}

#[test]
fn vstest_includes_mirrors_and_architecture_rules_without_unrelated_classes() {
    let tree = Fixture::new();
    let test = tree.tests(r#"<PackageReference Include="NetArchTest.Rules"/>"#);
    tree.write(
        "Spec/Tests.cs",
        "class FooTests {} class FooTest {} class BarTests {}",
    );
    tree.write("Spec/Layers.cs", "using NetArchTest.Rules; class Layers {}");

    let args = selected(&tree, "Lib", "Foo.cs");

    assert_eq!(
        &args[..4],
        ["test", test.to_str().unwrap(), "--no-restore", "--filter"]
    );
    assert_eq!(
        args[4],
        "Category!=Integration&Category!=E2E&Category!=EndToEnd&Category!=Functional&Category!=Acceptance&(FullyQualifiedName~FooTest.|FullyQualifiedName~FooTests.|FullyQualifiedName~Layers.)"
    );
    assert_eq!(args[5], "--results-directory");
    assert_eq!(
        Path::new(&args[6]),
        crate::store::cache_dir::project_cache_dir(&tree.0.join("Lib")).unwrap()
    );
    assert_eq!(args[7], "--logger");
    let name = args[8].strip_prefix("trx;LogFileName=").unwrap();
    assert!(name.starts_with("csharp-") && name.ends_with(".trx"));
    assert_eq!(Path::new(name).components().count(), 1);
}

#[test]
fn unmapped_changes_fall_back_only_to_the_referencing_project() {
    let tree = Fixture::new();
    let test = tree.tests("");
    tree.write("Spec/BarTests.cs", "class BarTests {}");
    tree.write(
        "Other.csproj",
        "<Project><IsTestProject>true</IsTestProject></Project>",
    );

    let ids = CSharpEcosystem
        .select_tests(&tree.project("Lib"), &[tree.0.join("Lib/Foo.cs")])
        .unwrap();

    assert_eq!(
        ids,
        TestSelection::Targets(vec![test.to_string_lossy().into_owned()])
    );
}

#[test]
fn project_change_selects_the_referencing_suite() {
    let tree = Fixture::new();
    let test = tree.tests("");

    let ids = CSharpEcosystem
        .select_tests(&tree.project("Lib"), &[tree.0.join("Lib/Lib.csproj")])
        .unwrap();

    assert_eq!(
        ids,
        TestSelection::Targets(vec![test.to_string_lossy().into_owned()])
    );
}

#[test]
fn unrelated_and_generated_changes_do_not_start_tests() {
    let tree = Fixture::new();
    tree.tests("");
    let files = [
        "Lib/obj/Code.cs",
        "Lib/bin/Code.cs",
        "Lib/A.g.cs",
        "Lib/X.Designer.cs",
        "Lib/README.md",
        "Other/Foo.cs",
    ]
    .map(|s| tree.0.join(s));

    let ids = CSharpEcosystem
        .select_tests(&tree.project("Lib"), &files)
        .unwrap();

    assert_eq!(ids, TestSelection::None);
}

#[test]
fn heavy_suite_boundaries_ignore_case_and_preserve_partial_words() {
    let tree = Fixture::new();
    let spec = r#"<Project><ProjectReference Include="..\Lib\Lib.csproj"/><PackageReference Include="MSTest.TestFramework"/></Project>"#;
    tree.write("integration/S.csproj", spec);
    tree.write("Spec/Api.E2E.csproj", spec);
    tree.write("Spec/EndToEndTests.csproj", spec);
    tree.write("Spec/Api.Functional.csproj", spec);
    tree.write("ACCEPTANCE/S.csproj", spec);
    let light = tree.write("Spec/Reintegration.csproj", spec);

    let ids = CSharpEcosystem
        .select_tests(&tree.project("Lib"), &[tree.0.join("Lib/Foo.cs")])
        .unwrap();

    assert_eq!(
        ids,
        TestSelection::Targets(vec![light.to_string_lossy().into_owned()])
    );
}

#[test]
fn same_project_edit_targets_the_declared_type() {
    let tree = Fixture::new();
    tree.tests("");
    tree.write("Spec/Checks.cs", "public class PriceTests {}");

    let args = selected(&tree, "Spec", "Checks.cs");

    assert!(args[4].ends_with("&(FullyQualifiedName~PriceTests.)"));
}

#[test]
fn changed_integration_test_is_not_run() {
    let tree = Fixture::new();
    tree.tests("");
    let change = tree.write("Spec/integration/Slow.cs", "class Slow {}");

    let ids = CSharpEcosystem
        .select_tests(&tree.project("Spec"), &[change])
        .unwrap();

    assert_eq!(ids, TestSelection::None);
}

#[test]
fn tunit_with_archunit_passes_a_union_to_the_mtp_bridge() {
    let tree = Fixture::new();
    let project=tree.tests(r#"<PackageReference Include="TUnit"/><PackageReference Include="TngTech.ArchUnitNET.xUnit"/>"#);
    tree.write("Spec/FooTests.cs", "class FooTests {}");
    tree.write("Spec/Architecture.cs", "class Architecture {}");

    let args = selected(&tree, "Lib", "Foo.cs");

    assert_eq!(
        args,
        [
            "test",
            project.to_str().unwrap(),
            "--no-restore",
            "--",
            "--treenode-filter",
            "/*/*/(Architecture|FooTests)/*"
        ]
    );
}

#[test]
fn global_json_selects_native_mtp_project_syntax() {
    let tree = Fixture::new();
    tree.write(
        "global.json",
        r#"{"test":{"runner":"Microsoft.Testing.Platform"}}"#,
    );
    let project = tree.tests("");
    tree.write("Spec/FooTest.cs", "class FooTest {}");

    let args = selected(&tree, "Lib", "Foo.cs");

    assert_eq!(
        args,
        [
            "test",
            "--project",
            project.to_str().unwrap(),
            "--no-restore",
            "--treenode-filter",
            "/*/*/FooTest/*"
        ]
    );
}

#[test]
fn xunit_v3_runner_property_activates_mtp() {
    let tree = Fixture::new();
    tree.write("Spec/Spec.csproj",r#"<Project><PackageReference Include="xunit.v3"/><UseMicrosoftTestingPlatformRunner>True</UseMicrosoftTestingPlatformRunner></Project>"#);
    tree.write("Spec/FooTests.cs", "class FooTests {}");

    let args = selected(&tree, "Spec", "FooTests.cs");

    assert_eq!(&args[3..], ["--", "--treenode-filter", "/*/*/FooTests/*"]);
}

#[test]
fn testing_platform_support_can_be_inherited() {
    let tree = Fixture::new();
    tree.tests("");
    tree.write("Spec/Directory.Build.props","<Project><TestingPlatformDotnetTestSupport>true</TestingPlatformDotnetTestSupport></Project>");
    tree.write("Spec/FooTests.cs", "class FooTests {}");

    let args = selected(&tree, "Lib", "Foo.cs");

    assert_eq!(&args[3..], ["--", "--treenode-filter", "/*/*/FooTests/*"]);
}

#[test]
fn production_changes_alone_never_select_mutation() {
    let tree = Fixture::new();
    tree.tests("");

    let plan =
        CSharpEcosystem.select_mutants(&tree.project("Spec"), &[], &[tree.0.join("Lib/Foo.cs")]);

    assert_eq!(plan, MutationSelection::None);
}

#[test]
fn test_only_group_recovers_the_mirrored_production_source() {
    let tree = Fixture::new();
    tree.tests("");
    tree.write("Lib/Other.cs", "");
    let test = tree.write("Spec/FooTests.cs", "");

    let plan = CSharpEcosystem.select_mutants(&tree.project("Spec"), &[test], &[]);

    assert_eq!(
        plan,
        MutationSelection::Targets(vec![
            tree.0.join("Lib/Foo.cs").to_string_lossy().into_owned()
        ])
    );
}

#[test]
fn local_stryker_scopes_only_changed_sources_to_the_referenced_project() {
    let tree = Fixture::new();
    let spec = tree.tests("");
    let config = tree.write("stryker-config.json", "{}");
    tree.write(
        ".config/dotnet-tools.json",
        r#"{"tools":{"dotnet-stryker":{"commands":["dotnet-stryker"]}}}"#,
    );
    let test = tree.write("Spec/FooTests.cs", "");
    let source = tree.write("Lib/src/Other.cs", "");
    let project = tree.project("Spec");
    let tool = tree.tool("Spec", CheckKind::Mutation);
    let MutationSelection::Targets(targets) =
        CSharpEcosystem.select_mutants(&project, &[test], &[source])
    else {
        panic!("no mutants")
    };

    let commands = CSharpEcosystem.specialize(&project, &tool, &targets);

    let args = commands[0].command.expand_args(&targets);
    assert_eq!(
        &args[..13],
        [
            "tool",
            "run",
            "dotnet-stryker",
            "--config-file",
            config.to_str().unwrap(),
            "--skip-version-check",
            "--reporter",
            "json",
            "--test-project",
            spec.to_str().unwrap(),
            "--project",
            "Lib.csproj",
            "--output"
        ]
    );
    assert!(!Path::new(&args[13]).starts_with(&tree.0));
    assert_eq!(&args[14..], ["--mutate", "src/Other.cs"]);
}
