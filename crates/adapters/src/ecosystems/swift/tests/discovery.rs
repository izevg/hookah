mod graph;
use super::*;

fn argv(chain: &Toolchain, name: &str) -> Vec<String> {
    chain
        .tools()
        .iter()
        .find(|tool| tool.name == name)
        .unwrap()
        .command
        .expand_args(&["X.swift".into()])
}

#[test]
fn detector_returns_swiftpm_commands_from_the_injected_path() {
    let f = Fixture::new();
    f.exe("swift");
    let detector = SwiftEcosystem::new(Arc::new(f.host()), CacheConfig::disabled());

    let chain = ToolchainDetector::detect(&detector, &f.project).unwrap();

    assert_eq!(
        chain
            .of_kind(CheckKind::Typecheck)
            .next()
            .map(|t| t.name.as_str()),
        Some("swift build")
    );
    assert_eq!(
        chain
            .of_kind(CheckKind::Test)
            .next()
            .map(|t| t.name.as_str()),
        Some("swift test")
    );
}

#[test]
fn empty_path_and_missing_manifest_never_probe_swift() {
    let f = Fixture::new();
    f.exe("swift");
    f.write(&[".swift-format"], "{}");
    fs::remove_file(f.path(&["Package.swift"])).unwrap();
    let runner = Runner::new(0, "");

    let chain = commands::detect(&f.project.root, &f.host(), &runner);

    assert!(chain.is_empty());
    assert!(runner.calls.borrow().is_empty());
}

#[test]
fn configuration_without_executables_does_not_enable_commands() {
    let f = Fixture::new();
    [
        ".swiftformat",
        ".swift-format",
        ".swiftlint.yaml",
        ".periphery.yml",
        "muter.conf.json",
    ]
    .iter()
    .for_each(|config| {
        f.write(&[config], "");
    });
    fs::create_dir_all(f.path(&[".build", "debug", "index", "store"])).unwrap();

    let tools = f.registry.detect(&f.project).unwrap();

    assert!(tools.is_empty());
}

#[test]
fn discovered_commands_use_the_timeout_for_their_check_kind() {
    let f = Fixture::new();
    f.exe("swift");
    f.exe("muter");
    f.write(&[".swift-format"], "{}");
    f.write(&["muter.conf.yml"], "");
    let runner = Runner::new(0, "6.3.0");

    let tools = commands::detect(&f.project.root, &f.host(), &runner);

    assert_eq!(runner.calls.borrow()[0].timeout, Duration::from_secs(15));
    let timeout = |kind| tools.of_kind(kind).next().unwrap().command.timeout;
    assert_eq!(timeout(CheckKind::Format), Duration::from_secs(15));
    assert_eq!(timeout(CheckKind::Lint), Duration::from_secs(15));
    assert_eq!(timeout(CheckKind::Typecheck), Duration::from_secs(120));
    assert_eq!(timeout(CheckKind::Test), Duration::from_secs(300));
    assert_eq!(timeout(CheckKind::Mutation), Duration::from_secs(480));
}

#[test]
fn installed_tools_alone_only_enable_locked_swiftpm_commands() {
    let f = Fixture::new();
    ["swift", "swiftlint", "swiftformat", "muter", "periphery"]
        .iter()
        .for_each(|name| f.exe(name));
    f.write(&["Package.resolved"], "{}");
    let runner = Runner::new(0, "");

    let tools = commands::detect(&f.project.root, &f.host(), &runner);

    assert_eq!(tools.tools().len(), 2);
    assert_eq!(
        argv(&tools, "swift build"),
        ["build", "--disable-automatic-resolution"]
    );
    assert_eq!(
        argv(&tools, "swift test"),
        ["test", "--disable-automatic-resolution"]
    );
    assert!(runner.calls.borrow().is_empty());
}

#[test]
fn prefers_swiftformat_and_runs_both_linters() {
    let f = Fixture::new();
    f.exe("swift");
    f.exe("swiftformat");
    f.exe("swiftlint");
    let lint = f.write(&[".swiftlint.yml"], "");
    let format = f.write(&[".swiftformat"], "");
    let apple = f.write(&[".swift-format.json"], "{}");
    let runner = Runner::new(0, "6.3.0");

    let tools = commands::detect(&f.project.root, &f.host(), &runner);

    assert_eq!(
        runner.calls.borrow()[0].expand_args(&[]),
        ["format", "--version"]
    );
    assert_eq!(tools.of_kind(CheckKind::Format).count(), 1);
    assert_eq!(tools.of_kind(CheckKind::Lint).count(), 2);
    assert_eq!(
        argv(&tools, "swiftformat"),
        [
            "--cache",
            "ignore",
            "--config",
            format.to_str().unwrap(),
            "X.swift"
        ]
    );
    assert_eq!(
        argv(&tools, "swift format lint"),
        [
            "format",
            "lint",
            "--strict",
            "--configuration",
            apple.to_str().unwrap(),
            "X.swift"
        ]
    );
    let args = argv(&tools, "swiftlint");
    assert_eq!(
        &args[..5],
        ["lint", "--reporter", "json", "--quiet", "--cache-path"]
    );
    assert!(!Path::new(&args[5]).starts_with(&f.project.root));
    assert_eq!(&args[6..], ["--config", lint.to_str().unwrap(), "X.swift"]);
}

#[test]
fn unavailable_swift_format_does_not_disable_swiftpm() {
    let f = Fixture::new();
    f.exe("swift");
    f.write(&[".swift-format"], "{}");

    let tools = commands::detect(&f.project.root, &f.host(), &Runner::new(1, ""));

    assert_eq!(tools.tools().len(), 2);
    assert_eq!(tools.of_kind(CheckKind::Format).count(), 0);
    assert_eq!(tools.of_kind(CheckKind::Lint).count(), 0);
}

#[test]
fn apple_formatter_is_used_if_configured_swiftformat_is_missing() {
    let f = Fixture::new();
    f.exe("swift");
    let apple = f.write(&[".swift-format"], "{}");
    f.write(&[".swiftformat"], "");

    let tools = commands::detect(&f.project.root, &f.host(), &Runner::new(0, "6.3"));

    assert_eq!(
        argv(&tools, "swift format"),
        [
            "format",
            "format",
            "--in-place",
            "--configuration",
            apple.to_str().unwrap(),
            "X.swift"
        ]
    );
    assert_eq!(tools.of_kind(CheckKind::Lint).count(), 1);
}

#[test]
fn nearest_repository_config_wins_and_parent_is_out_of_scope() {
    let f = Fixture::new();
    f.exe("swiftlint");
    f.exe("muter");
    let repo = f.project.root.parent().unwrap();
    fs::create_dir(repo.join(".git")).unwrap();
    let config = repo.join(".swiftlint.yaml");
    fs::write(&config, "").unwrap();
    fs::write(repo.parent().unwrap().join("muter.conf.json"), "").unwrap();

    let tools = commands::detect(&f.project.root, &f.host(), &Runner::new(0, ""));

    assert_eq!(tools.tools().len(), 1);
    assert_eq!(argv(&tools, "swiftlint")[7], config.to_str().unwrap());
}

#[test]
fn package_config_overrides_repository_config() {
    let f = Fixture::new();
    f.exe("swiftlint");
    let repo = f.project.root.parent().unwrap();
    fs::create_dir(repo.join(".git")).unwrap();
    fs::write(repo.join(".swiftlint.yml"), "").unwrap();
    let local = f.write(&[".swiftlint.yaml"], "");

    let tools = commands::detect(&f.project.root, &f.host(), &Runner::new(0, ""));

    assert_eq!(argv(&tools, "swiftlint")[7], local.to_str().unwrap());
}

#[test]
fn ignores_home_even_when_it_is_a_repository() {
    let f = Fixture::new();
    f.exe("swiftformat");
    fs::write(f.temp.join(".swiftformat"), "").unwrap();
    fs::create_dir(f.temp.join(".git")).unwrap();

    let tools = commands::detect(&f.project.root, &f.host(), &Runner::new(0, ""));

    assert!(tools.is_empty());
}

#[test]
fn periphery_requires_an_index() {
    let f = Fixture::new();
    f.exe("periphery");
    f.write(&[".periphery.yml"], "");

    let tools = commands::detect(&f.project.root, &f.host(), &Runner::new(0, ""));

    assert!(tools.is_empty());
}

#[test]
fn periphery_reuses_index_and_disables_the_update_check() {
    let f = Fixture::new();
    f.exe("periphery");
    let config = f.write(&[".periphery.yml"], "");
    let index = f.path(&[".build", "debug", "index", "store"]);
    fs::create_dir_all(&index).unwrap();

    let tools = commands::detect(&f.project.root, &f.host(), &Runner::new(0, ""));

    assert_eq!(
        argv(&tools, "periphery"),
        [
            "scan",
            "--format",
            "json",
            "--skip-build",
            "--disable-update-check",
            "--index-store-path",
            index.to_str().unwrap(),
            "--config",
            config.to_str().unwrap()
        ]
    );
}

#[test]
fn muter_17_defers_file_selection_and_skips_update_checks() {
    let f = Fixture::new();
    f.exe("muter");
    let config = f.write(&["muter.conf.yml"], "");

    let tools = commands::detect(&f.project.root, &f.host(), &Runner::new(0, ""));

    assert_eq!(
        argv(&tools, "muter"),
        [
            "run",
            "--format",
            "json",
            "--skip-update-check",
            "--skip-coverage",
            "--configuration",
            config.to_str().unwrap()
        ]
    );
}
