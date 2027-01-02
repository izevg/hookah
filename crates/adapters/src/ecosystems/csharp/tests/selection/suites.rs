use super::*;

#[test]
fn sibling_suite_ignores_heavy_ancestors_but_excludes_its_own_heavy_sources() {
    let tree = Fixture::new();
    tree.write("integration/repo/.git", "gitdir: worktree");
    tree.write("integration/repo/Lib/Lib.csproj", "<Project/>");
    let file = tree.write("integration/repo/Lib/Foo.cs", "class Foo {}");
    tree.write(
        "integration/repo/Lib/Lib.slnx",
        r#"<Solution>
        <Project Path="Lib.csproj"/>
        <Project Path="../Spec/Spec.csproj"/>
    </Solution>"#,
    );
    let spec = tree.write(
        "integration/repo/Spec/Spec.csproj",
        r#"<Project>
        <ProjectReference Include="../Lib/Lib.csproj"/>
        <IsTestProject>true</IsTestProject>
    </Project>"#,
    );
    tree.write("integration/repo/Spec/FooTests.cs", "class FooTests {}");
    tree.write(
        "integration/repo/Spec/Functional/FooTest.cs",
        "class FooTest {}",
    );

    let selection = CSharpEcosystem
        .select_tests(&tree.project("integration/repo/Lib"), &[file])
        .unwrap();

    assert_eq!(
        selection,
        TestSelection::Targets(vec![format!("{}::FooTests", spec.display())])
    );
}

#[test]
fn identifier_underscores_survive_class_filtering() {
    let tree = Fixture::new();
    tree.tests("");
    tree.write("Spec/Checks.cs", "public class Nested_FooTests {}");

    let args = selected(&tree, "Lib", "Nested_Foo.cs");

    assert!(args[4].ends_with("&(FullyQualifiedName~Nested_FooTests.)"));
}

#[test]
fn manifest_changes_do_not_select_a_class_named_after_the_project() {
    let tree = Fixture::new();
    let test = tree.tests("");
    tree.write("Spec/Checks.cs", "class LibTests {}");

    let selection = CSharpEcosystem
        .select_tests(&tree.project("Lib"), &[tree.0.join("Lib/Lib.csproj")])
        .unwrap();

    assert_eq!(
        selection,
        TestSelection::Targets(vec![test.to_string_lossy().into_owned()])
    );
}

#[test]
fn mtp_project_fallback_omits_the_empty_filter() {
    let tree = Fixture::new();
    let test = tree.tests(r#"<PackageReference Include="TUnit"/>"#);

    let args = selected(&tree, "Lib", "Foo.cs");

    assert_eq!(args, ["test", test.to_str().unwrap(), "--no-restore"]);
}

#[test]
fn ancestor_named_bin_does_not_exclude_a_project_or_its_mirror() {
    let tree = Fixture::new();
    tree.write("bin/repo/.git", "gitdir: worktree");
    tree.write("bin/repo/Core/Core.csproj", "<Project/>");
    let file = tree.write("bin/repo/Core/Foo.cs", "");
    let spec=tree.write("bin/repo/Spec/Spec.csproj",r#"<Project><ProjectReference Include="../Core/Core.csproj"/><IsTestProject>true</IsTestProject></Project>"#);
    tree.write("bin/repo/Spec/FooTests.cs", "class FooTests {}");

    let selection = CSharpEcosystem
        .select_tests(&tree.project("bin/repo/Core"), &[file])
        .unwrap();

    assert_eq!(
        selection,
        TestSelection::Targets(vec![format!("{}::FooTests", spec.display())])
    );
}

#[test]
fn singular_heavy_project_suffix_is_recognized() {
    let tree = Fixture::new();
    tree.write("Spec/EndToEndTest.csproj",r#"<Project><ProjectReference Include="../Lib/Lib.csproj"/><IsTestProject>true</IsTestProject></Project>"#);

    let selection = CSharpEcosystem
        .select_tests(&tree.project("Lib"), &[tree.0.join("Lib/Foo.cs")])
        .unwrap();

    assert_eq!(selection, TestSelection::None);
}

#[test]
fn uppercase_transition_marks_a_heavy_suite_in_a_compound_name() {
    let tree = Fixture::new();
    tree.tests("");
    let test = tree.write(
        "Spec/ApiIntegrationTests.cs",
        "class ApiIntegrationTests {}",
    );

    let selection = CSharpEcosystem
        .select_tests(&tree.project("Spec"), &[test])
        .unwrap();

    assert_eq!(selection, TestSelection::None);
}

#[test]
fn test_file_without_a_class_declaration_is_selected_by_stem() {
    let tree = Fixture::new();
    tree.tests("");
    tree.write("Spec/FooTests.cs", "partial record FooTests;");

    let args = selected(&tree, "Lib", "Foo.cs");

    assert!(args[4].ends_with("&(FullyQualifiedName~FooTests.)"));
}

#[test]
fn archunit_import_selects_a_rule_type_without_an_architecture_name() {
    let tree = Fixture::new();
    tree.tests(r#"<PackageReference Include="TngTech.ArchUnitNET"/>"#);
    tree.write("Spec/Checks.cs", "class FooTests {}");
    tree.write(
        "Spec/Layers.cs",
        "using ArchUnitNET.Domain; class Layers {}",
    );

    let args = selected(&tree, "Lib", "Foo.cs");

    assert!(args[4].ends_with("&(FullyQualifiedName~FooTests.|FullyQualifiedName~Layers.)"));
}

#[test]
fn architecture_project_without_an_identified_rule_type_retains_the_whole_suite() {
    let tree = Fixture::new();
    let test = tree.tests(r#"<PackageReference Include="NetArchTest.Rules"/>"#);
    tree.write("Spec/Checks.cs", "class FooTests {} class Dependencies {}");

    let selection = CSharpEcosystem
        .select_tests(&tree.project("Lib"), &[tree.0.join("Lib/Foo.cs")])
        .unwrap();

    assert_eq!(
        selection,
        TestSelection::Targets(vec![test.to_string_lossy().into_owned()])
    );
}

#[test]
fn a_class_named_arch_does_not_expand_an_ordinary_suite() {
    let tree = Fixture::new();
    tree.tests("");
    tree.write("Spec/Checks.cs", "class FooTests {} class ArchiveTests {}");

    let args = selected(&tree, "Lib", "Foo.cs");

    assert!(args[4].ends_with("&(FullyQualifiedName~FooTests.)"));
}

#[test]
fn generated_test_classes_do_not_narrow_the_project_fallback() {
    let tree = Fixture::new();
    let test = tree.tests("");
    tree.write("Spec/Auto.g.cs", "class FooTests {}");

    let selection = CSharpEcosystem
        .select_tests(&tree.project("Lib"), &[tree.0.join("Lib/Foo.cs")])
        .unwrap();

    assert_eq!(
        selection,
        TestSelection::Targets(vec![test.to_string_lossy().into_owned()])
    );
}

#[test]
fn test_command_ignores_a_target_from_another_project() {
    let tree = Fixture::new();
    tree.tests("");
    let tool = tree.tool("Lib", CheckKind::Test);

    let commands = CSharpEcosystem.specialize(
        &tree.project("Lib"),
        &tool,
        &["Other.csproj::FooTests".into()],
    );

    assert!(commands.is_empty());
}
