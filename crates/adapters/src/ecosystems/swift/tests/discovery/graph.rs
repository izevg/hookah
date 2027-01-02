use super::*;

const DUMP: &str = r#"{"targets":[
    {"name":"Core","type":"regular"},
    {"name":"App","type":"executable","dependencies":[{"byName":["Core",null]}]},
    {"name":"Generate","type":"plugin"},
    {"name":"Inspect","type":"macro","path":"Modules"},
    {"name":"Unit","type":"test","path":"Modules/Unit","dependencies":[{"target":["Core",null]},{"product":["Remote","Library"]}]},
    {"name":"Binary","type":"binary"},
    {"name":"Outside","type":"regular","path":"../External"},
    {"name":"-option","type":"regular"},
    {"name":"foo/bar","type":"test"},
    {"name":"","type":"regular"}
]}"#;

#[test]
fn dump_includes_swift_target_kinds_and_only_local_dependencies() {
    let f = Fixture::new();
    let runner = Runner::new(0, DUMP);

    let graph = Graph::load(
        &f.project.root,
        Some("swift"),
        &CacheConfig::disabled(),
        &runner,
    );

    let calls = runner.calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].program, "swift");
    assert_eq!(calls[0].expand_args(&[]), ["package", "dump-package"]);
    assert_eq!(calls[0].cwd, f.project.root);
    assert_eq!(calls[0].timeout, Duration::from_secs(30));
    let targets = graph.targets;
    assert_eq!(targets.len(), 5);
    assert_eq!(targets[0].dir, native(&["Sources", "Core"]));
    assert_eq!(targets[1].dependencies, ["Core"]);
    assert_eq!(targets[2].dir, native(&["Plugins", "Generate"]));
    assert_eq!(targets[3].dir, native(&["Modules"]));
    assert_eq!(targets[4].dir, native(&["Modules", "Unit"]));
    assert_eq!(targets[4].dependencies, ["Core"]);
    assert!(targets[4].test);
}

#[test]
fn unchanged_manifest_reuses_cached_dump() {
    let f = Fixture::new();
    let cache = CacheConfig::from_lookup(|_| None).in_dir(f.temp.clone());
    Graph::load(
        &f.project.root,
        Some("swift"),
        &cache,
        &Runner::new(0, DUMP),
    );
    let runner = Runner::new(1, "");

    let graph = Graph::load(&f.project.root, Some("swift"), &cache, &runner);

    assert_eq!(graph.targets[2].name, "Generate");
    assert!(runner.calls.borrow().is_empty());
}

#[test]
fn editing_the_manifest_refreshes_the_graph() {
    let f = Fixture::new();
    let cache = CacheConfig::from_lookup(|_| None).in_dir(f.temp.clone());
    Graph::load(
        &f.project.root,
        Some("swift"),
        &cache,
        &Runner::new(0, DUMP),
    );
    f.write(&["Package.swift"], "changed");
    let runner = Runner::new(0, r#"{"targets":[{"name":"New","type":"regular"}]}"#);

    let graph = Graph::load(&f.project.root, Some("swift"), &cache, &runner);

    assert_eq!(graph.targets.len(), 1);
    assert_eq!(graph.targets[0].name, "New");
    assert_eq!(runner.calls.borrow().len(), 1);
}

#[test]
fn invalid_dump_uses_literal_declarations_and_ignores_comments_and_products() {
    let f = Fixture::new();
    f.write(&["Package.swift"],r#"
        // .target(name: "Skip")
        /* * a/b .target(name: "Skip") */
        let note = "quote \" and a trailing backslash \\"
        .library(name: "Ignore", targets: ["A"]),
        .macro(name: "A"), .plugin(name: "Plug", capability: .buildTool()),
        .executableTarget(name: "Tool", dependencies: ["A", .product(name: "Other", package: "External")]),
        .testTarget(name: "Check", dependencies: [.byName(name: "A"), .target(name: "Tool")], path: "Swift Tests"),
        .target(name: "Unclosed"
    "#);
    let runner = Runner::new(0, "broken json");

    let graph = Graph::load(
        &f.project.root,
        Some("swift"),
        &CacheConfig::disabled(),
        &runner,
    );

    let targets = graph.targets;
    assert_eq!(targets.len(), 4);
    assert_eq!(targets[0].dir, native(&["Sources", "A"]));
    assert_eq!(targets[1].dir, native(&["Plugins", "Plug"]));
    assert_eq!(targets[2].dependencies, ["A"]);
    assert_eq!(targets[3].dir, Path::new("Swift Tests"));
    assert_eq!(targets[3].dependencies, ["A", "Tool"]);
}

#[test]
fn fallback_ignores_targets_inside_multiline_block_comments() {
    let f = Fixture::new();
    f.write(
        &["Package.swift"],
        r#"
        /*
        .target(name: "Disabled"),
        */
        .target(name: "Enabled")
    "#,
    );

    let graph = Graph::load(
        &f.project.root,
        None,
        &CacheConfig::disabled(),
        &Runner::new(0, ""),
    );

    assert_eq!(graph.targets.len(), 1);
    assert_eq!(graph.targets[0].name, "Enabled");
}

#[test]
fn fallback_reads_plugin_dependencies_after_the_capability_call() {
    let f = Fixture::new();
    f.write(
        &["Package.swift"],
        r#"
        .plugin(name: "Generate", capability: .buildTool(), dependencies: ["Generator"])
    "#,
    );

    let graph = Graph::load(
        &f.project.root,
        None,
        &CacheConfig::disabled(),
        &Runner::new(0, ""),
    );

    assert_eq!(graph.targets[0].dependencies, ["Generator"]);
}

#[test]
fn failed_dump_is_never_trusted() {
    let f = Fixture::new();
    let runner = Runner::new(1, DUMP);

    let graph = Graph::load(
        &f.project.root,
        Some("swift"),
        &CacheConfig::disabled(),
        &runner,
    );

    assert_eq!(graph.targets[2].name, "Unit");
}

#[test]
fn deepest_target_path_owns_a_file() {
    let f = Fixture::new();
    let runner = Runner::new(0, DUMP);
    let graph = Graph::load(
        &f.project.root,
        Some("swift"),
        &CacheConfig::disabled(),
        &runner,
    );
    let file = native(&["Modules", "Unit", "Tests.swift"]);

    let target = graph.owner(&file).unwrap();

    assert_eq!(target.name, "Unit");
}

#[test]
fn no_manifest_means_no_graph_or_subprocess() {
    let f = Fixture::new();
    let runner = Runner::new(0, DUMP);

    let graph = Graph::load(&f.temp, Some("swift"), &CacheConfig::disabled(), &runner);

    assert!(graph.targets.is_empty());
    assert!(runner.calls.borrow().is_empty());
}
