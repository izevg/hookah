//! Composer and Mago projects use checks configured by the project itself.

mod config;
mod detect;
mod mago;
mod output;
mod select;

use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::{ProcessOutput, ToolchainDetector};
use hookah_domain::finding::Finding;
use hookah_domain::project::Project;
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::toolchain::{Arg, CheckKind, MutationSelection, TestSelection, Tool, Toolchain};

/// Detector for PHP projects.
#[derive(Debug, Default)]
pub struct PhpEcosystem;

impl PhpEcosystem {
    pub(super) fn baseline_targets(project: &Project, tool: &Tool) -> Vec<String> {
        let config = config::Config::load(&project.root);
        let needs_paths = match tool.name.as_str() {
            "phpcs" => !config.phpcs_has_paths(),
            "phpstan" => tool.command.args.contains(&Arg::Targets),
            _ => false,
        };
        if needs_paths {
            select::project_paths(&project.root)
        } else {
            Vec::new()
        }
    }
}

impl ToolchainDetector for PhpEcosystem {
    fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
        Ok(detect::toolchain(&config::Config::load(&project.root)))
    }

    fn classify(&self, project: &Project, file: &Path, _: &ChangedLines) -> FileRole {
        if select::is_test(file.strip_prefix(&project.root).unwrap_or(file)) {
            FileRole::Test
        } else {
            FileRole::Source
        }
    }

    fn select_tests(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelection, PortError> {
        Ok(select::tests(&project.root, changed))
    }

    fn select_mutants(
        &self,
        project: &Project,
        changed_tests: &[PathBuf],
        _: &[PathBuf],
    ) -> MutationSelection {
        select::mutants(&project.root, changed_tests)
    }

    fn specialize(&self, _: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
        let mut tool = tool.clone();
        if matches!(
            tool.kind,
            CheckKind::Typecheck
                | CheckKind::Unused
                | CheckKind::Architecture
                | CheckKind::Mutation
        ) && let Ok(cache) = crate::store::cache_dir::project_cache_dir(&tool.command.cwd)
        {
            // PHP's default temporary directory is also used for PHPStan's result cache and
            // Infection's working files. Explicit tool configuration can still set its own path.
            tool.command.env.extend(
                ["TMPDIR", "TMP", "TEMP"]
                    .map(|key| (key.into(), cache.to_string_lossy().into_owned())),
            );
        }
        if matches!(tool.name.as_str(), "pest" | "phpunit") {
            // A single file works across the supported runners and older PHPUnit versions.
            targets
                .iter()
                .map(|target| {
                    let mut tool = tool.clone();
                    tool.command.args = tool
                        .command
                        .args
                        .into_iter()
                        .map(|arg| match arg {
                            Arg::Targets => Arg::Literal(target.clone()),
                            other => other,
                        })
                        .collect();
                    tool
                })
                .collect()
        } else {
            vec![tool]
        }
    }

    fn parse(
        &self,
        project: &Project,
        tool: &Tool,
        output: &ProcessOutput,
    ) -> Result<Vec<Finding>, PortError> {
        output::parse(&project.root, tool, output)
    }
}
