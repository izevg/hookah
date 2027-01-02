use super::*;
mod graph;
mod host;

#[test]
fn props_are_inherited_and_overridden_by_the_project() {
    let tree = Fixture::new();
    tree.write("Directory.Build.props","<Project><PropertyGroup><Nullable>enable</Nullable><AnalysisLevel>8</AnalysisLevel><EnforceCodeStyleInBuild>true</EnforceCodeStyleInBuild></PropertyGroup></Project>");
    tree.write("Lib/Lib.csproj","<Project><PropertyGroup><AssemblyName>Acme</AssemblyName><AnalysisLevel>latest</AnalysisLevel></PropertyGroup></Project>");

    let model = CsProject::owner(&tree.project("Lib")).unwrap();

    assert_eq!(
        model.properties,
        std::collections::BTreeMap::from([
            ("Nullable".into(), "enable".into()),
            ("AnalysisLevel".into(), "latest".into()),
            ("AssemblyName".into(), "Acme".into()),
            ("EnforceCodeStyleInBuild".into(), "true".into())
        ])
    );
}

#[test]
fn analyzer_references_include_global_packages_but_not_version_pins() {
    let tree = Fixture::new();
    tree.write("Directory.Packages.props",r#"<Project><ItemGroup>
    <GlobalPackageReference Include="Roslynator.Analyzers"/><PackageVersion Include="NUnit" Version="4"/>
    </ItemGroup></Project>"#);
    tree.write("Lib/Lib.csproj",r#"<Project><ItemGroup>
    <PackageReference Include="Meziantou.Analyzer"/><PackageReference Include="Microsoft.CodeAnalysis.BannedApiAnalyzers"/>
    <PackageReference Include="SonarAnalyzer.CSharp"/><PackageReference Include="StyleCop.Analyzers"/>
    </ItemGroup></Project>"#);

    let model = CsProject::owner(&tree.project("Lib")).unwrap();

    assert_eq!(
        model.packages,
        std::collections::BTreeSet::from([
            "roslynator.analyzers".into(),
            "meziantou.analyzer".into(),
            "microsoft.codeanalysis.bannedapianalyzers".into(),
            "sonaranalyzer.csharp".into(),
            "stylecop.analyzers".into()
        ])
    );
}

#[test]
fn malformed_project_skips_detection() {
    let tree = Fixture::new();
    tree.exe("dotnet");
    tree.write("Lib/Lib.csproj", "<Project><ItemGroup></Project>");

    let chain = commands::detect(&tree.project("Lib"), &tree.host());

    assert!(chain.is_empty());
}

#[test]
fn malformed_tool_json_preserves_the_compiler() {
    let tree = Fixture::new();
    tree.exe("dotnet");
    tree.write(".config/dotnet-tools.json", "{");

    let chain = commands::detect(&tree.project("Lib"), &tree.host());

    assert_eq!(
        chain.tools().iter().map(|t| t.kind).collect::<Vec<_>>(),
        [CheckKind::Lint]
    );
}

#[test]
fn manifest_prefers_local_formatter_and_expands_files_individually() {
    let tree = Fixture::new();
    tree.exe("csharpier");
    tree.write(
        ".config/dotnet-tools.json",
        r#"{"tools":{"csharpier":{"commands":["csharpier"],"version":"1.4.3"}}}"#,
    );
    let format = tree.tool("Lib", CheckKind::Format);

    let args = format
        .command
        .expand_args(&["Foo.cs".into(), "With spaces.cs".into()]);

    assert_eq!(
        args,
        [
            "tool",
            "run",
            "csharpier",
            "format",
            "Foo.cs",
            "With spaces.cs"
        ]
    );
}

#[test]
fn legacy_local_formatter_uses_the_original_file_syntax() {
    let tree = Fixture::new();
    tree.write(
        ".config/dotnet-tools.json",
        r#"{"tools":{"dotnet-csharpier":{"commands":["csharpier"],"version":"0.29.0"}}}"#,
    );
    let format = tree.tool("Lib", CheckKind::Format);

    let args = format.command.expand_args(&["Foo.cs".into()]);

    assert_eq!(args, ["tool", "run", "csharpier", "Foo.cs"]);
}

#[test]
fn formatter_on_path_requires_project_opt_in() {
    let tree = Fixture::new();
    tree.exe("dotnet");
    tree.exe("csharpier");

    let chain = commands::detect(&tree.project("Lib"), &tree.host());

    assert_eq!(chain.of_kind(CheckKind::Format).count(), 0);
}

#[test]
fn inherited_yaml_enables_path_formatter() {
    let tree = Fixture::new();
    tree.exe("csharpier");
    tree.write(".csharpierrc.yaml", "");

    let format = tree.tool("Lib", CheckKind::Format);

    assert_eq!(
        format.command.expand_args(&["Foo.cs".into()]),
        ["format", "Foo.cs"]
    );
}

#[test]
fn local_manifest_root_stops_upward_lookup() {
    let tree = Fixture::new();
    tree.exe("dotnet");
    tree.write(".config/dotnet-tools.json", r#"{"tools":{"csharpier":{}}}"#);
    tree.write(
        "Lib/.config/dotnet-tools.json",
        r#"{"isRoot":true,"tools":{}}"#,
    );

    let chain = commands::detect(&tree.project("Lib"), &tree.host());

    assert_eq!(chain.of_kind(CheckKind::Format).count(), 0);
}

#[test]
fn classic_solution_limits_downstream_builds_to_members() {
    let tree = Fixture::new();
    let tests = tree.tests("");
    tree.write(
        "Other.csproj",
        r#"<Project><ProjectReference Include="Lib/Lib.csproj"/></Project>"#,
    );
    tree.write(
        "App.sln",
        r#"Project("{A}") = "Lib", "Lib\Lib.csproj", "{B}"
Project("{C}") = "Spec", "Spec\Spec.csproj", "{D}""#,
    );

    let graph = Graph::load(&tree.project("Lib")).unwrap();

    assert_eq!(
        graph.dependents().map(|p| &p.path).collect::<Vec<_>>(),
        [&tests]
    );
}

#[test]
fn xml_solution_follows_transitive_test_references_in_folders() {
    let tree = Fixture::new();
    tree.write(
        "Middle.csproj",
        r#"<Project><ProjectReference Include="Lib/Lib.csproj"/></Project>"#,
    );
    let tests=tree.write("Spec/Spec.csproj",r#"<Project><ProjectReference Include="../Middle.csproj"/><PackageReference Include="NUnit"/></Project>"#);
    tree.write("App.slnx",r#"<Solution><Folder Name="/src/"><Project Path="Lib\Lib.csproj"/><Project Path="Middle.csproj"/></Folder><Project Path="Spec/Spec.csproj"/></Solution>"#);
    tree.write("Decoy.csproj",r#"<Project><ProjectReference Include="Lib/Lib.csproj"/><PackageReference Include="xunit"/></Project>"#);

    let graph = Graph::load(&tree.project("Lib")).unwrap();

    assert_eq!(
        graph.tests().iter().map(|p| &p.path).collect::<Vec<_>>(),
        [&tests]
    );
}

#[test]
fn single_pass_builds_cover_owner_and_first_four_direct_dependents() {
    let tree = Fixture::new();
    let reference = r#"<Project><ProjectReference Include="Lib/Lib.csproj"/></Project>"#;
    let a = tree.write("A.csproj", reference);
    let b = tree.write("B.csproj", reference);
    let c = tree.write("C.csproj", reference);
    let d = tree.write("D.csproj", reference);
    tree.write("E.csproj", reference);
    tree.write(
        "AA.csproj",
        r#"<Project><ProjectReference Include="A.csproj"/></Project>"#,
    );
    let tool = tree.tool("Lib", CheckKind::Lint);

    let builds = CSharpEcosystem.specialize(&tree.project("Lib"), &tool, &["Foo.cs".into()]);

    let projects: Vec<_> = builds
        .iter()
        .map(|b| PathBuf::from(&b.command.expand_args(&[])[1]))
        .collect();
    assert_eq!(projects, [tree.0.join("Lib/Lib.csproj"), a, b, c, d]);
}

#[test]
fn roslyn_runs_offline_and_writes_to_a_unique_cache_file() {
    let tree = Fixture::new();
    tree.tests("");
    let tool = tree.tool("Lib", CheckKind::Lint);

    let builds = CSharpEcosystem.specialize(&tree.project("Lib"), &tool, &["Foo.cs".into()]);

    assert!(builds.iter().all(|b| {
        let args = b.command.expand_args(&["Foo.cs".into()]);
        args[0] == "build"
            && args[2] == "--no-restore"
            && !args.contains(&"Foo.cs".into())
            && !commands::report_path(b).unwrap().starts_with(&tree.0)
    }));
    assert_ne!(
        commands::report_path(&builds[0]),
        commands::report_path(&builds[1])
    );
}
