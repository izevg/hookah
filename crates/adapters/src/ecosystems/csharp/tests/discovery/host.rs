use super::*;
use crate::ecosystems::{Ecosystems, cache::CacheConfig};
use std::time::Duration;

#[test]
fn registry_uses_injected_path_to_detect_the_build() {
    let tree = Fixture::new();
    tree.exe("dotnet");
    let registry = Ecosystems::with_cache_and_host(CacheConfig::disabled(), tree.host());
    let expected = tree
        .0
        .join(format!("dotnet{}", std::env::consts::EXE_SUFFIX));

    let chain = registry.detect(&tree.project("Lib")).unwrap();

    let build = chain.of_kind(CheckKind::Lint).next().unwrap();
    assert_eq!(Path::new(&build.command.program), expected);
    assert_eq!(build.name, "dotnet build");
}

// Run under a private HOME and PATH without mutating process-wide environment
// variables in the parallel test harness. Neither SDK placeholder is executed.
fn with_isolated_environment(check: fn(&Path)) {
    const CHILD: &str = "HOOKAH_CSHARP_TEST_HOME";
    if let Some(home) = std::env::var_os(CHILD) {
        check(Path::new(&home));
        return;
    }
    let tree = Fixture::new();
    fs::remove_dir(tree.0.join(".git")).unwrap();
    tree.exe("relative/dotnet");
    tree.exe("sdk/dotnet");
    tree.write("Directory.Build.props", "<unrelated>");
    tree.write("global.json", "{}");
    tree.write(".config/dotnet-tools.json", r#"{"tools":{"csharpier":{}}}"#);
    let path = std::env::join_paths([PathBuf::from("relative"), tree.0.join("sdk")]).unwrap();
    let thread = std::thread::current();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", thread.name().unwrap()])
        .current_dir(&tree.0)
        .env(CHILD, &tree.0)
        .env("HOME", &tree.0)
        .env("USERPROFILE", &tree.0)
        .env("PATH", path)
        .env("HOOKAH_CACHE_DIR", tree.0.join("cache"))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{result:?}"
    );
}

#[test]
fn process_detector_skips_relative_executables_and_stops_before_home() {
    with_isolated_environment(|home| {
        let project = Project {
            root: home.join("Lib"),
            ecosystem: Ecosystem::CSharp,
            manifests: vec![],
        };
        let expected = home
            .join("sdk")
            .join(format!("dotnet{}", std::env::consts::EXE_SUFFIX));

        let chain = CSharpEcosystem.detect(&project).unwrap();

        assert_eq!(chain.tools().len(), 1);
        assert_eq!(Path::new(&chain.tools()[0].command.program), expected);
        assert_eq!(chain.tools()[0].kind, CheckKind::Lint);
    });
}

#[test]
fn repository_boundary_includes_the_checkout_and_excludes_its_parent() {
    let tree = Fixture::new();
    tree.write("Lib/.git", "gitdir: elsewhere");
    tree.write(".config/dotnet-tools.json", r#"{"tools":{"csharpier":{}}}"#);
    tree.exe("dotnet");

    let chain = CSharpEcosystem::detect_with_host(&tree.project("Lib"), &tree.host());

    assert_eq!(chain.of_kind(CheckKind::Format).count(), 0);
}

#[test]
fn legacy_package_runs_its_registered_command_without_the_format_verb() {
    let tree = Fixture::new();
    tree.write(
        ".config/dotnet-tools.json",
        r#"{"tools":{"csharpier":{"version":"0.29.0","commands":["dotnet-csharpier"]}}}"#,
    );

    let format = tree.tool("Lib", CheckKind::Format);

    assert_eq!(
        format.command.expand_args(&["Foo.cs".into()]),
        ["tool", "run", "dotnet-csharpier", "Foo.cs"]
    );
    assert_eq!(format.command.timeout, Duration::from_secs(15));
}

#[test]
fn alias_recognition_is_scoped_to_the_requested_tool() {
    let tree = Fixture::new();
    tree.exe("dotnet");
    tree.write(
        ".config/dotnet-tools.json",
        r#"{"tools":{"custom":{"commands":["other","dotnet-csharpier"],"version":"1.0.0"}}}"#,
    );

    let chain = CSharpEcosystem::detect_with_host(&tree.project("Lib"), &tree.host());

    let format = chain.of_kind(CheckKind::Format).next().unwrap();
    assert_eq!(
        format.command.expand_args(&[]),
        ["tool", "run", "dotnet-csharpier", "format"]
    );
    assert_eq!(chain.of_kind(CheckKind::Mutation).count(), 0);
}

#[test]
fn unrelated_registered_commands_do_not_enable_formatting() {
    let tree = Fixture::new();
    tree.exe("dotnet");
    tree.write(
        ".config/dotnet-tools.json",
        r#"{"tools":{"other":{"commands":["other"]}}}"#,
    );

    let chain = CSharpEcosystem::detect_with_host(&tree.project("Lib"), &tree.host());

    assert_eq!(chain.of_kind(CheckKind::Format).count(), 0);
}

#[test]
fn local_stryker_uses_the_registered_name_when_it_differs_from_the_package() {
    let tree = Fixture::new();
    tree.write(
        ".config/dotnet-tools.json",
        r#"{"tools":{"dotnet-stryker":{"commands":["stryker"]}}}"#,
    );

    let mutation = tree.tool("Lib", CheckKind::Mutation);

    assert_eq!(
        mutation.command.expand_args(&[]),
        [
            "tool",
            "run",
            "stryker",
            "--skip-version-check",
            "--reporter",
            "json"
        ]
    );
    assert_eq!(mutation.command.timeout, Duration::from_secs(480));
}

#[test]
fn package_without_commands_uses_its_default_name() {
    let tree = Fixture::new();
    tree.write(
        ".config/dotnet-tools.json",
        r#"{"tools":{"CSharpier":{"version":"1.4.3"}}}"#,
    );

    let format = tree.tool("Lib", CheckKind::Format);

    assert_eq!(
        format.command.expand_args(&[]),
        ["tool", "run", "csharpier", "format"]
    );
}
