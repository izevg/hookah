//! Stack-harness recommendations and session-start completeness checks.
//!
//! Pure domain data and rules: no I/O, no package installs, no external dependencies.
//! A project's harness is considered incomplete when no quality/testing tools are detected
//! or when at least one required check kind ([`CheckKind::Lint`] or [`CheckKind::Test`]) is
//! absent.

mod catalog;
mod stacks_compiled;
mod stacks_script;

use std::fmt;

use crate::project::Ecosystem;
use crate::toolchain::{CheckKind, Toolchain};

pub use catalog::{
    DISCLAIMER, RecommendationEntry, StackId, StackRecommendation, all_stacks, recommendation_for,
};

/// Check kinds required for a baseline quality and testing harness.
///
/// Mutation testing is intentionally optional for this check: projects should start with
/// automated linting and tests before layering mutation testing on top.
pub const REQUIRED_HARNESS_CHECKS: &[CheckKind] = &[CheckKind::Lint, CheckKind::Test];

/// How a detected project's toolchain falls short of the baseline quality/testing harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessGap {
    /// No quality or testing tools were detected for the project.
    Empty,
    /// Some tools exist, but one or more required checks (`lint`, `test`) are absent.
    MissingRequired(Vec<CheckKind>),
}

/// Evaluates whether a detected project toolchain is missing its baseline quality/testing harness.
///
/// Fails open when detection itself reported an error so a missing runtime (for example `cargo`
/// absent from `PATH`) never produces a false recommendation hint.
pub fn assess_harness(toolchain: &Toolchain) -> Option<HarnessGap> {
    if toolchain.detection_error().is_some() {
        return None;
    }
    if toolchain.tools().is_empty() {
        return Some(HarnessGap::Empty);
    }
    let missing: Vec<CheckKind> = REQUIRED_HARNESS_CHECKS
        .iter()
        .copied()
        .filter(|&kind| toolchain.of_kind(kind).next().is_none())
        .collect();
    if missing.is_empty() {
        None
    } else {
        Some(HarnessGap::MissingRequired(missing))
    }
}

/// Formats a compact, non-blocking `SessionStart` advisory pointing the agent to `hookah recommend`.
pub fn format_session_hint(ecosystem: Ecosystem, gap: &HarnessGap) -> String {
    match gap {
        HarnessGap::Empty => format!(
            "hookah: this {} project has no detected quality or testing harness. Run `hookah recommend` for recommended tools (disable with HOOKAH_NO_HINTS=1 or [hints] enabled = false).",
            ecosystem.name()
        ),
        HarnessGap::MissingRequired(missing) => {
            let names = join_kind_names(missing);
            format!(
                "hookah: this {} project is missing required check(s): {names}. Run `hookah recommend` for recommended tools (disable with HOOKAH_NO_HINTS=1 or [hints] enabled = false).",
                ecosystem.name()
            )
        }
    }
}

fn join_kind_names(kinds: &[CheckKind]) -> String {
    kinds
        .iter()
        .map(|kind| kind.name())
        .collect::<Vec<_>>()
        .join(", ")
}

impl fmt::Display for StackId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::toolchain::{CommandSpec, Tool};

    use super::*;

    fn tool(name: &str, kind: CheckKind) -> Tool {
        Tool {
            name: name.into(),
            kind,
            command: CommandSpec::new(name, vec![], "/r", Duration::from_secs(1)),
        }
    }

    #[test]
    fn empty_toolchain_reports_empty_gap() {
        assert_eq!(
            assess_harness(&Toolchain::default()),
            Some(HarnessGap::Empty)
        );
    }

    #[test]
    fn detection_error_fails_open_with_no_gap() {
        let tc = Toolchain::default().with_detection_error("cargo not found");
        assert_eq!(assess_harness(&tc), None);
    }

    #[test]
    fn missing_test_or_lint_reports_missing_required() {
        let only_lint = Toolchain::new(vec![tool("ruff", CheckKind::Lint)]);
        assert_eq!(
            assess_harness(&only_lint),
            Some(HarnessGap::MissingRequired(vec![CheckKind::Test]))
        );

        let only_test = Toolchain::new(vec![tool("pytest", CheckKind::Test)]);
        assert_eq!(
            assess_harness(&only_test),
            Some(HarnessGap::MissingRequired(vec![CheckKind::Lint]))
        );

        let only_format = Toolchain::new(vec![tool("prettier", CheckKind::Format)]);
        assert_eq!(
            assess_harness(&only_format),
            Some(HarnessGap::MissingRequired(vec![
                CheckKind::Lint,
                CheckKind::Test
            ]))
        );
    }

    #[test]
    fn lint_and_test_satisfy_baseline_without_mutation() {
        let tc = Toolchain::new(vec![
            tool("eslint", CheckKind::Lint),
            tool("vitest", CheckKind::Test),
        ]);
        assert_eq!(assess_harness(&tc), None);
    }

    #[test]
    fn session_hint_mentions_recommend_and_opt_out() {
        let empty = format_session_hint(Ecosystem::Node, &HarnessGap::Empty);
        assert!(empty.contains("node"));
        assert!(empty.contains("hookah recommend"));
        assert!(empty.contains("HOOKAH_NO_HINTS=1"));
        assert!(empty.contains("[hints] enabled = false"));

        let partial = format_session_hint(
            Ecosystem::Python,
            &HarnessGap::MissingRequired(vec![CheckKind::Test]),
        );
        assert!(partial.contains("python"));
        assert!(partial.contains("test"));
        assert!(partial.contains("hookah recommend"));
    }

    #[test]
    fn catalog_covers_all_stacks_and_required_kinds() {
        let kinds = [CheckKind::Lint, CheckKind::Test, CheckKind::Mutation];

        let required: Vec<_> = all_stacks()
            .iter()
            .map(|stack| {
                kinds.map(|kind| stack.entries.iter().any(|e| e.kind == kind && e.required))
            })
            .collect();

        assert_eq!(required, [[true, true, false]; 8]);
        assert!(DISCLAIMER.contains("sponsored"));
    }

    #[test]
    fn stack_id_parses_aliases() {
        assert_eq!(StackId::from_name("ts"), Some(StackId::Node));
        assert_eq!(StackId::from_name("TypeScript"), Some(StackId::Node));
        assert_eq!(StackId::from_name("py"), Some(StackId::Python));
        assert_eq!(StackId::from_name("rs"), Some(StackId::Rust));
        assert_eq!(StackId::from_name("java"), Some(StackId::Java));
        assert_eq!(StackId::from_name("php"), Some(StackId::Php));
        assert_eq!(StackId::from_name("c++"), Some(StackId::Cpp));
        assert_eq!(StackId::from_name("cpp"), Some(StackId::Cpp));
        assert_eq!(StackId::from_name("unknown"), None);
    }

    #[test]
    fn stack_id_display_names_labels_and_lookup_match() {
        assert_eq!(StackId::Node.name(), "node");
        assert_eq!(StackId::Node.label(), "TypeScript / JavaScript");
        assert_eq!(StackId::Node.to_string(), "node");
        assert_eq!(StackId::Python.name(), "python");
        assert_eq!(StackId::Python.label(), "Python");
        assert_eq!(StackId::Python.to_string(), "python");
        assert_eq!(recommendation_for(StackId::Python).id, StackId::Python);
        assert_eq!(recommendation_for(StackId::Cpp).id, StackId::Cpp);
    }

    #[test]
    fn csharp_aliases_resolve_to_the_canonical_stack() {
        let aliases = ["csharp", "cs", "dotnet", " C# "];

        let parsed = aliases.map(StackId::from_name);

        assert_eq!(parsed, [Some(StackId::CSharp); 4]);
    }

    #[test]
    fn parses_swift_stack_name() {
        let name = "swift";

        let id = StackId::from_name(name);

        assert_eq!(id, Some(StackId::Swift));
    }

    #[test]
    fn parses_swiftpm_stack_alias() {
        let name = " SwiftPM ";

        let id = StackId::from_name(name);

        assert_eq!(id, Some(StackId::Swift));
    }

    #[test]
    fn parses_spm_stack_alias() {
        let name = "spm";

        let id = StackId::from_name(name);

        assert_eq!(id, Some(StackId::Swift));
    }

    #[test]
    fn detected_swift_projects_get_the_swift_harness_matrix() {
        let ecosystem = Ecosystem::Swift;

        let stack = recommendation_for(StackId::from_ecosystem(ecosystem));
        let identity = (stack.id.name(), stack.id.label());
        let entries: Vec<_> = stack
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.kind,
                    entry.required,
                    entry.recommended,
                    entry.alternatives,
                )
            })
            .collect();

        assert_eq!(identity, ("swift", "Swift"));
        assert_eq!(
            entries,
            [
                (
                    CheckKind::Format,
                    false,
                    "Apple swift format (Swift 6+)",
                    "SwiftFormat (Nick Lockwood)",
                ),
                (
                    CheckKind::Lint,
                    true,
                    "SwiftLint",
                    "Apple swift format lint --strict",
                ),
                (CheckKind::Typecheck, false, "SwiftPM", "none"),
                (
                    CheckKind::Architecture,
                    false,
                    "SwiftPM target boundaries + SwiftLint custom_rules",
                    "none",
                ),
                (CheckKind::Unused, false, "Periphery", "none"),
                (CheckKind::Test, true, "Swift Testing + XCTest", "none"),
                (CheckKind::Mutation, false, "Muter", "none"),
                (
                    CheckKind::Slop,
                    false,
                    "Native hookah-slop (Evidence Vector v2)",
                    "none",
                ),
            ]
        );
    }

    #[test]
    fn swift_setup_hints_include_commands_and_build_configuration() {
        let expected = [
            (CheckKind::Lint, "swiftlint lint --reporter json --quiet"),
            (CheckKind::Typecheck, "swift build"),
            (CheckKind::Typecheck, "Swift 6 language mode"),
            (CheckKind::Typecheck, "strict concurrency and Sendable"),
            (CheckKind::Architecture, "Package.swift"),
            (CheckKind::Architecture, "custom_rules"),
            (
                CheckKind::Unused,
                "periphery scan --format json --skip-build",
            ),
            (CheckKind::Test, "swift test"),
            (CheckKind::Mutation, "muter run --files-to-mutate ..."),
        ];

        let stack = recommendation_for(StackId::Swift);
        let hints = expected.map(|(kind, hint)| {
            stack
                .entries
                .iter()
                .any(|entry| entry.kind == kind && entry.setup_hint.contains(hint))
        });

        assert_eq!(hints, [true; 9]);
    }

    #[test]
    fn detected_csharp_projects_get_the_dotnet_stack() {
        let ecosystem = Ecosystem::CSharp;
        let expected_setup = [
            (CheckKind::Format, "dotnet csharpier format"),
            (
                CheckKind::Lint,
                "AnalysisLevel=latest-all and EnforceCodeStyleInBuild=true",
            ),
            (CheckKind::Typecheck, "<Nullable>enable</Nullable>"),
            (CheckKind::Typecheck, "dotnet build --no-restore"),
            (CheckKind::Mutation, "dotnet stryker"),
            (CheckKind::Slop, "native C# analysis"),
        ];

        let stack = recommendation_for(StackId::from_ecosystem(ecosystem));
        let name = stack.id.to_string();
        let label = stack.id.label();
        let entries: Vec<_> = stack
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.kind,
                    entry.required,
                    entry.recommended,
                    entry.alternatives,
                )
            })
            .collect();
        let setup_hints = expected_setup.map(|(kind, hint)| {
            stack
                .entries
                .iter()
                .any(|entry| entry.kind == kind && entry.setup_hint.contains(hint))
        });

        assert_eq!(name, "csharp");
        assert_eq!(label, "C# / .NET");
        assert_eq!(
            entries,
            [
                (CheckKind::Format, false, "CSharpier", "none"),
                (
                    CheckKind::Lint,
                    true,
                    "Roslyn SDK analyzers + Roslynator.Analyzers + Meziantou.Analyzer",
                    "none",
                ),
                (CheckKind::Typecheck, false, "Roslyn csc", "none"),
                (
                    CheckKind::Architecture,
                    false,
                    "NetArchTest.Rules + Microsoft.CodeAnalysis.BannedApiAnalyzers",
                    "ArchUnitNET + Microsoft.CodeAnalysis.BannedApiAnalyzers",
                ),
                (CheckKind::Unused, false, "Roslyn + Roslynator", "none"),
                (
                    CheckKind::Test,
                    true,
                    "xUnit.net (v2/v3)",
                    "TUnit / NUnit / MSTest"
                ),
                (CheckKind::Mutation, false, "Stryker.NET", "none"),
                (CheckKind::Slop, false, "Built-in Hookah slop", "none"),
            ]
        );
        assert_eq!(setup_hints, [true; 6]);
    }
}
