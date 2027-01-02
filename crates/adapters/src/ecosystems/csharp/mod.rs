//! SDK-style C# projects. MSBuild owns compiler, analyzer and code-style policy.
mod commands;
mod graph;
mod parse;
mod select;
#[cfg(test)]
mod tests;

use crate::config::env::Host;
use graph::{CsProject, Graph};
use hookah_application::error::PortError;
use hookah_application::ports::{ProcessOutput, ToolchainDetector};
use hookah_domain::finding::Finding;
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::session::{ChangedLines, FileRole, classify_path};
use hookah_domain::toolchain::{CheckKind, MutationSelection, TestSelection, Tool, Toolchain};
use std::path::{Path, PathBuf};

/// Toolchain adapter for C# projects.
pub struct CSharpEcosystem;

impl CSharpEcosystem {
    pub(super) fn detect_with_host(project: &Project, host: &Host) -> Toolchain {
        commands::detect(project, host)
    }
}

impl ToolchainDetector for CSharpEcosystem {
    fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
        Ok(Self::detect_with_host(project, &Host::from_process()))
    }

    fn classify(&self, project: &Project, file: &Path, _changed: &ChangedLines) -> FileRole {
        if file.starts_with(&project.root) && CsProject::owner(project).is_some_and(|p| p.test()) {
            return FileRole::Test;
        }
        let parent = project.root.parent().unwrap_or(&project.root);
        classify_path(file.strip_prefix(parent).unwrap_or(file), Ecosystem::CSharp)
    }

    fn select_tests(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelection, PortError> {
        Ok(
            Graph::load(project)
                .map_or(TestSelection::None, |graph| select::tests(&graph, changed)),
        )
    }

    fn select_mutants(
        &self,
        project: &Project,
        tests: &[PathBuf],
        sources: &[PathBuf],
    ) -> MutationSelection {
        Graph::load(project).map_or(MutationSelection::None, |graph| {
            select::mutation::select(&graph, tests, sources)
        })
    }

    fn baseline_targets(&self, _project: &Project, _tool: &Tool) -> Vec<String> {
        vec![]
    }

    fn specialize(&self, project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
        match (tool.kind, tool.name.as_str()) {
            (CheckKind::Lint, "dotnet build") => commands::builds(project, tool),
            (CheckKind::Test, "dotnet test") => Graph::load(project)
                .map_or_else(Vec::new, |graph| select::commands(&graph, tool, targets)),
            (CheckKind::Mutation, "dotnet-stryker") => Graph::load(project)
                .map_or_else(Vec::new, |graph| {
                    select::mutation::commands(&graph, tool, targets)
                }),
            _ => vec![tool.clone()],
        }
    }

    fn parse(
        &self,
        project: &Project,
        tool: &Tool,
        output: &ProcessOutput,
    ) -> Result<Vec<Finding>, PortError> {
        parse::parse(&project.root, tool, output)
    }

    fn cleanup_tool(&self, project: &Project, tool: &Tool) {
        commands::cleanup(&project.root, tool);
    }
}
