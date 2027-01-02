use super::*;
use hookah_domain::project::Manifest;

#[test]
fn owner_uses_the_manifest_at_the_project_root_only() {
    let tree = Fixture::new();
    let mut project = tree.project("Lib");
    let node = tree.write("Lib/package.json", "{}");
    let sibling = tree.write("Elsewhere.csproj", "<Project/>");
    let owner = tree.write("Lib/Selected.csproj", "<Project/>");
    project.manifests = [node, sibling, owner.clone()]
        .map(|p| Manifest::from_path(&p).unwrap())
        .to_vec();

    let selected = CsProject::owner(&project).unwrap();

    assert_eq!(selected.path, owner);
}

#[test]
fn mtp_runner_alone_identifies_a_test_project() {
    let tree = Fixture::new();
    tree.write(
        "Lib/Lib.csproj",
        "<Project>
        <UseMicrosoftTestingPlatformRunner>true</UseMicrosoftTestingPlatformRunner>
    </Project>",
    );

    let graph = Graph::load(&tree.project("Lib")).unwrap();

    assert_eq!(graph.tests().len(), 1);
}

#[test]
fn architecture_package_alone_identifies_a_test_project() {
    let tree = Fixture::new();
    tree.write(
        "Lib/Lib.csproj",
        r#"<Project><PackageReference Include="NetArchTest.Rules"/></Project>"#,
    );

    let graph = Graph::load(&tree.project("Lib")).unwrap();

    assert_eq!(graph.tests().len(), 1);
}

#[test]
fn repository_scan_skips_build_outputs_and_hidden_directories() {
    let tree = Fixture::new();
    let reference = r#"<Project><ProjectReference Include="../Lib/Lib.csproj"/></Project>"#;
    tree.write("bin/B.csproj", reference);
    tree.write("obj/O.csproj", reference);
    tree.write(".git/G.csproj", reference);
    let app = tree.write("App/App.csproj", reference);

    let graph = Graph::load(&tree.project("Lib")).unwrap();

    assert_eq!(
        graph.dependents().map(|p| &p.path).collect::<Vec<_>>(),
        [&app]
    );
}

#[test]
fn source_scan_does_not_cross_into_a_nested_project() {
    let tree = Fixture::new();
    let own = tree.write("Lib/Sub/Own.cs", "");
    tree.write("Lib/Nested/Inner.csproj", "<Project/>");
    tree.write("Lib/Nested/Second.csproj", "<Project/>");
    tree.write("Lib/Nested/Inner.cs", "");
    tree.write("Lib/Nested/Sub/Inner.cs", "");
    tree.write("Lib/.git/X.cs", "");
    tree.write("Lib/bin/X.cs", "");
    tree.write("Lib/obj/X.cs", "");
    let owner = CsProject::owner(&tree.project("Lib")).unwrap();

    let files = owner.sources();

    assert_eq!(files, [tree.0.join("Lib/Foo.cs"), own]);
}

#[test]
fn diamond_with_a_cycle_selects_the_shared_test_project_once() {
    let tree = Fixture::new();
    tree.write(
        "A.csproj",
        r#"<Project>
        <ProjectReference Include="Lib/Lib.csproj"/>
        <ProjectReference Include="Shared.csproj"/>
    </Project>"#,
    );
    tree.write(
        "B.csproj",
        r#"<Project><ProjectReference Include="Lib/Lib.csproj"/></Project>"#,
    );
    let shared = tree.write(
        "Shared.csproj",
        r#"<Project>
        <IsTestProject>true</IsTestProject>
        <ProjectReference Include="A.csproj"/>
        <ProjectReference Include="B.csproj"/>
    </Project>"#,
    );
    let graph = Graph::load(&tree.project("Lib")).unwrap();

    let tests = graph.tests();

    assert_eq!(tests.iter().map(|p| &p.path).collect::<Vec<_>>(), [&shared]);
}

#[test]
fn solution_can_reference_an_explicit_member_above_its_directory() {
    let tree = Fixture::new();
    let test = tree.tests("");
    tree.write(
        "Lib/Lib.slnx",
        r#"<Solution><Project Path="Lib.csproj"/><Project Path="../Spec/Spec.csproj"/></Solution>"#,
    );

    let graph = Graph::load(&tree.project("Lib")).unwrap();

    assert_eq!(graph.root, tree.0.join("Lib"));
    assert_eq!(graph.tests()[0].path, test);
}
