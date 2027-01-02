//! Exercise the installed SDK, compiler, formatter and VSTest runner.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use hookah_adapters::{
    ecosystems::Ecosystems,
    fs::{FileHasher, FsLocator},
    process::runner::ProcessRunner,
};
use hookah_application::ports::{
    CheckRunner, ContentHasher, ProcessOutput, ProjectLocator, ToolchainDetector,
};
use hookah_domain::{
    finding::Severity,
    project::{Ecosystem, Project, locate_project},
    toolchain::{CheckKind, TestSelection, Tool},
};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

struct Fixture(Project);

impl Fixture {
    fn empty(label: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("hookah {label} csharp {}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let root = dunce::canonicalize(root).unwrap();
        Self(Project {
            root,
            ecosystem: Ecosystem::CSharp,
            manifests: vec![],
        })
    }

    fn new() -> Self {
        let fixture = Self::empty("live");
        let root = &fixture.0.root;
        fs::write(root.join(".csharpierrc.json"), "{}").unwrap();
        fs::write(
            root.join("Spec.csproj"),
            r#"<Project Sdk="Microsoft.NET.Sdk">
          <PropertyGroup>
            <TargetFramework>net10.0</TargetFramework>
            <IsTestProject>true</IsTestProject>
            <NuGetAudit>false</NuGetAudit>
          </PropertyGroup>
          <ItemGroup>
            <PackageReference Include="Microsoft.NET.Test.Sdk" Version="17.14.1" />
            <PackageReference Include="xunit" Version="2.9.3" />
            <PackageReference Include="xunit.runner.visualstudio" Version="3.1.5" />
          </ItemGroup>
        </Project>"#,
        )
        .unwrap();
        let setup = Command::new("dotnet")
            .arg("restore")
            .current_dir(root)
            .output()
            .unwrap();
        assert!(setup.status.success(), "{setup:?}");
        fixture
    }
}

#[test]
fn nearest_project_drives_selection_across_a_solution() {
    let fixture = Fixture::empty("offline");
    let root = &fixture.0.root;
    let src = root.join("src");
    let tests = root.join("tests");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&tests).unwrap();
    fs::write(root.join("Repo.csproj"), "<Project/>").unwrap();
    fs::write(src.join("App.csproj"), "<Project/>").unwrap();
    fs::write(root.join("Repo.slnx"),r#"<Solution><Project Path="src/App.csproj"/><Project Path="tests/Spec.csproj"/></Solution>"#).unwrap();
    fs::write(tests.join("Spec.csproj"),r#"<Project><IsTestProject>true</IsTestProject><ProjectReference Include="..\src\App.csproj"/></Project>"#).unwrap();
    fs::write(tests.join("FooTests.cs"), "class FooTests {}").unwrap();
    let source = src.join("Foo.cs");
    fs::write(&source, "class Foo {}").unwrap();
    let manifests = FsLocator::new().manifests_above(&source).unwrap();
    let project = locate_project(&source, &manifests).unwrap();

    let ids = Ecosystems::from_env()
        .select_tests(&project, &[source])
        .unwrap();

    assert_eq!(project.root, src);
    assert_eq!(
        ids,
        TestSelection::Targets(vec![format!(
            "{}::FooTests",
            tests.join("Spec.csproj").display()
        )])
    );
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0.root);
    }
}

fn run(tool: &Tool, targets: &[String]) -> ProcessOutput {
    let args = tool.command.expand_args(targets);
    if tool.kind != CheckKind::Format {
        assert!(args.iter().any(|a| a == "--no-restore"), "{args:?}");
    }
    let output = ProcessRunner.run(&tool.command, targets).unwrap();
    assert!(!output.timed_out, "{output:?}");
    output
}

#[test]
#[ignore = "requires dotnet 10, CSharpier 1.x and NuGet packages"]
fn formats_builds_and_runs_a_selected_xunit_test() {
    let fixture = Fixture::new();
    let project = &fixture.0;
    let file = project.root.join("FooTests.cs");
    let original =
        "using Xunit; public class FooTests{[Fact]public void Works(){int unused;Missing();}}";
    fs::write(&file, original).unwrap();
    let registry = Ecosystems::from_env();
    let chain = registry.detect(project).unwrap();
    let tool = |kind| chain.of_kind(kind).next().unwrap();
    let targets = vec!["FooTests.cs".into()];
    let format = &registry.specialize(project, tool(CheckKind::Format), &targets)[0];
    let before = FileHasher.content_hash(&file).unwrap();

    let formatted = run(format, &targets);

    assert!(formatted.success(), "{formatted:?}");
    assert_ne!(FileHasher.content_hash(&file).unwrap(), before);
    let build = &registry.specialize(project, tool(CheckKind::Lint), &targets)[0];
    let compile = run(build, &targets);
    assert_eq!(compile.exit_code, Some(1), "{compile:?}");
    let log = build
        .command
        .expand_args(&[])
        .into_iter()
        .find_map(|a| {
            Some(PathBuf::from(
                a.strip_prefix("-p:ErrorLog=")?
                    .strip_suffix("%2Cversion=2.1")?,
            ))
        })
        .unwrap();
    assert!(!log.starts_with(&project.root));
    let report = fs::read_to_string(&log).unwrap_or_else(|e| panic!("{e}: {compile:?}"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&report).unwrap()["version"],
        "2.1.0"
    );
    // Ensure diagnostics came from the report even if console output was truncated.
    let sarif_only = ProcessOutput {
        stdout: String::new(),
        stderr: String::new(),
        ..compile
    };
    let found = registry.parse(project, build, &sarif_only).unwrap();
    registry.cleanup_tool(project, build);
    assert!(!log.exists());
    assert!(
        found.iter().any(|f| f.rule.as_deref() == Some("CS0103")
            && f.severity == Severity::Error
            && f.location.path == std::path::Path::new("FooTests.cs")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|f| f.rule.as_deref() == Some("CS0168") && f.severity == Severity::Warning),
        "{found:?}"
    );

    fs::write(
        &file,
        "using Xunit; public class FooTests { [Fact] public void Works() => Assert.True(true); }",
    )
    .unwrap();
    let TestSelection::Targets(ids) = registry
        .select_tests(project, std::slice::from_ref(&file))
        .unwrap()
    else {
        panic!("no tests selected")
    };
    let test = &registry.specialize(project, tool(CheckKind::Test), &ids)[0];
    let output = run(test, &ids);
    let args = test.command.expand_args(&[]);
    let dir = &args
        .windows(2)
        .find(|w| w[0] == "--results-directory")
        .unwrap()[1];
    let name = args
        .iter()
        .find_map(|a| a.strip_prefix("trx;LogFileName="))
        .unwrap();
    let trx = PathBuf::from(dir).join(name);
    assert!(!trx.starts_with(&project.root));
    let results = fs::read_to_string(&trx).unwrap_or_else(|e| panic!("{e}: {output:?}"));
    registry.cleanup_tool(project, test);
    assert!(!trx.exists());
    assert!(!project.root.join("TestResults").exists());
    assert!(output.success(), "{output:?}");
    assert!(
        results.contains("FooTests.Works") && results.contains("outcome=\"Passed\""),
        "{output:?}"
    );

    fs::write(&file, "using Xunit;\npublic class FooTests {\n[Fact] public void Breaks() => Assert.Equal(1, 2);\n}").unwrap();
    let failing = &registry.specialize(project, tool(CheckKind::Test), &ids)[0];
    let failure = run(failing, &ids);
    assert_eq!(failure.exit_code, Some(1), "{failure:?}");
    let trx_only = ProcessOutput {
        stdout: String::new(),
        stderr: String::new(),
        ..failure
    };
    let errors = registry.parse(project, failing, &trx_only).unwrap();
    registry.cleanup_tool(project, failing);
    assert!(!project.root.join("TestResults").exists());
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].location.to_string(), "FooTests.cs:3");
    assert!(errors[0].message.contains("FooTests.Breaks"), "{errors:?}");
}
