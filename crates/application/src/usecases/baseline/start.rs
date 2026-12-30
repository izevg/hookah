//! `StartSession`: the session-start event.
//!
//! Finds the project of the agent's working directory, plus the projects nested below it (a
//! monorepo root holds none itself), and starts their baseline jobs in the background. A project
//! the agent edits later without having one gets its baseline lazily, on its first edit.

use std::path::{Path, PathBuf};

use hookah_domain::project::{Project, locate_project};
use hookah_domain::toolchain::{assess_harness, format_session_hint};
use hookah_domain::verdict::Notice;

use super::{ensure, probe};
use crate::ports::Ports;
use crate::usecases::request::{Outcome, StartRequest};

/// How many levels below the working directory nested projects are looked for.
const NESTED_DEPTH: usize = 3;
/// At most this many projects get a baseline job at session start.
const MAX_PROJECTS: usize = 8;

/// Starts the baseline of the session's project.
pub struct StartSession<'a> {
    ports: Ports<'a>,
    allow_dir: Option<&'a dyn Fn(&Path) -> bool>,
    hints_dir: Option<&'a dyn Fn(&Path) -> bool>,
}

impl<'a> StartSession<'a> {
    /// Creates the use case.
    pub fn new(ports: Ports<'a>) -> Self {
        Self {
            ports,
            allow_dir: None,
            hints_dir: None,
        }
    }

    /// Limits baseline jobs to discovered project roots that satisfy `allow`.
    #[must_use]
    pub fn with_dir_filter(mut self, allow: &'a dyn Fn(&Path) -> bool) -> Self {
        self.allow_dir = Some(allow);
        self
    }

    /// Enables session-start harness hints for discovered project roots where `enabled` returns
    /// `true`.
    #[must_use]
    pub fn with_hints_filter(mut self, enabled: &'a dyn Fn(&Path) -> bool) -> Self {
        self.hints_dir = Some(enabled);
        self
    }

    fn allows(&self, dir: &Path) -> bool {
        self.allow_dir.is_none_or(|allow| allow(dir))
    }

    /// Read-only discovery of all candidate project roots `run` inspects for `cwd`, in discovery
    /// order and without truncating to `MAX_PROJECTS` before filtering.
    pub fn discover_roots(&self, cwd: &Path) -> Vec<PathBuf> {
        self.collect_projects(cwd, false)
            .0
            .into_iter()
            .map(|p| p.root)
            .collect()
    }

    /// Never fails: problems become a degraded outcome.
    pub fn run(&self, request: &StartRequest) -> Outcome {
        let (mut projects, mut problem) = self.collect_projects(&request.cwd, true);
        projects.truncate(MAX_PROJECTS);
        for project in &projects {
            if let Err(reason) = ensure(&self.ports, &project.root, &request.session, true) {
                problem = problem.or(Some(reason));
            }
        }
        let mut outcome = match problem {
            Some(reason) => Outcome::degraded(reason),
            None => Outcome::pass(),
        };
        if let Some(hint) = self.harness_hint(&projects) {
            outcome.notices.push(Notice::Advisory(hint));
        }
        outcome
    }

    fn harness_hint(&self, projects: &[Project]) -> Option<String> {
        let enabled = self.hints_dir?;
        for project in projects {
            if !enabled(&project.root) {
                continue;
            }
            let Ok(toolchain) = self.ports.detector.detect(project) else {
                continue;
            };
            let has_nested_child = projects
                .iter()
                .any(|other| other.root != project.root && other.root.starts_with(&project.root));
            if has_nested_child && toolchain.is_empty() {
                continue;
            }
            if let Some(gap) = assess_harness(&toolchain) {
                return Some(format_session_hint(project.ecosystem, &gap));
            }
        }
        None
    }

    fn collect_projects(&self, cwd: &Path, apply_filter: bool) -> (Vec<Project>, Option<String>) {
        let mut projects: Vec<Project> = Vec::new();
        let mut problem = None;
        let mut dirs = vec![cwd.to_path_buf()];
        match self.ports.locator.nested_roots(cwd, NESTED_DEPTH) {
            Ok(nested) => dirs.extend(nested),
            Err(e) if !apply_filter || self.allows(cwd) => {
                problem = Some(format!("looking for nested projects: {e}"));
            }
            Err(_) => {}
        }
        for dir in dirs {
            self.record_dir_project(&dir, apply_filter, &mut projects, &mut problem);
        }
        (projects, problem)
    }

    fn record_dir_project(
        &self,
        dir: &Path,
        apply_filter: bool,
        projects: &mut Vec<Project>,
        problem: &mut Option<String>,
    ) {
        match self.project_at(dir) {
            Ok(Some(project)) => {
                let allowed = !apply_filter || self.allows(&project.root);
                if allowed && !projects.iter().any(|p| p.root == project.root) {
                    projects.push(project);
                }
            }
            Ok(None) => {}
            Err(reason) if !apply_filter || self.allows(dir) => {
                *problem = problem.take().or(Some(reason));
            }
            Err(_) => {}
        }
    }

    fn project_at(&self, dir: &std::path::Path) -> Result<Option<Project>, String> {
        let file = probe(dir);
        let manifests = self
            .ports
            .locator
            .manifests_above(&file)
            .map_err(|e| format!("locating project: {e}"))?;
        Ok(locate_project(&file, &manifests))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::Path;

    use hookah_domain::project::Manifest;
    use hookah_domain::toolchain::CheckKind;
    use hookah_domain::verdict::Verdict;

    use super::*;
    use crate::ports::BaselineState;
    use crate::ports::fakes::{World, tool};

    fn world() -> World {
        World::new("/r/Cargo.toml", vec![tool("lint", CheckKind::Lint)])
    }

    fn run(w: &World, session: &str) -> Outcome {
        StartSession::new(w.ports()).run(&StartRequest::new("/r/crates/x", session))
    }

    #[test]
    fn claims_the_baseline_and_spawns_the_job_for_the_project_root() {
        let w = world();
        assert_eq!(run(&w, "s1"), Outcome::pass());
        assert_eq!(w.baseline_state("s1"), BaselineState::InProgress);
        assert_eq!(*w.spawned.borrow(), [("/r".into(), "s1".to_string())]);
    }

    #[test]
    fn a_second_start_of_the_same_session_does_not_spawn_again() {
        let w = world();
        run(&w, "s1");
        assert_eq!(run(&w, "s1"), Outcome::pass());
        assert_eq!(w.spawned.borrow().len(), 1);
        run(&w, "s2");
        assert_eq!(w.spawned.borrow().len(), 2);
    }

    #[test]
    fn outside_any_project_nothing_happens() {
        let mut w = world();
        w.manifests = vec![];
        assert_eq!(run(&w, "s1"), Outcome::pass());
        assert!(w.spawned.borrow().is_empty());
        assert_eq!(w.baseline_state("s1"), BaselineState::Absent);
    }

    #[test]
    fn a_spawn_failure_is_recorded_and_degrades() {
        let mut w = world();
        w.spawn_fails = true;
        let Verdict::Degraded(reason) = run(&w, "s1").verdict else {
            panic!("expected degraded");
        };
        assert!(reason.contains("cannot spawn"));
        assert!(matches!(w.baseline_state("s1"), BaselineState::Failed(_)));
    }

    #[test]
    fn store_and_locator_failures_degrade() {
        let mut w = world();
        w.begin_fails = true;
        assert!(matches!(run(&w, "s").verdict, Verdict::Degraded(r) if r.contains("store")));
        let mut w = world();
        w.locate_fails = true;
        assert!(matches!(run(&w, "s").verdict, Verdict::Degraded(r) if r.contains("locating")));
    }

    fn monorepo() -> World {
        let mut w = world();
        w.manifests = ["/r", "/r/a", "/r/b", "/r/c"]
            .iter()
            .filter(|d| **d != "/r")
            .map(|d| Manifest::from_path(&PathBuf::from(format!("{d}/Cargo.toml"))).unwrap())
            .collect();
        w.nested = vec!["/r/a".into(), "/r/b".into(), "/r/c".into()];
        w
    }

    #[test]
    fn a_monorepo_root_starts_a_job_per_nested_project() {
        let w = monorepo();
        assert_eq!(run(&w, "s"), Outcome::pass());
        let roots: Vec<_> = w.spawned.borrow().iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(roots, [PathBuf::from("/r/a"), "/r/b".into(), "/r/c".into()]);
    }

    #[test]
    fn the_working_directory_project_and_nested_ones_are_not_started_twice() {
        let mut w = monorepo();
        w.manifests
            .push(Manifest::from_path(Path::new("/r/Cargo.toml")).unwrap());
        w.nested.push("/r/a".into());
        let outcome = StartSession::new(w.ports()).run(&StartRequest::new("/r", "s"));
        assert_eq!(outcome, Outcome::pass());
        let roots: Vec<_> = w.spawned.borrow().iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(roots.len(), 4);
        assert_eq!(roots[0], PathBuf::from("/r"));
    }

    #[test]
    fn at_most_eight_projects_get_a_job() {
        let mut w = world();
        w.manifests.clear();
        for i in 0..12 {
            let dir = format!("/r/p{i}");
            w.manifests
                .push(Manifest::from_path(&PathBuf::from(format!("{dir}/Cargo.toml"))).unwrap());
            w.nested.push(dir.into());
        }
        let outcome = StartSession::new(w.ports()).run(&StartRequest::new("/r", "s"));
        assert_eq!(outcome, Outcome::pass());
        assert_eq!(w.spawned.borrow().len(), 8);
    }

    #[test]
    fn a_nested_search_failure_still_baselines_the_rest_and_degrades() {
        struct Failing(World);
        let w = world();
        // `nested_roots` fails through a locator wrapper.
        impl crate::ports::ProjectLocator for Failing {
            fn manifests_above(&self, f: &Path) -> Result<Vec<Manifest>, crate::PortError> {
                self.0.manifests_above(f)
            }
            fn nested_roots(&self, _: &Path, _: usize) -> Result<Vec<PathBuf>, crate::PortError> {
                Err(crate::PortError::new("walk failed"))
            }
        }
        let failing = Failing(world());
        let mut ports = w.ports();
        ports.locator = &failing;
        let outcome = StartSession::new(ports).run(&StartRequest::new("/r", "s"));
        assert!(matches!(outcome.verdict, Verdict::Degraded(r) if r.contains("nested")));
        assert_eq!(w.spawned.borrow().len(), 1);
    }

    #[test]
    fn repeated_directories_do_not_use_up_the_project_cap() {
        let mut w = world();
        w.manifests = ["/r/p0", "/r/p1"]
            .iter()
            .map(|d| Manifest::from_path(&PathBuf::from(format!("{d}/Cargo.toml"))).unwrap())
            .collect();
        w.nested = std::iter::repeat_n(PathBuf::from("/r/p0"), 8)
            .chain([PathBuf::from("/r/p1")])
            .collect();
        StartSession::new(w.ports()).run(&StartRequest::new("/r", "s"));
        let roots: Vec<_> = w.spawned.borrow().iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(roots, [PathBuf::from("/r/p0"), "/r/p1".into()]);
    }

    struct ScopedLocator {
        inner: World,
        nested_fails: bool,
        failing_dir: Option<PathBuf>,
    }

    impl crate::ports::ProjectLocator for ScopedLocator {
        fn manifests_above(&self, f: &Path) -> Result<Vec<Manifest>, crate::PortError> {
            if self
                .failing_dir
                .as_ref()
                .is_some_and(|dir| f.starts_with(dir))
            {
                return Err(crate::PortError::new("walk failed"));
            }
            self.inner.manifests_above(f)
        }

        fn nested_roots(&self, cwd: &Path, depth: usize) -> Result<Vec<PathBuf>, crate::PortError> {
            if self.nested_fails {
                return Err(crate::PortError::new("walk failed"));
            }
            self.inner.nested_roots(cwd, depth)
        }
    }

    fn numbered_monorepo(count: usize, include_root: bool) -> World {
        let mut w = world();
        w.manifests.clear();
        if include_root {
            w.manifests
                .push(Manifest::from_path(Path::new("/r/Cargo.toml")).unwrap());
        }
        for i in 0..count {
            let dir = format!("/r/p{i}");
            w.manifests
                .push(Manifest::from_path(&PathBuf::from(format!("{dir}/Cargo.toml"))).unwrap());
            w.nested.push(dir.into());
        }
        w
    }

    #[test]
    fn discover_roots_returns_all_candidates_before_filter_and_project_cap() {
        // Arrange
        let mut w = numbered_monorepo(10, true);
        w.nested.push("/r/p0".into());
        let allow = |dir: &Path| dir != Path::new("/r/p0") && dir != Path::new("/r/p5");
        let expected: Vec<PathBuf> = std::iter::once(PathBuf::from("/r"))
            .chain((0..10).map(|i| PathBuf::from(format!("/r/p{i}"))))
            .collect();

        // Act
        let discovered = StartSession::new(w.ports())
            .with_dir_filter(&allow)
            .discover_roots(Path::new("/r"));

        // Assert
        assert_eq!(discovered, expected);
    }

    #[test]
    fn dir_filter_enqueues_allowed_roots_only_without_spending_the_cap() {
        // Arrange
        let w = numbered_monorepo(9, false);
        let allow = |dir: &Path| dir != Path::new("/r/p0");
        let expected: Vec<PathBuf> = (1..9).map(|i| PathBuf::from(format!("/r/p{i}"))).collect();

        // Act
        let outcome = StartSession::new(w.ports())
            .with_dir_filter(&allow)
            .run(&StartRequest::new("/r", "s"));

        // Assert
        assert_eq!(outcome, Outcome::pass());
        let roots: Vec<_> = w.spawned.borrow().iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(roots, expected);
        assert_eq!(
            w.baseline_state_at(Path::new("/r/p0"), "s"),
            BaselineState::Absent
        );
    }

    #[test]
    fn nested_search_failure_passes_when_cwd_is_denied() {
        // Arrange
        let w = world();
        let locator = ScopedLocator {
            inner: world(),
            nested_fails: true,
            failing_dir: None,
        };
        let mut ports = w.ports();
        ports.locator = &locator;
        let allow = |dir: &Path| dir != Path::new("/r");

        // Act
        let outcome = StartSession::new(ports)
            .with_dir_filter(&allow)
            .run(&StartRequest::new("/r", "s"));

        // Assert
        assert_eq!(outcome, Outcome::pass());
        assert!(w.spawned.borrow().is_empty());
    }

    #[test]
    fn nested_search_failure_degrades_when_cwd_is_allowed() {
        // Arrange
        let w = world();
        let locator = ScopedLocator {
            inner: world(),
            nested_fails: true,
            failing_dir: None,
        };
        let mut ports = w.ports();
        ports.locator = &locator;
        let allow = |dir: &Path| dir == Path::new("/r");

        // Act
        let outcome = StartSession::new(ports)
            .with_dir_filter(&allow)
            .run(&StartRequest::new("/r", "s"));

        // Assert
        assert!(matches!(outcome.verdict, Verdict::Degraded(r) if r.contains("nested")));
        assert_eq!(*w.spawned.borrow(), [("/r".into(), "s".to_string())]);
    }

    #[test]
    fn locator_failure_passes_when_failing_dir_is_denied() {
        // Arrange
        let mut inner = world();
        inner.manifests = vec![Manifest::from_path(Path::new("/r/good/Cargo.toml")).unwrap()];
        inner.nested = vec!["/r/bad".into(), "/r/good".into()];
        let w = world();
        let locator = ScopedLocator {
            inner,
            nested_fails: false,
            failing_dir: Some("/r/bad".into()),
        };
        let mut ports = w.ports();
        ports.locator = &locator;
        let allow = |dir: &Path| dir != Path::new("/r/bad");

        // Act
        let outcome = StartSession::new(ports)
            .with_dir_filter(&allow)
            .run(&StartRequest::new("/r", "s"));

        // Assert
        assert_eq!(outcome, Outcome::pass());
        assert_eq!(*w.spawned.borrow(), [("/r/good".into(), "s".to_string())]);
    }

    #[test]
    fn locator_failure_degrades_when_failing_dir_is_allowed() {
        // Arrange
        let mut inner = world();
        inner.manifests = vec![Manifest::from_path(Path::new("/r/good/Cargo.toml")).unwrap()];
        inner.nested = vec!["/r/bad".into(), "/r/good".into()];
        let w = world();
        let locator = ScopedLocator {
            inner,
            nested_fails: false,
            failing_dir: Some("/r/bad".into()),
        };
        let mut ports = w.ports();
        ports.locator = &locator;
        let allow = |dir: &Path| dir == Path::new("/r/bad");

        // Act
        let outcome = StartSession::new(ports)
            .with_dir_filter(&allow)
            .run(&StartRequest::new("/r", "s"));

        // Assert
        assert!(matches!(outcome.verdict, Verdict::Degraded(r) if r.contains("locating")));
        assert!(w.spawned.borrow().is_empty());
    }

    #[test]
    fn session_hint_emits_when_no_tools_or_required_check_missing() {
        let allow_all = |_: &Path| true;

        let empty = World::new("/r/package.json", vec![]);
        let outcome = StartSession::new(empty.ports())
            .with_hints_filter(&allow_all)
            .run(&StartRequest::new("/r", "s1"));
        assert!(matches!(
            outcome.notices.as_slice(),
            [Notice::Advisory(msg)] if msg.contains("node") && msg.contains("hookah recommend")
        ));

        let missing_test = World::new("/r/pyproject.toml", vec![tool("ruff", CheckKind::Lint)]);
        let outcome = StartSession::new(missing_test.ports())
            .with_hints_filter(&allow_all)
            .run(&StartRequest::new("/r", "s1"));
        assert!(matches!(
            outcome.notices.as_slice(),
            [Notice::Advisory(msg)] if msg.contains("python") && msg.contains("test")
        ));

        let complete = World::new(
            "/r/pyproject.toml",
            vec![
                tool("ruff", CheckKind::Lint),
                tool("pytest", CheckKind::Test),
            ],
        );
        let outcome = StartSession::new(complete.ports())
            .with_hints_filter(&allow_all)
            .run(&StartRequest::new("/r", "s1"));
        assert!(outcome.notices.is_empty());
    }

    #[test]
    fn session_hint_respects_opt_out_and_skips_empty_workspace_container() {
        let deny_all = |_: &Path| false;
        let empty = World::new("/r/package.json", vec![]);
        let outcome = StartSession::new(empty.ports())
            .with_hints_filter(&deny_all)
            .run(&StartRequest::new("/r", "s1"));
        assert!(outcome.notices.is_empty());

        struct WorkspaceDetector;
        impl crate::ports::ToolchainDetector for WorkspaceDetector {
            fn detect(
                &self,
                project: &Project,
            ) -> Result<hookah_domain::toolchain::Toolchain, crate::PortError> {
                if project.root == Path::new("/r") {
                    Ok(hookah_domain::toolchain::Toolchain::default())
                } else {
                    Ok(hookah_domain::toolchain::Toolchain::new(vec![
                        tool("clippy", CheckKind::Lint),
                        tool("cargo-test", CheckKind::Test),
                    ]))
                }
            }
            fn select_tests(
                &self,
                _: &Project,
                _: &[PathBuf],
            ) -> Result<hookah_domain::toolchain::TestSelection, crate::PortError> {
                Ok(hookah_domain::toolchain::TestSelection::None)
            }
            fn parse(
                &self,
                _: &Project,
                _: &hookah_domain::toolchain::Tool,
                _: &crate::ports::ProcessOutput,
            ) -> Result<Vec<hookah_domain::finding::Finding>, crate::PortError> {
                Ok(vec![])
            }
        }

        let mut w = world();
        w.manifests = vec![
            Manifest::from_path(Path::new("/r/Cargo.toml")).unwrap(),
            Manifest::from_path(Path::new("/r/crates/a/Cargo.toml")).unwrap(),
        ];
        w.nested = vec!["/r/crates/a".into()];
        let detector = WorkspaceDetector;
        let mut ports = w.ports();
        ports.detector = &detector;
        let allow_all = |_: &Path| true;
        let outcome = StartSession::new(ports)
            .with_hints_filter(&allow_all)
            .run(&StartRequest::new("/r", "s1"));
        assert!(outcome.notices.is_empty());
    }
}
