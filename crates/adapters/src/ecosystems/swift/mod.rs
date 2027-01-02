//! SwiftPM tools scoped to the package containing the edit.
mod commands;
mod files;
mod graph;
mod parse;
mod select;
#[cfg(test)]
mod tests;

use crate::{config::env::Host, ecosystems::cache::CacheConfig, process::ProcessRunner};
use graph::Graph;
use hookah_application::error::PortError;
use hookah_application::ports::{BaselineTargets, ProcessOutput, ToolchainDetector};
use hookah_domain::finding::Finding;
use hookah_domain::project::Project;
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::toolchain::{CheckKind, MutationSelection, TestSelection, Tool, Toolchain};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Toolchain adapter for Swift packages.
pub struct SwiftEcosystem {
    host: Arc<Host>,
    cache: CacheConfig,
}

impl SwiftEcosystem {
    pub(super) fn new(host: Arc<Host>, cache: CacheConfig) -> Self {
        Self { host, cache }
    }

    fn graph(&self, root: &Path) -> Graph {
        let swift = commands::program(&self.host, "swift");
        Graph::load(root, swift.as_deref(), &self.cache, &ProcessRunner)
    }

    pub(super) fn baseline(root: &Path, tool: &Tool) -> BaselineTargets {
        if matches!(
            (tool.kind, tool.name.as_str()),
            (CheckKind::Lint, "swiftlint" | "swift format lint")
        ) {
            return files::baseline(root);
        }
        let build = tool.kind == CheckKind::Typecheck && tool.name == "swift build";
        BaselineTargets {
            targets: build.then(|| ".".to_owned()).into_iter().collect(),
            incomplete: false,
        }
    }
}

impl ToolchainDetector for SwiftEcosystem {
    fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
        Ok(commands::detect(&project.root, &self.host, &ProcessRunner))
    }

    fn classify(&self, project: &Project, file: &Path, _changed: &ChangedLines) -> FileRole {
        let rel = file.strip_prefix(&project.root).unwrap_or(file);
        select::role(&self.graph(&project.root), rel)
    }

    fn select_tests(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelection, PortError> {
        Ok(select::tests(
            &project.root,
            &self.graph(&project.root),
            changed,
        ))
    }

    fn select_mutants(
        &self,
        project: &Project,
        tests: &[PathBuf],
        sources: &[PathBuf],
    ) -> MutationSelection {
        select::mutants(&project.root, &self.graph(&project.root), tests, sources)
    }

    fn baseline_targets(&self, project: &Project, tool: &Tool) -> Vec<String> {
        Self::baseline(&project.root, tool).targets
    }

    fn baseline_targets_with_coverage(&self, project: &Project, tool: &Tool) -> BaselineTargets {
        Self::baseline(&project.root, tool)
    }

    fn specialize(&self, project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
        let root = &project.root;
        match (tool.kind, tool.name.as_str()) {
            (CheckKind::Typecheck, "swift build") => {
                commands::builds(root, &self.graph(root), tool, targets)
            }
            (CheckKind::Test, "swift test") => {
                commands::test(root, tool, targets).into_iter().collect()
            }
            (CheckKind::Format, "swiftformat" | "swift format")
            | (CheckKind::Lint, "swiftlint" | "swift format lint") => {
                commands::scoped(root, tool, targets)
            }
            (CheckKind::Mutation, "muter") => {
                commands::mutate(root, tool, targets).into_iter().collect()
            }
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
