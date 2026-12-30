//! Discovery ports.
//!
//! - `ProjectLocator`: walk up from a file and return the candidate manifests on the way.
//! - `ToolchainDetector`: given a project, return its configured toolchain (and the tools it
//!   lacks), classify files as source or test, select related tests and mutation targets for
//!   changed files, and parse tool output. The ecosystem adapter owns both building commands
//!   and reading their output, so the two never drift apart.
//! - `ChangeSource`: what changed, as reported by version control.

use std::path::{Path, PathBuf};

use hookah_domain::finding::Finding;
use hookah_domain::project::{Manifest, Project};
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::toolchain::{
    MutationSelection, Specialization, SpecializedTool, TestPreparation, TestSelection, Tool,
    Toolchain,
};

use super::execution::ProcessOutput;
use crate::error::PortError;

/// One test-selection gap (such as an invalid test mapping affecting a changed file) recorded
/// as a skipped test check without discarding valid sibling test selections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestSelectionSkip {
    /// Test tool name (for example `ctest`).
    pub tool: String,
    /// Project-relative targets affected by the skip.
    pub targets: Vec<String>,
    /// Human-readable reason explaining why tests were skipped.
    pub reason: String,
}

/// Result of selecting related tests, carrying selected targets alongside any selection skips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestSelectionOutcome {
    /// Selected test targets to execute.
    pub selection: TestSelection,
    /// Targets whose test selection was skipped due to invalid configuration.
    pub skipped: Vec<TestSelectionSkip>,
}

/// Targets selected for a whole-project baseline run of one tool, carrying whether target
/// discovery was complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineTargets {
    /// Project-relative targets (or `"."`) to pass to the tool.
    pub targets: Vec<String>,
    /// True when discovery could not verify full target coverage (for example a header include
    /// probe timed out), so the check kind must be marked uncovered in the saved baseline.
    pub incomplete: bool,
}

/// Parsed output of one tool invocation, preserving verified findings alongside any
/// incomplete-coverage reason (for example when one requested test failed while a sibling test
/// was disabled or skipped).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParseOutcome {
    /// Verified findings extracted from the tool output.
    pub findings: Vec<Finding>,
    /// Optional incomplete-coverage detail when requested targets were skipped or not executed.
    pub incomplete: Option<String>,
}

/// Finds the manifests that could define the project of a file.
pub trait ProjectLocator {
    /// All recognized manifests in the directories from `file`'s directory up to the boundary
    /// (filesystem or repository root). The domain rule picks the nearest.
    fn manifests_above(&self, file: &Path) -> Result<Vec<Manifest>, PortError>;

    /// Directories below `dir` (not `dir` itself), at most `max_depth` levels down, that hold a
    /// recognized manifest, shallowest first. Skips hidden directories and the usual dependency
    /// and build output directories. A session in a monorepo root uses this to baseline the
    /// projects it will edit.
    fn nested_roots(&self, dir: &Path, max_depth: usize) -> Result<Vec<PathBuf>, PortError>;
}

/// Knows the tools of one or more ecosystems.
pub trait ToolchainDetector {
    /// The tools the project configures. Commands use the project root as `cwd`. Tools the
    /// project should have but lacks go to [`Toolchain::missing`]; nothing is ever installed.
    fn detect(&self, project: &Project) -> Result<Toolchain, PortError>;

    /// Detects configured external sloppiness tools independently of primary build-tool probes.
    /// Default delegates to [`ToolchainDetector::detect`] and retains only `CheckKind::Slop` items.
    fn detect_external_slop(&self, project: &Project) -> Result<Toolchain, PortError> {
        let toolchain = self.detect(project)?;
        let tools = toolchain
            .tools()
            .iter()
            .filter(|tool| tool.kind == hookah_domain::toolchain::CheckKind::Slop)
            .cloned()
            .collect();
        let missing = toolchain
            .missing()
            .iter()
            .filter(|item| item.kind == hookah_domain::toolchain::CheckKind::Slop)
            .cloned()
            .collect();
        let notes = toolchain
            .notes()
            .iter()
            .filter(|note| note.kind == hookah_domain::toolchain::CheckKind::Slop)
            .cloned()
            .collect();
        Ok(Toolchain::new(tools)
            .with_missing(missing)
            .with_notes(notes))
    }

    /// Whether `file` (absolute, inside the project) is production code or a test, given its
    /// `changed` lines. The lines let an adapter treat an edit inside a trailing Rust
    /// `#[cfg(test)]` module as a test edit. Default: everything is [`FileRole::Source`].
    fn classify(&self, project: &Project, file: &Path, changed: &ChangedLines) -> FileRole {
        let _ = (project, file, changed);
        FileRole::Source
    }

    /// Chooses what to mutate. The stop phase calls this only when at least one changed file is a
    /// test. `changed_tests` and `changed_sources` are absolute paths inside the project; the
    /// adapter maps tests to the sources they cover and returns tool-specific targets. Must
    /// return [`MutationSelection::None`] when nothing is related. Default: `None`.
    fn select_mutants(
        &self,
        project: &Project,
        changed_tests: &[PathBuf],
        changed_sources: &[PathBuf],
    ) -> MutationSelection {
        let _ = (project, changed_tests, changed_sources);
        MutationSelection::None
    }

    /// Chooses the tests related to `changed` (absolute paths inside the project). Must return
    /// [`TestSelection::None`], never the whole suite, when nothing related is found.
    fn select_tests(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelection, PortError>;

    /// Chooses the tests related to `changed` while also surfacing any changed files affected by
    /// invalid test configuration as skipped test records. Default wraps
    /// [`ToolchainDetector::select_tests`] with no skips.
    fn select_tests_with_coverage(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelectionOutcome, PortError> {
        Ok(TestSelectionOutcome {
            selection: self.select_tests(project, changed)?,
            skipped: Vec::new(),
        })
    }

    /// The targets that make `tool` (a lint, typecheck, or architecture tool) cover the whole
    /// project, for the session baseline. Tools whose command already names the whole project
    /// return none. Default: the project root, `.`.
    fn baseline_targets(&self, project: &Project, tool: &Tool) -> Vec<String> {
        let _ = (project, tool);
        vec![".".to_string()]
    }

    /// Baseline targets alongside whether discovery achieved complete coverage. Default wraps
    /// [`ToolchainDetector::baseline_targets`] with `incomplete: false`.
    fn baseline_targets_with_coverage(&self, project: &Project, tool: &Tool) -> BaselineTargets {
        BaselineTargets {
            targets: self.baseline_targets(project, tool),
            incomplete: false,
        }
    }

    /// The commands that run `tool` for `targets` (relative to the project root, or `.` for the
    /// whole project), where `tool` came from [`ToolchainDetector::detect`]. Default: `tool`
    /// itself. An adapter overrides this when the right command depends on which files changed:
    /// a TypeScript project with references checks only the tsconfig that owns them. An empty
    /// answer means nothing applies, and the tool is skipped.
    fn specialize(&self, project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
        let _ = (project, targets);
        vec![tool.clone()]
    }

    /// Specializes `tool` for `targets` while preserving per-command target coverage and any
    /// uncovered targets with skip reasons. Default wraps [`ToolchainDetector::specialize`],
    /// attributing all `targets` to each returned command.
    fn specialize_with_coverage(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Specialization {
        let commands = self
            .specialize(project, tool, targets)
            .into_iter()
            .map(|tool| SpecializedTool {
                tool,
                covered: targets.to_vec(),
            })
            .collect();
        Specialization {
            commands,
            skipped: Vec::new(),
        }
    }

    /// Prepares how a test `tool` runs for selected `targets`. Default: [`TestPreparation::Direct`],
    /// which executes through [`ToolchainDetector::specialize`]. Ecosystems that must build and
    /// inspect fresh test registrations before running return [`TestPreparation::Ordered`].
    fn prepare_tests(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Result<TestPreparation, PortError> {
        let _ = (project, tool, targets);
        Ok(TestPreparation::Direct)
    }

    /// Scans built artifacts across all selected `targets` after the initial
    /// [`TestPreparation::Ordered::builds`] pass and returns any bounded targeted rebuild
    /// commands needed before post-build inspection runs. Default returns an empty list.
    fn post_build_repairs(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Result<Vec<Tool>, PortError> {
        let _ = (project, tool, targets);
        Ok(Vec::new())
    }

    /// Produces the final test commands after an [`TestPreparation::Ordered`] barrier succeeds.
    /// `inspect_outputs` contains the captured outputs of the inspection commands in order.
    /// Default delegates to [`ToolchainDetector::specialize`].
    fn finalize_tests(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
        inspect_outputs: &[ProcessOutput],
    ) -> Result<Vec<Tool>, PortError> {
        let _ = inspect_outputs;
        Ok(self.specialize(project, tool, targets))
    }

    /// Turns the output of `tool` into findings whose paths are relative to the project root.
    /// Returns an error when the output cannot be understood (for example, the tool crashed).
    fn parse(
        &self,
        project: &Project,
        tool: &Tool,
        output: &ProcessOutput,
    ) -> Result<Vec<Finding>, PortError>;

    /// Turns the output of `tool` into verified findings while also surfacing any
    /// incomplete-coverage detail without discarding real findings. Default delegates to
    /// [`ToolchainDetector::parse`] with `incomplete: None`.
    fn parse_with_coverage(
        &self,
        project: &Project,
        tool: &Tool,
        output: &ProcessOutput,
    ) -> Result<ParseOutcome, PortError> {
        Ok(ParseOutcome {
            findings: self.parse(project, tool, output)?,
            incomplete: None,
        })
    }

    /// Releases any temporary files allocated for `tool` after execution completes (including
    /// after process launch errors or timeouts when `parse` is not called). Default is a no-op.
    fn cleanup_tool(&self, project: &Project, tool: &Tool) {
        let _ = (project, tool);
    }

    /// Resets request-local failure caches at the start of a new logical check request
    /// (`CheckEdit`, `CheckSession`, or `ComputeBaseline`) while keeping verified cross-request
    /// caches intact. Default is a no-op.
    fn begin_request(&self) {}
}

/// Reports what changed since the last commit, including untracked files.
pub trait ChangeSource {
    /// Changed lines of `file` (absolute) in the project at `project_root`.
    fn changed_lines(&self, project_root: &Path, file: &Path) -> Result<ChangedLines, PortError>;

    /// The number of lines of `file` (absolute): what [`ChangedLines::All`] means for a new or
    /// untracked file.
    fn line_count(&self, file: &Path) -> Result<usize, PortError>;

    /// Absolute paths of all files changed versus `HEAD`, plus untracked files, under `root`.
    fn changed_files(&self, root: &Path) -> Result<Vec<PathBuf>, PortError>;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use hookah_domain::project::Ecosystem;
    use hookah_domain::toolchain::{CheckKind, CommandSpec, MissingTool, ToolNote};

    use super::*;

    /// A detector that overrides nothing optional.
    struct Plain {
        toolchain: Toolchain,
    }

    impl Default for Plain {
        fn default() -> Self {
            Self {
                toolchain: Toolchain::new(vec![]),
            }
        }
    }

    impl ToolchainDetector for Plain {
        fn detect(&self, _: &Project) -> Result<Toolchain, PortError> {
            Ok(self.toolchain.clone())
        }

        fn select_tests(&self, _: &Project, _: &[PathBuf]) -> Result<TestSelection, PortError> {
            Ok(TestSelection::None)
        }

        fn parse(
            &self,
            _: &Project,
            _: &Tool,
            _: &ProcessOutput,
        ) -> Result<Vec<Finding>, PortError> {
            Ok(vec![])
        }
    }

    #[test]
    fn a_tool_is_specialized_to_itself_by_default() {
        let tool = Tool {
            name: "t".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new("t", vec![], "/r", Duration::from_secs(1)),
        };
        let project = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Rust,
            manifests: vec![],
        };
        assert_eq!(
            Plain::default().specialize(&project, &tool, &["a".into()]),
            [tool]
        );
    }

    #[test]
    fn detect_external_slop_retains_only_slop_tools_missing_and_notes() {
        let lint_tool = Tool {
            name: "clippy".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new("clippy", vec![], "/r", Duration::from_secs(1)),
        };
        let slop_tool = Tool {
            name: "polyscan".into(),
            kind: CheckKind::Slop,
            command: CommandSpec::new("polyscan", vec![], "/r", Duration::from_secs(1)),
        };
        let lint_missing = MissingTool::new("clippy", CheckKind::Lint, "rustup component add");
        let slop_missing = MissingTool::new("pyscn", CheckKind::Slop, "pip install pyscn");
        let lint_note = ToolNote::new(CheckKind::Lint, "lint note");
        let slop_note = ToolNote::new(CheckKind::Slop, "slop note");
        let detector = Plain {
            toolchain: Toolchain::new(vec![lint_tool, slop_tool.clone()])
                .with_missing(vec![lint_missing, slop_missing.clone()])
                .with_notes(vec![lint_note, slop_note.clone()]),
        };
        let project = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Rust,
            manifests: vec![],
        };

        let result = detector.detect_external_slop(&project).unwrap();

        assert_eq!(result.tools(), &[slop_tool]);
        assert_eq!(result.missing(), &[slop_missing]);
        assert_eq!(result.notes(), &[slop_note]);
    }

    #[test]
    fn prepare_tests_defaults_to_direct() {
        let tool = Tool {
            name: "ctest".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new("ctest", vec![], "/r", Duration::from_secs(1)),
        };
        let project = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };

        let prep = Plain::default()
            .prepare_tests(&project, &tool, &["Foo.Case".into()])
            .unwrap();

        assert_eq!(prep, TestPreparation::Direct);
    }

    #[test]
    fn finalize_tests_defaults_to_specialize() {
        struct CustomSpecialize;

        impl ToolchainDetector for CustomSpecialize {
            fn detect(&self, _: &Project) -> Result<Toolchain, PortError> {
                Ok(Toolchain::default())
            }

            fn select_tests(&self, _: &Project, _: &[PathBuf]) -> Result<TestSelection, PortError> {
                Ok(TestSelection::None)
            }

            fn specialize(&self, _: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
                let mut specialized = tool.clone();
                specialized.name = format!("{}:{}", tool.name, targets.join(","));
                vec![specialized]
            }

            fn parse(
                &self,
                _: &Project,
                _: &Tool,
                _: &ProcessOutput,
            ) -> Result<Vec<Finding>, PortError> {
                Ok(vec![])
            }
        }

        let tool = Tool {
            name: "ctest".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new("ctest", vec![], "/r", Duration::from_secs(1)),
        };
        let project = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };

        let finalized = CustomSpecialize
            .finalize_tests(&project, &tool, &["Foo.Case".into()], &[])
            .unwrap();

        assert_eq!(finalized.len(), 1);
        assert_eq!(finalized[0].name, "ctest:Foo.Case");
    }
}
