//! Adapter boundary tests. The ignored cases exercise the installed Swift toolchain.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use hookah_adapters::{
    config::env::Host, ecosystems::Ecosystems, ecosystems::cache::CacheConfig, fs::FsLocator,
    process::ProcessRunner,
};
use hookah_application::ports::{CheckRunner, ProcessOutput, ProjectLocator, ToolchainDetector};
use hookah_domain::{
    finding::{Finding, Severity},
    project::{Ecosystem, Project, locate_project},
    toolchain::{TestSelection, Tool},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

const MANIFEST: &str = r#"// swift-tools-version: 6.0
import PackageDescription
let library = "MathKit"
let package = Package(name: library, targets: [
    .target(name: library),
    .testTarget(name: "MathKitTests", dependencies: [.target(name: library)])
])
"#;
const CODE: &str = "public func value()->Int{return 2}\n";
const SOURCE: &[&str] = &["Sources", "MathKit", "Value.swift"];
const TEST: &[&str] = &["Tests", "MathKitTests", "ValueTests.swift"];

// Muter creates its working copy and logs beside the package.
struct Package(Project, PathBuf);

impl Package {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let scratch = std::env::temp_dir().join(format!(
            "hookah swift {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&scratch).unwrap();
        let root = scratch.join("Package");
        fs::create_dir(&root).unwrap();
        let package = Self(
            Project {
                root: dunce::canonicalize(root).unwrap(),
                ecosystem: Ecosystem::Swift,
                manifests: vec![],
            },
            scratch,
        );
        package.write(&["Package.swift"], MANIFEST);
        package.write(SOURCE, CODE);
        package
    }

    fn path(&self, parts: &[&str]) -> PathBuf {
        let mut path = self.0.root.clone();
        path.extend(parts);
        path
    }

    fn write(&self, parts: &[&str], text: &str) {
        let file = self.path(parts);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn tool(&self, name: &str) -> Tool {
        let tools = Ecosystems::from_env().detect(&self.0).unwrap();
        tools
            .tools()
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("missing {name}: {tools:?}"))
            .clone()
    }

    fn run(&self, name: &str) -> (ProcessOutput, Vec<Finding>) {
        let registry = Ecosystems::from_env();
        let source = self.path(SOURCE);
        let targets = if name == "swift test" {
            let TestSelection::Targets(targets) =
                registry.select_tests(&self.0, &[source]).unwrap()
            else {
                panic!("SwiftPM did not select MathKitTests")
            };
            targets
        } else {
            vec![source.to_string_lossy().into_owned()]
        };
        self.run_targets(name, &targets)
    }

    fn run_targets(&self, name: &str, targets: &[String]) -> (ProcessOutput, Vec<Finding>) {
        let registry = Ecosystems::from_env();
        let tools = registry.specialize(&self.0, &self.tool(name), targets);
        let tool = tools.first().expect("no specialized command");
        let out = ProcessRunner.run(&tool.command, targets).unwrap();
        let parsed = registry.parse(&self.0, tool, &out);
        registry.cleanup_tool(&self.0, tool);
        let findings = parsed.unwrap_or_else(|e| panic!("{e:?} {out:?}"));
        (out, findings)
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.1);
    }
}

#[test]
#[cfg(unix)]
#[ignore = "requires Muter 17, SwiftPM and XCTest"]
fn muter_runs_only_the_two_selected_sources() {
    let pkg = Package::new();
    let first = &["Sources", "MathKit", "First.swift"];
    let second = &["Sources", "MathKit", "Second.swift"];
    pkg.write(first, "func first(_ x: Int) -> Bool { x > 0 }\n");
    pkg.write(second, "func second(_ x: Int) -> Bool { x > 0 }\n");
    pkg.write(
        SOURCE,
        "public func value() -> Int { 2 }\nfunc third(_ x: Int) -> Bool { x > 0 }\n",
    );
    pkg.write(TEST, &xctest(2));
    pkg.write(&["muter.conf.json"],r#"{"executable":"/usr/bin/env","arguments":["swift","test","--jobs","2","--disable-automatic-resolution"]}"#);
    let expected = [first, second].map(|parts| parts.iter().collect::<PathBuf>());
    let targets = [first, second].map(|parts| pkg.path(parts).to_string_lossy().into_owned());

    let (output, found) = pkg.run_targets("muter", &targets);

    assert!(output.success(), "{output:?}");
    let mut paths: Vec<_> = found.into_iter().map(|f| f.location.path).collect();
    paths.sort();
    assert_eq!(paths, expected, "{output:?}");
}

#[test]
fn nearest_package_owns_the_source_without_tools() {
    let pkg = Package::new();
    pkg.write(
        &["Inner", "Package.swift"],
        r#".target(name: "App"), .testTarget(name: "Checks", dependencies: ["App"])"#,
    );
    let file = pkg.path(&["Inner", "Sources", "App", "A.swift"]);
    let manifests = FsLocator::new().manifests_above(&file).unwrap();
    let project = locate_project(&file, &manifests).unwrap();
    let registry = Ecosystems::with_cache_and_host(
        CacheConfig::disabled(),
        Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        },
    );

    let selection = registry.select_tests(&project, &[file]).unwrap();

    assert_eq!(project.root, pkg.path(&["Inner"]));
    assert_eq!(
        selection,
        TestSelection::Targets(vec!["^Checks[./]".into()])
    );
}

#[test]
#[ignore = "requires SwiftPM"]
fn evaluated_manifest_resolves_nonliteral_targets() {
    let pkg = Package::new();
    let registry = Ecosystems::from_env();
    let source = pkg.path(SOURCE).to_string_lossy().into_owned();

    let builds = registry.specialize(&pkg.0, &pkg.tool("swift build"), &[source]);

    let names: Vec<_> = builds
        .iter()
        .map(|t| t.command.expand_args(&[]).pop().unwrap())
        .collect();
    assert_eq!(names, ["MathKit", "MathKitTests"]);
}

#[test]
#[ignore = "requires SwiftFormat"]
fn swiftformat_rewrites_source() {
    let pkg = Package::new();
    pkg.write(&[".swiftformat"], "--swiftversion 6.0\n");

    let (out, _) = pkg.run("swiftformat");

    assert!(out.success(), "{out:?}");
    assert!(
        fs::read_to_string(pkg.path(SOURCE))
            .unwrap()
            .contains("value() -> Int")
    );
}

#[test]
#[ignore = "requires Swift 6"]
fn apple_format_rewrites_source() {
    let pkg = Package::new();
    pkg.write(&[".swift-format.json"], "{}");

    let (out, _) = pkg.run("swift format");

    assert!(out.success(), "{out:?}");
    assert!(
        fs::read_to_string(pkg.path(SOURCE))
            .unwrap()
            .contains("value() -> Int")
    );
}

#[test]
#[ignore = "requires Swift 6"]
fn apple_lint_reports_spacing() {
    let pkg = Package::new();
    pkg.write(&[".swift-format"], "{}");

    let (out, found) = pkg.run("swift format lint");

    assert!(!out.success(), "{out:?}");
    assert!(
        found
            .iter()
            .any(|f| f.location.line == Some(1) && f.rule.is_some()),
        "{found:?}"
    );
}

#[test]
#[ignore = "requires SwiftLint"]
fn swiftlint_detects_force_cast() {
    let pkg = Package::new();
    pkg.write(&[".swiftlint.yml"], "only_rules:\n  - force_cast\n");
    pkg.write(SOURCE, "let number = value as! Int\n");

    let (_, found) = pkg.run("swiftlint");

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].rule.as_deref(), Some("force_cast"));
    assert_eq!(found[0].location.line, Some(1));
}

#[test]
#[ignore = "requires SwiftPM"]
fn compiler_reports_source_error() {
    let pkg = Package::new();
    pkg.write(TEST, "import MathKit\n");
    pkg.write(SOURCE, "public let number: Int = \"bad\"\n");

    let (out, found) = pkg.run("swift build");

    assert!(!out.success());
    assert!(
        found.iter().any(|f| f.severity == Severity::Error
            && f.location.line == Some(1)
            && f.message.contains("Int")),
        "{found:?}"
    );
}

fn xctest(expected: i32) -> String {
    format!(
        "import XCTest\nimport MathKit\nfinal class ValueTests: XCTestCase {{\n func testValue() {{ XCTAssertEqual(MathKit.value(), {expected}) }}\n}}\n"
    )
}

#[test]
#[ignore = "requires SwiftPM and XCTest"]
fn selected_xctest_passes() {
    let pkg = Package::new();
    pkg.write(TEST, &xctest(2));

    let (out, found) = pkg.run("swift test");

    assert!(out.success() && out.stdout.contains("testValue"), "{out:?}");
    assert!(found.is_empty());
}

#[test]
#[ignore = "requires SwiftPM and XCTest"]
fn selected_xctest_failure_has_a_line() {
    let pkg = Package::new();
    pkg.write(TEST, &xctest(3));

    let (out, found) = pkg.run("swift test");

    assert!(!out.success());
    assert!(
        found
            .iter()
            .any(|f| f.location.line == Some(4) && f.message.contains("XCTAssertEqual")),
        "{found:?} {out:?}"
    );
}

#[test]
#[ignore = "requires Swift Testing"]
fn swift_testing_expectation_failure_has_a_line() {
    let pkg = Package::new();
    pkg.write(TEST,"import Testing\nimport MathKit\nstruct ValueTests {\n @Test func badValue() { #expect(value() == 3) }\n}\n");

    let (out, found) = pkg.run("swift test");

    assert!(!out.success(), "{out:?}");
    assert!(
        found
            .iter()
            .any(|f| pkg.0.root.join(&f.location.path) == pkg.path(TEST)
                && f.location.line == Some(4)
                && f.message.contains("Expectation failed")),
        "{found:?} {out:?}"
    );
}

#[test]
#[ignore = "requires SwiftPM and Periphery"]
fn periphery_reads_the_existing_index() {
    let pkg = Package::new();
    pkg.write(TEST, &xctest(2));
    pkg.write(&[".periphery.yml"], "retain_public: true\n");
    pkg.write(
        SOURCE,
        "public func value() -> Int { 2 }\nfunc deadFunction() {}\n",
    );
    let (build, _) = pkg.run("swift test");
    assert!(build.success(), "{build:?}");

    let (out, found) = pkg.run("periphery");

    assert!(
        found
            .iter()
            .any(|f| f.location.line == Some(2) && f.message.contains("deadFunction")),
        "{out:?} {found:?}"
    );
}
