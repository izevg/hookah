//! Curated harness entries for compiled ecosystems (Rust, Java, C/C++, C#, Swift).

use crate::toolchain::CheckKind;

use super::catalog::{RecommendationEntry, opt, req};

pub(super) const SWIFT_ENTRIES: &[RecommendationEntry] = &[
    opt(
        CheckKind::Format,
        "Apple swift format (Swift 6+)",
        "SwiftFormat (Nick Lockwood)",
        "Use the formatter bundled with Swift 6+ or pin SwiftFormat and commit .swiftformat",
    ),
    req(
        CheckKind::Lint,
        "SwiftLint",
        "Apple swift format lint --strict",
        "Configure .swiftlint.yml and run `swiftlint lint --reporter json --quiet`",
    ),
    opt(
        CheckKind::Typecheck,
        "SwiftPM",
        "none",
        "Run `swift build` in Swift 6 language mode for strict concurrency and Sendable checks",
    ),
    opt(
        CheckKind::Architecture,
        "SwiftPM target boundaries + SwiftLint custom_rules",
        "none",
        "Declare target dependencies in Package.swift and add custom_rules to .swiftlint.yml",
    ),
    opt(
        CheckKind::Unused,
        "Periphery",
        "none",
        "Build the package, then run `periphery scan --format json --skip-build`",
    ),
    req(
        CheckKind::Test,
        "Swift Testing + XCTest",
        "none",
        "Add a SwiftPM test target and run `swift test`",
    ),
    opt(
        CheckKind::Mutation,
        "Muter",
        "none",
        "Run `muter run --files-to-mutate ...` with the relevant source files",
    ),
    opt(
        CheckKind::Slop,
        "Native hookah-slop (Evidence Vector v2)",
        "none",
        "Use a Hookah version with native Swift analysis and configure thresholds in [slop] if needed",
    ),
];

pub(super) const CSHARP_ENTRIES: &[RecommendationEntry] = &[
    opt(
        CheckKind::Format,
        "CSharpier",
        "none",
        "Pin CSharpier in a .NET tool manifest and run `dotnet csharpier format`",
    ),
    req(
        CheckKind::Lint,
        "Roslyn SDK analyzers + Roslynator.Analyzers + Meziantou.Analyzer",
        "none",
        "Add the analyzer packages and set AnalysisLevel=latest-all and EnforceCodeStyleInBuild=true",
    ),
    opt(
        CheckKind::Typecheck,
        "Roslyn csc",
        "none",
        "Set <Nullable>enable</Nullable> in the project and run `dotnet build --no-restore`",
    ),
    opt(
        CheckKind::Architecture,
        "NetArchTest.Rules + Microsoft.CodeAnalysis.BannedApiAnalyzers",
        "ArchUnitNET + Microsoft.CodeAnalysis.BannedApiAnalyzers",
        "Add architecture tests and configure banned APIs in BannedSymbols.txt",
    ),
    opt(
        CheckKind::Unused,
        "Roslyn + Roslynator",
        "none",
        "Enable IDE0005, IDE0051, IDE0052, IDE0059, IDE0060, CS0162, CS0168, CS0219, RCS1213, and RCS1163",
    ),
    req(
        CheckKind::Test,
        "xUnit.net (v2/v3)",
        "TUnit / NUnit / MSTest",
        "Add a test project and run `dotnet test`",
    ),
    opt(
        CheckKind::Mutation,
        "Stryker.NET",
        "none",
        "Pin dotnet-stryker in a .NET tool manifest and run `dotnet stryker`",
    ),
    opt(
        CheckKind::Slop,
        "Built-in Hookah slop",
        "none",
        "Use a Hookah version with native C# analysis and configure thresholds in [slop] if needed",
    ),
];

pub(super) const RUST_ENTRIES: &[RecommendationEntry] = &[
    opt(
        CheckKind::Format,
        "rustfmt",
        "none",
        "Included with rustup (`rustup component add rustfmt`)",
    ),
    req(
        CheckKind::Lint,
        "Clippy",
        "none",
        "Included with rustup (`rustup component add clippy`)",
    ),
    opt(
        CheckKind::Typecheck,
        "rustc (via Clippy)",
        "none",
        "Runs automatically with Clippy on every edit",
    ),
    opt(
        CheckKind::Architecture,
        "Cargo workspace crates",
        "none",
        "Split layers into workspace crates so Cargo enforces dependency direction",
    ),
    opt(
        CheckKind::Unused,
        "rustc + Clippy lints",
        "none",
        "Enable dead_code, unused_imports, and unreachable_pub warnings",
    ),
    req(
        CheckKind::Test,
        "cargo test",
        "none",
        "Built into Cargo; keep heavy suites in tests/integration* or tests/e2e*",
    ),
    opt(
        CheckKind::Mutation,
        "cargo-mutants",
        "none",
        "Install with `cargo install --locked cargo-mutants` or pin in mise",
    ),
    opt(
        CheckKind::Slop,
        "polyscan",
        "Built-in Hookah slop",
        "Install polyscan and add polyscan.toml (or [slop.external].engines)",
    ),
];

pub(super) const JAVA_ENTRIES: &[RecommendationEntry] = &[
    opt(
        CheckKind::Format,
        "Spotless",
        "none",
        "Configure spotless-maven-plugin or com.diffplug.spotless in Gradle",
    ),
    req(
        CheckKind::Lint,
        "Checkstyle + PMD + SpotBugs",
        "Any subset of the three",
        "Add Maven/Gradle plugins; enable XML report output for SpotBugs in Gradle",
    ),
    opt(
        CheckKind::Typecheck,
        "javac",
        "none",
        "Runs automatically through Maven test-compile or Gradle compileTestJava",
    ),
    opt(
        CheckKind::Architecture,
        "ArchUnit",
        "none",
        "Add ArchUnit test classes; they run with unit tests at stop",
    ),
    opt(
        CheckKind::Unused,
        "PMD + SpotBugs",
        "none",
        "Enable unused code rulesets inside PMD and SpotBugs",
    ),
    req(
        CheckKind::Test,
        "JUnit 5",
        "JUnit 4",
        "Use Maven Surefire or Gradle test; tag heavy tests @Tag(\"integration\")",
    ),
    opt(
        CheckKind::Mutation,
        "PIT (pitest)",
        "none",
        "Configure org.pitest:pitest-maven or info.solidsoft.pitest with XML output",
    ),
    opt(
        CheckKind::Slop,
        "polyscan",
        "Built-in Hookah slop",
        "Install polyscan and add polyscan.toml (or [slop.external].engines)",
    ),
];

pub(super) const CPP_ENTRIES: &[RecommendationEntry] = &[
    opt(
        CheckKind::Format,
        "clang-format",
        "none",
        "Install LLVM clang-format and commit .clang-format",
    ),
    req(
        CheckKind::Lint,
        "clang-tidy",
        "none",
        "Commit .clang-tidy and export compile_commands.json from CMake or Meson",
    ),
    opt(
        CheckKind::Typecheck,
        "clang (-fsyntax-only)",
        "Covered by clang-tidy",
        "Opt in with [cpp].typecheck = \"clang\" when clang-tidy is not enabled",
    ),
    opt(
        CheckKind::Architecture,
        "clang-tidy include hygiene",
        "none",
        "Enable misc-include-cleaner in .clang-tidy",
    ),
    opt(
        CheckKind::Unused,
        "clang-tidy unused checks",
        "none",
        "Enable misc-unused-* and deadcode.* checks in .clang-tidy",
    ),
    req(
        CheckKind::Test,
        "CMake + CTest (Ninja)",
        "CMake + CTest (Unix Makefiles)",
        "Configure CMake with -G Ninja -DCMAKE_EXPORT_COMPILE_COMMANDS=ON and [[cpp.test]]",
    ),
    opt(
        CheckKind::Mutation,
        "Not wired in Hookah 0.9.0",
        "none",
        "Planned for a future release",
    ),
    opt(
        CheckKind::Slop,
        "polyscan",
        "Built-in Hookah slop",
        "Install polyscan and add polyscan.toml (or [slop.external].engines)",
    ),
];
