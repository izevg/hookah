use super::*;

#[test]
fn explicit_reference_outside_a_subdirectory_solution_is_mutable() {
    let tree = Fixture::new();
    tree.tests("");
    tree.write(
        "Spec/Tests.slnx",
        r#"<Solution><Project Path="Spec.csproj"/></Solution>"#,
    );
    let test = tree.write("Spec/FooTest.cs", "class FooTest {}");
    let source = tree.0.join("Lib/Foo.cs");

    let plan = CSharpEcosystem.select_mutants(&tree.project("Spec"), &[test], &[]);

    assert_eq!(
        plan,
        MutationSelection::Targets(vec![source.to_string_lossy().into_owned()])
    );
}

#[test]
fn explicit_reference_is_preserved_for_a_standalone_project() {
    let tree = Fixture::new();
    fs::remove_dir(tree.0.join(".git")).unwrap();
    tree.tests("");
    tree.write("Spec/Directory.Build.props", "<Project/>");
    let test = tree.write("Spec/FooTests.cs", "class FooTests {}");
    let source = tree.0.join("Lib/Foo.cs");

    let plan = CSharpEcosystem.select_mutants(
        &tree.project("Spec"),
        &[test],
        std::slice::from_ref(&source),
    );

    assert_eq!(
        plan,
        MutationSelection::Targets(vec![source.to_string_lossy().into_owned()])
    );
}

#[test]
fn obj_ancestor_does_not_hide_referenced_sources_or_changed_tests() {
    let tree = Fixture::new();
    tree.write("OBJ/repo/.git", "gitdir: checkout");
    tree.write("OBJ/repo/Core/Core.csproj", "<Project/>");
    let source = tree.write("OBJ/repo/Core/Foo.cs", "");
    tree.write("OBJ/repo/Spec/Spec.csproj",r#"<Project><ProjectReference Include="../Core/Core.csproj"/><IsTestProject>true</IsTestProject></Project>"#);
    let test = tree.write("OBJ/repo/Spec/FooTests.cs", "");

    let plan = CSharpEcosystem.select_mutants(&tree.project("OBJ/repo/Spec"), &[test], &[]);

    assert_eq!(
        plan,
        MutationSelection::Targets(vec![source.to_string_lossy().into_owned()])
    );
}

#[test]
fn non_test_project_cannot_trigger_mutation_of_a_reference() {
    let tree = Fixture::new();
    tree.write(
        "App/App.csproj",
        r#"<Project><ProjectReference Include="../Lib/Lib.csproj"/></Project>"#,
    );
    let file = tree.write("App/FooTests.cs", "");

    let plan = CSharpEcosystem.select_mutants(&tree.project("App"), &[file], &[]);

    assert_eq!(plan, MutationSelection::None);
}

#[test]
fn heavy_test_project_cannot_trigger_mutation_even_for_a_light_filename() {
    let tree = Fixture::new();
    tree.write("Spec/App.Integration.csproj",r#"<Project><ProjectReference Include="../Lib/Lib.csproj"/><IsTestProject>true</IsTestProject></Project>"#);
    let file = tree.write("Spec/FooTests.cs", "");

    let plan = CSharpEcosystem.select_mutants(&tree.project("Spec"), &[file], &[]);

    assert_eq!(plan, MutationSelection::None);
}

macro_rules! rejected_change {
    ($case:ident,$path:literal) => {
        #[test]
        fn $case() {
            let tree = Fixture::new();
            tree.tests("");
            let test = tree.write($path, "");
            let source = tree.0.join("Lib/Foo.cs");

            let plan = CSharpEcosystem.select_mutants(&tree.project("Spec"), &[test], &[source]);

            assert_eq!(plan, MutationSelection::None);
        }
    };
}
rejected_change!(
    generated_changes_are_not_mutation_triggers,
    "Spec/FooTests.g.cs"
);
rejected_change!(
    build_outputs_are_not_mutation_triggers,
    "Spec/obj/FooTests.cs"
);
rejected_change!(
    heavy_changes_are_not_mutation_triggers,
    "Spec/Functional/FooTests.cs"
);
rejected_change!(
    non_source_changes_are_not_mutation_triggers,
    "Spec/FooTests.md"
);
rejected_change!(sibling_tests_are_not_mutation_triggers, "Other/FooTests.cs");

#[test]
fn generated_production_sources_are_never_mutated() {
    let tree = Fixture::new();
    tree.tests("");
    let test = tree.write("Spec/FooTests.cs", "");
    let source = tree.write("Lib/Foo.Designer.cs", "");

    let plan = CSharpEcosystem.select_mutants(&tree.project("Spec"), &[test], &[source]);

    assert_eq!(plan, MutationSelection::None);
}

#[test]
fn unrelated_projects_and_referenced_test_projects_are_not_production_targets() {
    let tree = Fixture::new();
    tree.tests(r#"<ProjectReference Include="../Helper/Helper.csproj"/>"#);
    let test = tree.write("Spec/FooTests.cs", "");
    tree.write(
        "Helper/Helper.csproj",
        "<Project><IsTestProject>true</IsTestProject></Project>",
    );
    tree.write("Other/Other.csproj", "<Project/>");
    let tests = tree.write("Helper/Foo.cs", "");
    let unrelated = tree.write("Other/Foo.cs", "");

    let plan = CSharpEcosystem.select_mutants(&tree.project("Spec"), &[test], &[tests, unrelated]);

    assert_eq!(plan, MutationSelection::None);
}

#[test]
fn stryker_does_not_receive_glob_metacharacters_as_mutation_targets() {
    let tree = Fixture::new();
    tree.tests("");
    tree.exe("dotnet-stryker");
    let tool = tree.tool("Spec", CheckKind::Mutation);
    let targets = [
        "*.cs", "F?o.cs", "Foo[.cs", "Foo].cs", "Foo{.cs", "Foo}.cs", "!Foo.cs",
    ]
    .map(|name| tree.0.join("Lib").join(name).to_string_lossy().into_owned());

    let commands = CSharpEcosystem.specialize(&tree.project("Spec"), &tool, &targets);

    assert!(commands.is_empty());
}
