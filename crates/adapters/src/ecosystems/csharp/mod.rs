//! C# project adapter. Toolchain discovery will be added in a later stage.

use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::{ProcessOutput, ToolchainDetector};
use hookah_domain::finding::Finding;
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::session::{ChangedLines, FileRole, classify_path};
use hookah_domain::toolchain::{TestSelection, Tool, Toolchain};

/// Toolchain adapter for C# projects.
pub struct CSharpEcosystem;

impl ToolchainDetector for CSharpEcosystem {
    fn detect(&self, _project: &Project) -> Result<Toolchain, PortError> {
        Ok(Default::default())
    }

    fn classify(&self, project: &Project, file: &Path, _changed: &ChangedLines) -> FileRole {
        // Keep the project directory in the path so Acme.Core.Tests is recognized.
        let parent = project.root.parent().unwrap_or(&project.root);
        classify_path(file.strip_prefix(parent).unwrap_or(file), Ecosystem::CSharp)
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
            ecosystem: Ecosystem::CSharp,
            manifests: vec![],
        }
    }

    fn lint_tool(root: &Path) -> Tool {
        Tool {
            name: "dotnet".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new("dotnet", vec![], root, Duration::from_secs(1)),
        }
    }

    #[test]
    fn registry_detects_no_csharp_tools_or_missing_tool_hints() {
        let registry = Ecosystems::from_env();
        let project = project("/workspace/Acme.Core");

        let (toolchain, origin) = registry.detect_traced(&project).unwrap();

        assert_eq!(toolchain, Toolchain::default());
        assert_eq!(origin, Origin::Off);
    }

    #[test]
    fn registry_classifies_files_using_the_csharp_project_directory() {
        let registry = Ecosystems::from_env();
        let tests = project("/workspace/Acme.Core.Tests");
        let source = project("/tests/workspace/Acme.Core");

        let roles = [
            registry.classify(&tests, &tests.root.join("Billing.cs"), &ChangedLines::All),
            registry.classify(&source, &source.root.join("Billing.cs"), &ChangedLines::All),
        ];

        assert_eq!(roles, [FileRole::Test, FileRole::Source]);
    }

    #[test]
    fn registry_selects_no_test_or_mutation_commands_for_csharp_changes() {
        let registry = Ecosystems::from_env();
        let project = project("/workspace/Acme.Core");
        let tests = [project.root.join("BillingTests.cs")];
        let sources = [project.root.join("Billing.cs")];

        let selected_tests = registry.select_tests(&project, &tests).unwrap();
        let selected_mutants = registry.select_mutants(&project, &tests, &sources);

        assert_eq!(selected_tests, TestSelection::None);
        assert_eq!(selected_mutants, MutationSelection::None);
    }

    #[test]
    fn registry_passes_no_file_arguments_to_csharp_baseline_tools() {
        let registry = Ecosystems::from_env();
        let project = project("/workspace/Acme.Core");
        let tool = lint_tool(&project.root);

        let targets = registry.baseline_targets(&project, &tool);

        assert!(targets.is_empty());
    }

    #[test]
    fn registry_parses_no_findings_from_csharp_tool_output() {
        let registry = Ecosystems::from_env();
        let project = project("/workspace/Acme.Core");
        let tool = lint_tool(&project.root);
        let output = ProcessOutput {
            exit_code: Some(0),
            stdout: "Build succeeded.".into(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = registry.parse(&project, &tool, &output).unwrap();

        assert!(findings.is_empty());
    }
}
