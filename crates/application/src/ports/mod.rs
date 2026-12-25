//! Ports: the traits adapters implement.
//!
//! Grouped by what they abstract: finding things, running things, and remembering things. All traits are object-safe; use cases borrow them as `&dyn` through [`Ports`].

pub mod discovery;
pub mod execution;
pub mod slop;
pub mod storage;
pub mod update;

pub use discovery::{ChangeSource, ProjectLocator, ToolchainDetector};
pub use execution::{CheckRunner, ContentHasher, ProcessOutput};
pub use slop::{SlopAnalyzer, SlopTarget};
pub use storage::{BaselineSpawner, BaselineState, BaselineStore, StatusStore};
pub use update::{
    Clock, Installer, LockGuard, Package, Release, ReleaseSource, UpdateError, UpdatePorts,
    UpdateSpawner, UpdateStore,
};

/// All ports the use cases need, borrowed. Built by the composition root.
#[derive(Clone, Copy)]
pub struct Ports<'a> {
    /// Finds candidate manifests.
    pub locator: &'a dyn ProjectLocator,
    /// Detects toolchains, selects tests, parses output.
    pub detector: &'a dyn ToolchainDetector,
    /// Runs commands.
    pub runner: &'a dyn CheckRunner,
    /// Reports changes.
    pub changes: &'a dyn ChangeSource,
    /// Hashes file content.
    pub hasher: &'a dyn ContentHasher,
    /// Remembers finding baselines.
    pub baselines: &'a dyn BaselineStore,
    /// Starts baseline jobs in the background.
    pub spawner: &'a dyn BaselineSpawner,
    /// Remembers the latest check status per project.
    pub statuses: &'a dyn StatusStore,
    /// Measures source sloppiness using the project's settings.
    pub slop: &'a dyn SlopAnalyzer,
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
pub(crate) mod fakes {
    //! One in-memory world implementing every port, configured field by field.

    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use hookah_domain::finding::Finding;
    use hookah_domain::finding::baseline::Baseline;
    use hookah_domain::project::{Manifest, Project};
    use hookah_domain::session::{ChangedLines, FileRole};
    use hookah_domain::slop::{FileSlop, ProjectSlop, SlopConfig, SlopMode};
    use hookah_domain::status::{RecordedStatus, Status};
    use hookah_domain::toolchain::{
        Arg, CheckKind, CommandSpec, MutationSelection, TestSelection, Tool, Toolchain,
    };

    use super::*;
    use crate::error::PortError;

    pub struct World {
        pub manifests: Vec<Manifest>,
        pub locate_fails: bool,
        /// Directories `nested_roots` reports.
        pub nested: Vec<PathBuf>,
        pub toolchain: Toolchain,
        pub detect_fails: bool,
        pub selection: TestSelection,
        pub select_fails: bool,
        pub mutants: MutationSelection,
        /// Files (absolute) classified as tests; every other file is a source.
        pub test_files: Vec<PathBuf>,
        /// Arguments of every `select_mutants` call: (tests, sources).
        pub mutant_calls: RefCell<Vec<(Vec<PathBuf>, Vec<PathBuf>)>>,
        /// Findings returned by `parse`, keyed by tool name.
        pub findings: HashMap<String, Vec<Finding>>,
        /// Parse errors returned by `parse`, keyed by tool name.
        pub parse_fails: HashMap<String, String>,
        /// Optional external slop health scores returned by `external_health_score`, keyed by tool name.
        pub external_health_scores: HashMap<String, u8>,
        /// What `specialize` returns, keyed by tool name; other tools stay as they are.
        pub specialized: HashMap<String, Vec<Tool>>,
        pub run_fails: Vec<String>,
        pub timeouts: Vec<String>,
        pub calls: RefCell<Vec<String>>,
        /// Expanded `(program, argv)` recorded on every `run` call.
        pub expanded_calls: RefCell<Vec<(String, Vec<String>)>>,
        pub rewrite: bool,
        hashes: Cell<u64>,
        pub lines: ChangedLines,
        pub lines_fail: bool,
        /// What `line_count` reports for every file.
        pub file_lines: usize,
        pub files: Vec<PathBuf>,
        pub files_fail: bool,
        /// Baseline states by `root|session`.
        pub baseline_states: RefCell<HashMap<String, BaselineState>>,
        pub begin_fails: bool,
        pub spawn_fails: bool,
        /// `(root, session)` of every `spawn` call.
        pub spawned: RefCell<Vec<(PathBuf, String)>>,
        /// The latest status per project root.
        pub statuses: RefCell<HashMap<PathBuf, Status>>,
        pub record_fails: bool,
        pub slop_config: SlopConfig,
        pub slop_targets: HashMap<PathBuf, SlopTarget>,
        pub slop_configs_used: RefCell<Vec<SlopConfig>>,
        pub slop_files: HashMap<PathBuf, FileSlop>,
        pub slop_project: ProjectSlop,
        pub slop_analyzed_projects: RefCell<Vec<Project>>,
        pub slop_fails: bool,
        pub slop_file_calls: RefCell<Vec<(PathBuf, bool)>>,
        pub slop_project_calls: Cell<usize>,
    }

    impl World {
        pub fn new(manifest: &str, tools: Vec<Tool>) -> Self {
            Self {
                manifests: vec![Manifest::from_path(Path::new(manifest)).unwrap()],
                locate_fails: false,
                nested: vec![],
                toolchain: Toolchain::new(tools),
                detect_fails: false,
                selection: TestSelection::None,
                select_fails: false,
                mutants: MutationSelection::None,
                test_files: vec![],
                mutant_calls: RefCell::new(vec![]),
                findings: HashMap::new(),
                parse_fails: HashMap::new(),
                external_health_scores: HashMap::new(),
                specialized: HashMap::new(),
                run_fails: vec![],
                timeouts: vec![],
                calls: RefCell::new(vec![]),
                expanded_calls: RefCell::new(vec![]),
                rewrite: false,
                hashes: Cell::new(0),
                lines: ChangedLines::All,
                lines_fail: false,
                file_lines: 10,
                files: vec![],
                files_fail: false,
                baseline_states: RefCell::new(HashMap::new()),
                begin_fails: false,
                spawn_fails: false,
                spawned: RefCell::new(vec![]),
                statuses: RefCell::new(HashMap::new()),
                record_fails: false,
                slop_config: SlopConfig {
                    mode: SlopMode::Off,
                    ..Default::default()
                },
                slop_targets: HashMap::new(),
                slop_configs_used: RefCell::new(vec![]),
                slop_files: HashMap::new(),
                slop_project: ProjectSlop::default(),
                slop_analyzed_projects: RefCell::new(vec![]),
                slop_fails: false,
                slop_file_calls: RefCell::new(vec![]),
                slop_project_calls: Cell::new(0),
            }
        }

        pub fn ports(&self) -> Ports<'_> {
            Ports {
                locator: self,
                detector: self,
                runner: self,
                changes: self,
                hasher: self,
                baselines: self,
                spawner: self,
                statuses: self,
                slop: self,
            }
        }

        pub fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }

        /// Sets the state for the project at `/r`.
        pub fn set_baseline(&self, session: &str, state: BaselineState) {
            self.set_baseline_at(Path::new("/r"), session, state);
        }

        pub fn set_baseline_at(&self, root: &Path, session: &str, state: BaselineState) {
            self.baseline_states
                .borrow_mut()
                .insert(format!("{}|{session}", root.display()), state);
        }

        /// The state for the project at `/r`.
        pub fn baseline_state(&self, session: &str) -> BaselineState {
            self.baseline_state_at(Path::new("/r"), session)
        }

        pub fn baseline_state_at(&self, root: &Path, session: &str) -> BaselineState {
            self.baseline_states
                .borrow()
                .get(&format!("{}|{session}", root.display()))
                .cloned()
                .unwrap_or(BaselineState::Absent)
        }
    }

    /// A tool whose program name equals its tool name.
    pub fn tool(name: &str, kind: CheckKind) -> Tool {
        Tool {
            name: name.into(),
            kind,
            command: CommandSpec::new(name, vec![Arg::Targets], "/r", Duration::from_secs(5)),
        }
    }

    impl SlopAnalyzer for World {
        fn config_for(&self, _: &Project) -> SlopConfig {
            self.slop_config.clone()
        }

        fn resolve_target(&self, _: &Path, path: &Path) -> Result<SlopTarget, PortError> {
            self.slop_targets
                .get(path)
                .cloned()
                .ok_or_else(|| PortError::new("target unavailable"))
        }

        fn analyze_file(
            &self,
            _: &Project,
            file: &Path,
            is_test: bool,
            config: &SlopConfig,
        ) -> Result<FileSlop, PortError> {
            self.slop_configs_used.borrow_mut().push(config.clone());
            self.slop_file_calls
                .borrow_mut()
                .push((file.to_path_buf(), is_test));
            if self.slop_fails {
                return Err(PortError::new("analysis failed"));
            }
            Ok(self.slop_files.get(file).cloned().unwrap_or_default())
        }

        fn analyze_project(
            &self,
            project: &Project,
            config: &SlopConfig,
        ) -> Result<ProjectSlop, PortError> {
            self.slop_configs_used.borrow_mut().push(config.clone());
            self.slop_analyzed_projects
                .borrow_mut()
                .push(project.clone());
            self.slop_project_calls
                .set(self.slop_project_calls.get() + 1);
            if self.slop_fails {
                return Err(PortError::new("analysis failed"));
            }
            Ok(self.slop_project.clone())
        }

        fn external_health_score(&self, tool: &Tool, _: &ProcessOutput) -> Option<u8> {
            self.external_health_scores.get(&tool.name).copied()
        }
    }

    impl ProjectLocator for World {
        fn manifests_above(&self, _: &Path) -> Result<Vec<Manifest>, PortError> {
            if self.locate_fails {
                return Err(PortError::new("walk failed"));
            }
            Ok(self.manifests.clone())
        }

        fn nested_roots(&self, _: &Path, _: usize) -> Result<Vec<PathBuf>, PortError> {
            Ok(self.nested.clone())
        }
    }

    impl ToolchainDetector for World {
        fn detect(&self, _: &Project) -> Result<Toolchain, PortError> {
            if self.detect_fails {
                return Err(PortError::new("detect failed"));
            }
            Ok(self.toolchain.clone())
        }

        fn classify(&self, _: &Project, file: &Path, _: &ChangedLines) -> FileRole {
            if self.test_files.iter().any(|t| t == file) {
                FileRole::Test
            } else {
                FileRole::Source
            }
        }

        fn select_mutants(
            &self,
            _: &Project,
            tests: &[PathBuf],
            sources: &[PathBuf],
        ) -> MutationSelection {
            self.mutant_calls
                .borrow_mut()
                .push((tests.to_vec(), sources.to_vec()));
            self.mutants.clone()
        }

        fn select_tests(&self, _: &Project, _: &[PathBuf]) -> Result<TestSelection, PortError> {
            if self.select_fails {
                return Err(PortError::new("select failed"));
            }
            Ok(self.selection.clone())
        }

        fn specialize(&self, _: &Project, tool: &Tool, _: &[String]) -> Vec<Tool> {
            self.specialized
                .get(&tool.name)
                .cloned()
                .unwrap_or_else(|| vec![tool.clone()])
        }

        fn parse(
            &self,
            _: &Project,
            tool: &Tool,
            _: &ProcessOutput,
        ) -> Result<Vec<Finding>, PortError> {
            if let Some(reason) = self.parse_fails.get(&tool.name) {
                return Err(PortError::new(reason.clone()));
            }
            Ok(self.findings.get(&tool.name).cloned().unwrap_or_default())
        }
    }

    impl CheckRunner for World {
        fn run(&self, spec: &CommandSpec, targets: &[String]) -> Result<ProcessOutput, PortError> {
            self.calls
                .borrow_mut()
                .push(format!("{} {}", spec.program, targets.join(",")));
            self.expanded_calls
                .borrow_mut()
                .push((spec.program.clone(), spec.expand_args(targets)));
            if self.run_fails.contains(&spec.program) {
                return Err(PortError::new("not found"));
            }
            Ok(ProcessOutput {
                timed_out: self.timeouts.contains(&spec.program),
                exit_code: Some(0),
                ..ProcessOutput::default()
            })
        }
    }

    impl ChangeSource for World {
        fn changed_lines(&self, _: &Path, _: &Path) -> Result<ChangedLines, PortError> {
            if self.lines_fail {
                return Err(PortError::new("no vcs"));
            }
            Ok(self.lines.clone())
        }

        fn line_count(&self, _: &Path) -> Result<usize, PortError> {
            if self.lines_fail {
                return Err(PortError::new("no vcs"));
            }
            Ok(self.file_lines)
        }

        fn changed_files(&self, _: &Path) -> Result<Vec<PathBuf>, PortError> {
            if self.files_fail {
                return Err(PortError::new("no vcs"));
            }
            Ok(self.files.clone())
        }
    }

    impl ContentHasher for World {
        fn content_hash(&self, _: &Path) -> Result<u64, PortError> {
            if self.rewrite {
                self.hashes.set(self.hashes.get() + 1);
            }
            Ok(self.hashes.get())
        }
    }

    impl BaselineStore for World {
        fn state(&self, root: &Path, session: &str) -> BaselineState {
            self.baseline_state_at(root, session)
        }

        fn begin(&self, root: &Path, session: &str) -> Result<bool, PortError> {
            if self.begin_fails {
                return Err(PortError::new("store unavailable"));
            }
            if self.baseline_state_at(root, session) != BaselineState::Absent {
                return Ok(false);
            }
            self.set_baseline_at(root, session, BaselineState::InProgress);
            Ok(true)
        }

        fn save(&self, root: &Path, session: &str, baseline: &Baseline) -> Result<(), PortError> {
            self.set_baseline_at(root, session, BaselineState::Ready(baseline.clone()));
            Ok(())
        }

        fn fail(&self, root: &Path, session: &str, reason: &str) -> Result<(), PortError> {
            self.set_baseline_at(root, session, BaselineState::Failed(reason.into()));
            Ok(())
        }
    }

    impl BaselineSpawner for World {
        fn spawn(&self, root: &Path, session: &str) -> Result<(), PortError> {
            if self.spawn_fails {
                return Err(PortError::new("cannot spawn"));
            }
            self.spawned
                .borrow_mut()
                .push((root.to_path_buf(), session.into()));
            Ok(())
        }
    }

    impl StatusStore for World {
        fn record(&self, root: &Path, status: &Status) -> Result<(), PortError> {
            if self.record_fails {
                return Err(PortError::new("store unavailable"));
            }
            self.statuses
                .borrow_mut()
                .insert(root.to_path_buf(), status.clone());
            Ok(())
        }

        fn latest(&self, root: &Path) -> Option<RecordedStatus> {
            self.statuses
                .borrow()
                .get(root)
                .map(|status| RecordedStatus {
                    at_ms: 7,
                    status: status.clone(),
                })
        }
    }
}
