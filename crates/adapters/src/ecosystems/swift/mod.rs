//! Swift project adapter. Toolchain discovery will be added in a later stage.

use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::{ProcessOutput, ToolchainDetector};
use hookah_domain::finding::Finding;
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::session::{ChangedLines, FileRole, classify_path};
use hookah_domain::toolchain::{TestSelection, Tool, Toolchain};

/// Toolchain adapter for Swift projects.
pub struct SwiftEcosystem;

impl ToolchainDetector for SwiftEcosystem {
    fn detect(&self, _project: &Project) -> Result<Toolchain, PortError> {
        Ok(Default::default())
    }

    fn classify(&self, project: &Project, file: &Path, _changed: &ChangedLines) -> FileRole {
        classify_path(
            file.strip_prefix(&project.root).unwrap_or(file),
            Ecosystem::Swift,
        )
    }

    fn select_tests(
        &self,
        _project: &Project,
        _changed: &[PathBuf],
    ) -> Result<TestSelection, PortError> {
        Ok(TestSelection::None)
    }

    fn baseline_targets(&self, _project: &Project, _tool: &Tool) -> Vec<String> {
        vec![]
    }

    fn parse(
        &self,
        _project: &Project,
        _tool: &Tool,
        _output: &ProcessOutput,
    ) -> Result<Vec<Finding>, PortError> {
        Ok(vec![])
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use hookah_domain::toolchain::{CheckKind, CommandSpec, MutationSelection};

    use super::*;
    use crate::ecosystems::{Ecosystems, cache::Origin};

    fn project(root: &str) -> Project {
        Project {
            root: root.into(),
            ecosystem: Ecosystem::Swift,
            manifests: vec![],
        }
    }

    fn lint_tool(root: &Path) -> Tool {
        Tool {
            name: "swiftlint".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new("swiftlint", vec![], root, Duration::from_secs(1)),
        }
    }

    #[test]
    fn registry_detects_no_swift_tools_or_missing_tool_hints() {
        let registry = Ecosystems::from_env();
        let project = project("/workspace/Billing");

        let detection = registry.detect_traced(&project).unwrap();

        assert_eq!(detection, (Toolchain::default(), Origin::Off));
    }

    macro_rules! swift_classification_cases {
        ($(($name:ident, $file:literal, $role:ident)),+ $(,)?) => {$(
            #[test]
            fn $name() {
                let registry = Ecosystems::from_env();
                let project = project("/workspace/Tests/Billing");
                let file = Path::new($file);

                let role = registry.classify(&project, file, &ChangedLines::All);

                assert_eq!(role, FileRole::$role);
            }
        )+};
    }

    swift_classification_cases!(
        (
            registry_ignores_test_directories_above_the_swift_package,
            "/workspace/Tests/Billing/Sources/Billing.swift",
            Source
        ),
        (
            registry_classifies_swift_tests_with_absolute_paths,
            "/workspace/Tests/Billing/Tests/Helpers.swift",
            Test
        ),
        (
            registry_classifies_swift_tests_with_relative_paths,
            "tests/Helpers.swift",
            Test
        ),
    );

    #[test]
    fn registry_selects_no_swift_tests() {
        let registry = Ecosystems::from_env();
        let project = project("/workspace/Billing");
        let changed = [project.root.join("Tests/BillingTests.swift")];

        let selection = registry.select_tests(&project, &changed).unwrap();

        assert_eq!(selection, TestSelection::None);
    }

    #[test]
    fn registry_selects_no_swift_mutants() {
        let registry = Ecosystems::from_env();
        let project = project("/workspace/Billing");
        let tests = [project.root.join("Tests/BillingTests.swift")];
        let sources = [project.root.join("Sources/Billing.swift")];

        let selection = registry.select_mutants(&project, &tests, &sources);

        assert_eq!(selection, MutationSelection::None);
    }

    #[test]
    fn registry_supplies_no_swift_baseline_targets() {
        let registry = Ecosystems::from_env();
        let project = project("/workspace/Billing");
        let tool = lint_tool(&project.root);

        let targets = registry.baseline_targets(&project, &tool);

        assert!(targets.is_empty());
    }

    #[test]
    fn registry_parses_no_swift_tool_findings() {
        let registry = Ecosystems::from_env();
        let project = project("/workspace/Billing");
        let tool = lint_tool(&project.root);
        let output = ProcessOutput {
            exit_code: Some(0),
            stdout: "[]".into(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = registry.parse(&project, &tool, &output).unwrap();

        assert!(findings.is_empty());
    }
}
