//! Curated harness entries for compiled ecosystems (Rust, Java, C/C++).

use crate::toolchain::CheckKind;

use super::catalog::{RecommendationEntry, opt, req};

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
