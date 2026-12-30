//! `CheckSession`: the stop phase.
//!
//! Ask the change source for the files changed since the last commit and group them by project.
//! For each project, in order:
//!
//! 1. Lint, Typecheck, Architecture, and Unused over all its changed files. This catches files
//!    changed outside edit hooks (a shell `sed`). Format never runs at stop. Unused (a
//!    whole-project analysis) runs here and never in the edit phase.
//! 2. Test, on the light tests the detector selects as related. Without related tests nothing
//!    runs, and neither does anything when more targets than the test budget are selected.
//! 3. Mutation, only if at least one changed file is a test and the change fits the mutation
//!    budget; the detector picks the targets.
//!
//! Going over a budget is never a failure: the check is skipped and a notice tells the agent.
//!
//! Findings of kind `Test` and `Mutation` are never filtered by changed lines or a baseline. With
//! a ready session baseline, the static findings reported are exactly the new ones. Tools the project
//! lacks become non-blocking `MissingTool` notices. Finding paths are rendered relative to the
//! request's display root, so projects in a monorepo stay distinguishable.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hookah_domain::finding::Severity;
use hookah_domain::light::{Budgets, CheckPolicy};
use hookah_domain::path::display_path;
use hookah_domain::project::{Project, locate_project};
use hookah_domain::session::{ChangeSet, Phase, ProjectChanges, TestRun};
use hookah_domain::slop::{SlopMode, SlopSummary};
use hookah_domain::toolchain::{CheckKind, Toolchain};
use hookah_domain::verdict::{Notice, Verdict};

use super::baseline::probe;
use super::request::{CheckRun, Outcome, RunLog, StopRequest};
use super::status::{project_roots, record};
use super::stop::policy::{evaluate_manifestless, is_supported_source, merge_policy};
use super::stop::preparation::run_prepared_test_tool;
use super::stop::slop::{StopSlopInput, run_slop};
use super::stop::{MutantPlan, prepare_project, select_mutation_targets, select_test_targets};
use crate::ports::Ports;

struct LocatedChanges {
    located: Vec<(Project, PathBuf)>,
    manifestless: Vec<PathBuf>,
    errors: Vec<String>,
}

/// Runs the static checks, related tests, and mutation testing for everything changed in the
/// session.
pub struct CheckSession<'a> {
    ports: Ports<'a>,
    report_limit: usize,
    budgets: Budgets,
    allow_dir: Option<&'a dyn Fn(&Path) -> bool>,
}

impl<'a> CheckSession<'a> {
    /// Creates the use case; `report_limit` caps the findings rendered in the report.
    pub fn new(ports: Ports<'a>, report_limit: usize) -> Self {
        Self {
            ports,
            report_limit,
            budgets: Budgets::default(),
            allow_dir: None,
        }
    }

    /// Replaces the default [`Budgets`] of the light stop phase.
    #[must_use]
    pub fn with_budgets(mut self, budgets: Budgets) -> Self {
        self.budgets = budgets;
        self
    }

    /// Limits checks to changed files whose directory satisfies `allow`.
    #[must_use]
    pub fn with_dir_filter(mut self, allow: &'a dyn Fn(&Path) -> bool) -> Self {
        self.allow_dir = Some(allow);
        self
    }

    fn allows(&self, dir: &Path) -> bool {
        self.allow_dir.is_none_or(|allow| allow(dir))
    }

    /// Read-only discovery of the changed-file config directories `run` evaluates for `root`
    /// (before filtering). Falls back to `[root]` when there are no changed checkable files.
    pub fn discover_scopes(&self, root: &Path) -> Vec<PathBuf> {
        let Ok(found) = self.collect_changed_files(root) else {
            return vec![root.to_path_buf()];
        };
        let mut scopes = Vec::new();
        let dirs = found
            .located
            .iter()
            .map(|(project, file)| file.parent().unwrap_or(&project.root))
            .chain(
                found
                    .manifestless
                    .iter()
                    .map(|file| file.parent().unwrap_or(root)),
            );
        for dir in dirs {
            let dir = dir.to_path_buf();
            if !scopes.contains(&dir) {
                scopes.push(dir);
            }
        }
        if scopes.is_empty() {
            scopes.push(root.to_path_buf());
        }
        scopes
    }

    fn collect_changed_files(&self, root: &Path) -> Result<LocatedChanges, crate::PortError> {
        let files = self.ports.changes.changed_files(root)?;
        let mut located = Vec::new();
        let mut manifestless = Vec::new();
        let mut errors = Vec::new();
        for file in files {
            match self.ports.locator.manifests_above(&file) {
                Err(e) => errors.push(format!("locating project: {e}")),
                Ok(manifests) => match locate_project(&file, &manifests) {
                    Some(p) if p.ecosystem.can_check(&file) => located.push((p, file)),
                    Some(_) => {}
                    None if is_supported_source(&file) => manifestless.push(file),
                    None => {}
                },
            }
        }
        Ok(LocatedChanges {
            located,
            manifestless,
            errors,
        })
    }

    /// Runs the stop phase in default Assist mode. Never panics and never fails on a port error.
    pub fn run(&self, request: &StopRequest) -> Outcome {
        self.run_detailed(request, &CheckPolicy::assist()).outcome
    }

    /// Runs the stop phase under `policy` and returns full per-check execution evidence.
    pub fn run_detailed(&self, request: &StopRequest, policy: &CheckPolicy) -> CheckRun {
        self.run_detailed_with_policy(request, &|_| policy.clone())
    }

    /// Runs the stop phase, resolving the effective [`CheckPolicy`] per project root.
    pub fn run_detailed_with_policy(
        &self,
        request: &StopRequest,
        policy_for: &dyn Fn(&Path) -> CheckPolicy,
    ) -> CheckRun {
        self.ports.detector.begin_request();
        let root_policy = policy_for(&request.root);
        let found = match self.collect_changed_files(&request.root) {
            Ok(found) => found,
            Err(_) if !self.allows(&request.root) => {
                return CheckRun::pass(root_policy, Vec::new());
            }
            Err(e) => return self.changes_error_run(request, root_policy, e),
        };
        let (mut total, has_root_errors) = self.root_locate_log(request, &found, &root_policy);
        let (set, mut scope) = self.build_change_set(&found.located, &request.display_root);
        let groups: Vec<_> = set.groups().collect();
        let manifestless = evaluate_manifestless(
            &found.manifestless,
            request,
            &|dir| self.allows(dir),
            policy_for,
        );
        let mut combined_policy =
            if (groups.is_empty() && !manifestless.evaluated) || has_root_errors {
                root_policy
            } else {
                CheckPolicy::assist()
            };
        let mut by_root: BTreeMap<&Path, Vec<&ProjectChanges>> = BTreeMap::new();
        for group in &groups {
            by_root
                .entry(group.project.root.as_path())
                .or_default()
                .push(*group);
        }
        for (root, root_groups) in by_root {
            let project_policy = policy_for(root);
            let root_log = self.run_root_groups(root, &root_groups, request, &project_policy);
            merge_policy(&mut combined_policy, project_policy);
            total.absorb(root_log);
        }
        let manifestless_failed = !manifestless.log.findings.is_empty();
        merge_policy(&mut combined_policy, manifestless.policy);
        scope.extend(manifestless.scope);
        total.absorb(manifestless.log);
        if !manifestless_failed {
            self.record_clean(&request.root, &found.located);
        }
        total.finish_run(
            self.report_limit,
            combined_policy,
            scope.into_iter().collect(),
        )
    }

    fn changes_error_run(
        &self,
        request: &StopRequest,
        root_policy: CheckPolicy,
        error: crate::PortError,
    ) -> CheckRun {
        let root_display = display_path(&request.root, &request.display_root);
        let mut log = RunLog::for_project(root_display);
        log.record_error(
            CheckKind::Lint,
            "changes",
            Vec::new(),
            format!("reading changes: {error}"),
        );
        log.apply_policy(&root_policy, Phase::Stop);
        log.finish_run(self.report_limit, root_policy, Vec::new())
    }

    fn root_locate_log(
        &self,
        request: &StopRequest,
        found: &LocatedChanges,
        root_policy: &CheckPolicy,
    ) -> (RunLog, bool) {
        let root_display = display_path(&request.root, &request.display_root);
        let mut total = RunLog::for_project(root_display);
        for err in &found.errors {
            total.record_error(CheckKind::Lint, "locate", Vec::new(), err.clone());
        }
        let has_errors = !total.checks.is_empty();
        if has_errors {
            total.apply_policy(root_policy, Phase::Stop);
        }
        (total, has_errors)
    }

    fn build_change_set(
        &self,
        located: &[(Project, PathBuf)],
        display_root: &Path,
    ) -> (ChangeSet, BTreeSet<PathBuf>) {
        let mut set = ChangeSet::new();
        let mut scope = BTreeSet::new();
        for (p, file) in located {
            if self.allows(file.parent().unwrap_or(&p.root)) {
                set.add(p, file);
                scope.insert(display_path(file, display_root));
            }
        }
        (set, scope)
    }

    fn run_root_groups(
        &self,
        root: &Path,
        root_groups: &[&ProjectChanges],
        request: &StopRequest,
        policy: &CheckPolicy,
    ) -> RunLog {
        let root_display = display_path(root, &request.display_root);
        let mut root_log = RunLog::for_project(root_display);
        let mut root_slop = None;
        for group in root_groups {
            let (log, slop) = self.run_project(group, request, policy);
            root_log.absorb_sibling_root(log);
            root_slop = root_slop.or(slop);
        }
        root_log.apply_policy(policy, Phase::Stop);
        let root_outcome = root_log.clone().finish(self.report_limit);
        record(
            &self.ports,
            root,
            Phase::Stop,
            &root_outcome.verdict,
            root_slop,
        );
        root_log
    }

    fn run_project(
        &self,
        group: &ProjectChanges,
        request: &StopRequest,
        policy: &CheckPolicy,
    ) -> (RunLog, Option<SlopSummary>) {
        let project = &group.project;
        let project_display = display_path(&project.root, &request.display_root);
        let mut log = RunLog::for_project(project_display);
        let Some(toolchain) = self.detect_project_toolchain(project, &mut log) else {
            return (log, None);
        };
        let prep = prepare_project(
            &self.ports,
            project,
            &group.files,
            request.session.as_deref(),
        );
        let test_targets =
            select_test_targets(&self.ports, &self.budgets, project, &group.files, &mut log);
        let mutants = select_mutation_targets(
            &self.ports,
            &self.budgets,
            project,
            &toolchain,
            &prep,
            &mut log,
        );
        let (slop_config, warnings) = self.ports.slop.config_with_warnings(project);
        log.notices
            .extend(warnings.into_iter().map(Notice::Degraded));
        log.report_missing_in_phase(&toolchain, Phase::Stop, |k| match k {
            CheckKind::Format => false,
            CheckKind::Test => !test_targets.is_empty(),
            CheckKind::Mutation => mutants.applies,
            CheckKind::Slop => {
                slop_config.mode != SlopMode::Off && slop_config.external.runs_in(Phase::Stop)
            }
            _ => true,
        });
        self.run_project_tools(
            project,
            &toolchain,
            &prep.static_targets,
            &test_targets,
            &mutants,
            &mut log,
        );
        log.filter(&prep.filter, policy, &project.root, &request.display_root);
        let slop_input = StopSlopInput {
            ports: &self.ports,
            project,
            toolchain: &toolchain,
            config: &slop_config,
            policy,
            prep: &prep,
            display_root: &request.display_root,
            report_limit: self.report_limit,
        };
        let slop = run_slop(&slop_input, &mut log);
        (log, slop)
    }

    fn detect_project_toolchain(&self, project: &Project, log: &mut RunLog) -> Option<Toolchain> {
        let toolchain = match self.ports.detector.detect(project) {
            Ok(t) => t,
            Err(e) => {
                log.record_error(
                    CheckKind::Lint,
                    "detect",
                    Vec::new(),
                    format!("detecting toolchain: {e}"),
                );
                return None;
            }
        };
        if let Some(err) = toolchain.detection_error() {
            log.record_error(
                CheckKind::Lint,
                "detect",
                Vec::new(),
                format!("detecting toolchain: {err}"),
            );
        }
        Some(toolchain)
    }

    fn run_project_tools(
        &self,
        project: &Project,
        toolchain: &Toolchain,
        static_targets: &[String],
        test_targets: &[String],
        mutants: &MutantPlan,
        log: &mut RunLog,
    ) {
        let mut test_run = TestRun::NotRun;
        for &kind in Phase::Stop.check_kinds() {
            if kind == CheckKind::Mutation && !test_run.allows_mutation() {
                continue;
            }
            if kind == CheckKind::Mutation
                && let Some((skip, skipped_targets)) = &mutants.budget_skip
            {
                log.skipped(skip);
                log.record_skipped(
                    CheckKind::Mutation,
                    "mutation",
                    skipped_targets.clone(),
                    skip.to_string(),
                );
                continue;
            }
            let targets = match kind {
                CheckKind::Test => test_targets,
                CheckKind::Mutation => &mutants.targets,
                _ => static_targets,
            };
            if targets.is_empty() {
                continue;
            }
            let next = self.run_kind_tools(project, toolchain, kind, targets, log);
            if kind == CheckKind::Test {
                test_run = next;
            }
        }
    }

    fn run_kind_tools(
        &self,
        project: &Project,
        toolchain: &Toolchain,
        kind: CheckKind,
        targets: &[String],
        log: &mut RunLog,
    ) -> TestRun {
        let (found_before, failed_before) = (log.findings.len(), log.failure_count());
        let mut ran = false;
        for tool in toolchain.of_kind(kind) {
            if kind == CheckKind::Test {
                ran |= run_prepared_test_tool(&self.ports, project, tool, targets, log);
            } else {
                log.run_tool(&self.ports, project, Phase::Stop, tool, targets);
            }
        }
        let degraded = log.failure_count() > failed_before;
        let errors = log.findings[found_before..]
            .iter()
            .any(|f| f.kind == CheckKind::Test && f.severity == Severity::Error);
        TestRun::observe(ran || degraded, errors, degraded)
    }

    /// Records a clean stop pass for the root project when nothing changed, and clears stale
    /// non-passing statuses on untouched nested projects whose changes are already gone.
    fn record_clean(&self, root: &Path, located: &[(Project, PathBuf)]) {
        let touched: BTreeSet<&Path> = located.iter().map(|(p, _)| p.root.as_path()).collect();
        let direct = if located.is_empty() && self.allows(root) {
            let probe = probe(root);
            self.ports
                .locator
                .manifests_above(&probe)
                .ok()
                .and_then(|manifests| locate_project(&probe, &manifests))
                .map(|project| project.root)
        } else {
            None
        };
        for project_root in project_roots(&self.ports, root) {
            if touched.contains(project_root.as_path()) || !self.allows(&project_root) {
                continue;
            }
            let stale = self
                .ports
                .statuses
                .latest(&project_root)
                .is_some_and(|recorded| {
                    recorded.status.standing != hookah_domain::status::Standing::Pass
                });
            if stale || direct.as_deref() == Some(project_root.as_path()) {
                record(
                    &self.ports,
                    &project_root,
                    Phase::Stop,
                    &Verdict::Pass,
                    None,
                );
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::Path;

    use hookah_domain::finding::{Finding, Location, Severity};
    use hookah_domain::light::{CheckPolicy, FindingWaiver, POLICY_RULE_ID, PolicyMode};
    use hookah_domain::session::ChangedLines;
    use hookah_domain::slop::clone_findings;
    use hookah_domain::toolchain::{MissingTool, MutationSelection, TestSelection};
    use hookah_domain::verdict::{CheckStatus, Notice, Verdict};

    use super::*;
    use crate::ports::fakes::{World, tool};

    fn world() -> World {
        let mut w = World::new(
            "/r/Cargo.toml",
            vec![
                tool("fmt", CheckKind::Format),
                tool("test", CheckKind::Test),
            ],
        );
        w.files = vec![
            "/r/src/a.rs".into(),
            "/r/src/b.rs".into(),
            "/r/README.md".into(),
        ];
        w
    }

    fn run(w: &World) -> Outcome {
        CheckSession::new(w.ports(), 20).run(&StopRequest::new("/r"))
    }

    #[test]
    fn slop_stop_modes_report_only_touched_files_and_record_the_index() {
        use hookah_domain::slop::{FileSlop, SlopMode};

        let mut w = world();
        let file = |path| FileSlop {
            path: Path::new(path).to_path_buf(),
            findings: vec![finding(
                CheckKind::Slop,
                Severity::Warning,
                path,
                2,
                "sloppy",
            )],
            ..Default::default()
        };
        w.slop_project.files = vec![file("src/a.rs"), file("src/untouched.rs")];

        assert_eq!(run(&w), Outcome::pass());
        assert_eq!(w.slop_project_calls.get(), 0);

        w.slop_config.mode = SlopMode::Warn;
        let out = run(&w);
        assert_eq!(out.verdict, Verdict::Pass);
        assert_eq!(
            out.notices,
            [Notice::Advisory(
                "src/a.rs:2: [slop] warning: sloppy".into()
            )]
        );
        assert_eq!(w.slop_project_calls.get(), 1);
        assert!(w.statuses.borrow()[Path::new("/r")].slop.is_some());

        w.slop_config.mode = SlopMode::Block;
        assert_eq!(run(&w).verdict, Verdict::Pass);

        w.slop_fails = true;
        assert_eq!(
            run(&w).verdict,
            Outcome::degraded("slop: analysis failed").verdict
        );
        assert_eq!(w.statuses.borrow()[Path::new("/r")].slop, None);
    }

    #[test]
    fn slop_stop_compares_touched_hotspots_against_the_snapshot() {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;
        use hookah_domain::session::LineRange;
        use hookah_domain::slop::{FileSlop, FunctionMetrics, SlopMode, snapshot_from_project};

        let mut w = world();
        w.slop_config.mode = SlopMode::Block;
        w.lines = ChangedLines::Ranges(vec![LineRange::new(9, 9).unwrap()]);
        let file = |cc, sloc| FileSlop {
            path: "src/a.rs".into(),
            sloc,
            state: hookah_domain::slop::AnalysisState::Complete,
            functions: vec![FunctionMetrics {
                name: "parse".into(),
                start_line: 4,
                cc,
                sloc: 20,
                ..Default::default()
            }],
            ..Default::default()
        };
        w.slop_project.files = vec![file(16, 450)];
        let unverified = run(&w);
        assert_eq!(unverified.verdict, Verdict::Pass);
        assert!(unverified.notices[0].to_string().contains("Absent"));

        let snapshot = snapshot_from_project(&w.slop_project, &Default::default(), &w.slop_config);
        let baseline = Baseline::default().with_slop(snapshot);
        assert!(!baseline.is_empty());
        w.set_baseline("s", BaselineState::Ready(baseline));
        let request = StopRequest::new("/r").with_session(Some("s".into()));

        w.slop_project.files = vec![file(12, 440)];
        assert_eq!(
            CheckSession::new(w.ports(), 20).run(&request),
            Outcome::pass()
        );

        w.slop_project.files = vec![file(17, 440)];
        let out = CheckSession::new(w.ports(), 20).run(&request);
        assert!(matches!(out.verdict, Verdict::Fail(r)
            if r.findings().len() == 1 && r.findings()[0].rule.as_deref() == Some("slop/complexity")));
    }

    #[test]
    fn slop_stop_filters_production_clones_against_the_changed_lines_and_baseline() {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;
        use hookah_domain::session::LineRange;
        use hookah_domain::slop::{CloneGroup, CloneMember, FileSlop, SlopMode, warning};

        let mut w = world();
        w.slop_config.mode = SlopMode::Warn;
        let member = |path| CloneMember {
            path: PathBuf::from(path),
            start_line: 4,
            end_line: 7,
            token_count: 120,
            line_count: 4,
        };
        w.slop_project.production_clones = vec![CloneGroup {
            id: "group".into(),
            token_count: 120,
            members: vec![member("src/a.rs"), member("src/untouched.rs")],
        }];
        w.slop_project.files = vec![FileSlop {
            path: "src/a.rs".into(),
            findings: vec![warning(
                Path::new("src/a.rs"),
                4,
                "slop/duplication",
                "per-file clone",
            )],
            ..Default::default()
        }];
        w.lines = ChangedLines::Ranges(vec![LineRange::new(9, 9).unwrap()]);
        let no_changed_lines = run(&w);
        assert_eq!(no_changed_lines.verdict, Verdict::Pass);
        assert!(no_changed_lines.notices.is_empty());
        w.lines = ChangedLines::All;
        let outcome = run(&w);
        assert_eq!(outcome.verdict, Verdict::Pass);
        assert!(matches!(&outcome.notices[..], [Notice::Advisory(message)]
            if message.starts_with("src/a.rs:4:") && message.contains("120 duplicated tokens")));

        let known = clone_findings(&w.slop_project.production_clones, None);
        w.set_baseline("s", BaselineState::Ready(Baseline::from_findings(&known)));
        let request = StopRequest::new("/r").with_session(Some("s".into()));
        let known = CheckSession::new(w.ports(), 20).run(&request);
        assert_eq!(known.verdict, Verdict::Pass);
        assert!(known.notices.is_empty());
    }

    #[test]
    fn slop_stop_advises_or_blocks_verified_file_growth() {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;
        use hookah_domain::slop::{AnalysisState, FileSlop, ProjectSlop, snapshot_from_project};

        let mut w = world();
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![FileSlop {
            path: "src/a.rs".into(),
            sloc: 500,
            state: AnalysisState::Complete,
            ..FileSlop::default()
        }];
        let before =
            snapshot_from_project(&ProjectSlop::default(), &Default::default(), &w.slop_config);
        w.set_baseline(
            "s",
            BaselineState::Ready(Baseline::default().with_slop(before)),
        );
        let request = StopRequest::new("/r").with_session(Some("s".into()));

        let warn = CheckSession::new(w.ports(), 20).run(&request);
        assert_eq!(warn.verdict, Verdict::Pass);
        assert!(
            matches!(&warn.notices[..], [Notice::Advisory(m)] if m.contains("500 source lines"))
        );
        assert_eq!(
            w.statuses.borrow()[Path::new("/r")]
                .slop
                .unwrap()
                .structural_excess,
            100
        );

        w.slop_config.mode = SlopMode::Block;
        let block = CheckSession::new(w.ports(), 20).run(&request);
        assert!(matches!(block.verdict, Verdict::Fail(r)
            if r.findings().len() == 1 && r.findings()[0].rule.as_deref() == Some("slop/file-size")));
    }

    fn finding(kind: CheckKind, sev: Severity, path: &str, line: u32, msg: &str) -> Finding {
        Finding::new(kind, sev, Location::line(path, line), msg)
    }

    #[test]
    fn no_related_tests_runs_nothing() {
        let w = world();
        assert_eq!(run(&w), Outcome::pass());
        assert!(w.calls().is_empty());
    }

    #[test]
    fn runs_test_tools_with_selected_targets_and_never_format() {
        let mut w = world();
        w.selection = TestSelection::Targets(vec!["pkg_a".into(), "pkg_b".into()]);
        assert_eq!(run(&w), Outcome::pass());
        assert_eq!(w.calls(), ["test pkg_a,pkg_b"]);
    }

    #[test]
    fn static_checks_run_over_all_changed_files_before_tests() {
        let mut w = World::new(
            "/r/Cargo.toml",
            vec![
                tool("mut", CheckKind::Mutation),
                tool("test", CheckKind::Test),
                tool("arch", CheckKind::Architecture),
                tool("types", CheckKind::Typecheck),
                tool("lint", CheckKind::Lint),
                tool("fmt", CheckKind::Format),
            ],
        );
        w.files = vec!["/r/src/b.rs".into(), "/r/src/a.rs".into()];
        w.selection = TestSelection::Targets(vec!["t".into()]);
        assert_eq!(run(&w), Outcome::pass());
        assert_eq!(
            w.calls(),
            [
                "lint src/a.rs,src/b.rs",
                "types src/a.rs,src/b.rs",
                "arch src/a.rs,src/b.rs",
                "test t"
            ]
        );
    }

    #[test]
    fn unused_code_runs_after_architecture_at_stop() {
        let mut w = World::new(
            "/r/Cargo.toml",
            vec![
                tool("unused", CheckKind::Unused),
                tool("arch", CheckKind::Architecture),
            ],
        );
        w.files = vec!["/r/src/a.rs".into()];
        assert_eq!(run(&w), Outcome::pass());
        assert_eq!(w.calls(), ["arch src/a.rs", "unused src/a.rs"]);
    }

    #[test]
    fn mutation_runs_only_when_a_changed_file_is_a_test() {
        let mut w = world();
        w.toolchain =
            hookah_domain::toolchain::Toolchain::new(vec![tool("mut", CheckKind::Mutation)]);
        w.mutants = MutationSelection::Targets(vec!["src/a.rs".into()]);
        assert_eq!(run(&w), Outcome::pass());
        assert!(w.calls().is_empty());
        assert!(w.mutant_calls.borrow().is_empty());

        w.test_files = vec!["/r/src/b.rs".into()];
        assert_eq!(run(&w), Outcome::pass());
        assert_eq!(w.calls(), ["mut src/a.rs"]);
        assert_eq!(
            *w.mutant_calls.borrow(),
            [(
                vec![Path::new("/r/src/b.rs").to_path_buf()],
                vec![Path::new("/r/src/a.rs").to_path_buf()]
            )]
        );
    }

    #[test]
    fn mutation_with_no_targets_runs_nothing() {
        let mut w = world();
        w.toolchain =
            hookah_domain::toolchain::Toolchain::new(vec![tool("mut", CheckKind::Mutation)]);
        w.test_files = vec!["/r/src/b.rs".into()];
        assert_eq!(run(&w), Outcome::pass());
        assert!(w.calls().is_empty());
    }

    fn mutation_world() -> World {
        let mut w = world();
        w.toolchain = hookah_domain::toolchain::Toolchain::new(vec![
            tool("test", CheckKind::Test),
            tool("mut", CheckKind::Mutation),
        ]);
        w.test_files = vec!["/r/src/b.rs".into()];
        w.selection = TestSelection::Targets(vec!["t".into()]);
        w.mutants = MutationSelection::Targets(vec!["src/a.rs".into()]);
        w
    }

    fn run_with(w: &World, budgets: Budgets) -> Outcome {
        CheckSession::new(w.ports(), 20)
            .with_budgets(budgets)
            .run(&StopRequest::new("/r"))
    }

    fn degraded(text: &str) -> Notice {
        Notice::Degraded(text.into())
    }

    #[test]
    fn tests_over_the_budget_are_not_run_and_a_notice_says_so() {
        let mut w = world();
        w.selection = TestSelection::Targets(vec!["a".into(), "b".into(), "c".into()]);
        let out = run_with(&w, Budgets::new(2, 3, 150));
        assert_eq!(out.verdict, Verdict::Pass);
        assert_eq!(
            out.notices,
            [degraded(
                "3 related tests selected; above the light budget of 2, run them yourself"
            )]
        );
        assert!(w.calls().is_empty());
        // Exactly at the budget still runs.
        let out = run_with(&w, Budgets::new(3, 3, 150));
        assert_eq!(out, Outcome::pass());
        assert_eq!(w.calls(), ["test a,b,c"]);
    }

    #[test]
    fn a_zero_test_budget_runs_no_tests_and_says_nothing() {
        let mut w = world();
        w.selection = TestSelection::Targets(vec!["a".into()]);
        assert_eq!(run_with(&w, Budgets::new(0, 3, 150)), Outcome::pass());
        assert!(w.calls().is_empty());
    }

    #[test]
    fn skipped_tests_do_not_report_a_missing_test_tool() {
        let mut w = world();
        w.toolchain =
            hookah_domain::toolchain::Toolchain::new(vec![]).with_missing(vec![MissingTool::new(
                "runner",
                CheckKind::Test,
                "install it",
            )]);
        w.selection = TestSelection::Targets(vec!["a".into(), "b".into()]);
        let out = run_with(&w, Budgets::new(1, 3, 150));
        assert_eq!(out.notices.len(), 1);
        assert!(matches!(&out.notices[0], Notice::Degraded(_)));
    }

    #[test]
    fn mutation_over_the_file_budget_is_skipped_with_a_notice() {
        let w = mutation_world();
        // Two code files changed (a.rs and b.rs), ten lines each by default.
        let out = run_with(&w, Budgets::new(25, 1, 150));
        assert_eq!(out.verdict, Verdict::Pass);
        assert_eq!(
            out.notices,
            [degraded(
                "mutation testing skipped: change too large (2 files / 20 lines, budget 1 / 150)"
            )]
        );
        assert_eq!(w.calls(), ["test t"]);
        assert_eq!(run_with(&w, Budgets::new(25, 2, 20)), Outcome::pass());
    }

    #[test]
    fn mutation_over_the_line_budget_counts_ranges_and_new_files() {
        let mut w = mutation_world();
        w.lines = ChangedLines::Ranges(vec![
            hookah_domain::session::LineRange::new(3, 7).unwrap(),
            hookah_domain::session::LineRange::new(9, 9).unwrap(),
        ]);
        let out = run_with(&w, Budgets::new(25, 3, 11));
        assert_eq!(
            out.notices,
            [degraded(
                "mutation testing skipped: change too large (2 files / 12 lines, budget 3 / 11)"
            )]
        );
        assert_eq!(w.calls(), ["test t"]);
        assert_eq!(run_with(&w, Budgets::new(25, 3, 12)), Outcome::pass());

        // A new file counts as long as the file is; an unreadable one counts as nothing.
        let mut w = mutation_world();
        w.file_lines = 100;
        assert_eq!(run_with(&w, Budgets::new(25, 3, 199)).notices.len(), 1);
        assert_eq!(run_with(&w, Budgets::new(25, 3, 200)), Outcome::pass());
        w.lines_fail = true;
        assert_eq!(run_with(&w, Budgets::new(25, 3, 1)), Outcome::pass());
    }

    #[test]
    fn a_zero_mutation_budget_switches_mutation_off_silently() {
        let w = mutation_world();
        for budgets in [Budgets::new(25, 0, 150), Budgets::new(25, 3, 0)] {
            assert_eq!(run_with(&w, budgets), Outcome::pass());
            assert_eq!(w.calls().last().unwrap(), "test t");
        }
        assert_eq!(w.calls(), ["test t", "test t"]);
    }

    #[test]
    fn a_large_change_without_a_mutation_tool_says_nothing_about_mutation() {
        let mut w = mutation_world();
        w.toolchain = hookah_domain::toolchain::Toolchain::new(vec![tool("test", CheckKind::Test)]);
        assert_eq!(run_with(&w, Budgets::new(25, 1, 1)), Outcome::pass());
    }

    #[test]
    fn mutation_skip_is_not_announced_when_failed_tests_stop_the_run_first() {
        let mut w = mutation_world();
        w.findings.insert(
            "test".into(),
            vec![finding(
                CheckKind::Test,
                Severity::Error,
                "src/a.rs",
                3,
                "assertion failed",
            )],
        );
        let out = run_with(&w, Budgets::new(25, 1, 150));
        assert!(matches!(out.verdict, Verdict::Fail(_)));
        assert!(out.notices.is_empty());
    }

    #[test]
    fn a_mutation_timeout_degrades_and_never_fails() {
        let mut w = mutation_world();
        w.timeouts = vec!["mut".into()];
        let out = run(&w);
        assert!(matches!(out.verdict, Verdict::Degraded(r) if r.contains("mut timed out")));
        assert_eq!(w.calls(), ["test t", "mut src/a.rs"]);
    }

    #[test]
    fn mutation_is_skipped_after_failed_tests() {
        let mut w = mutation_world();
        w.findings.insert(
            "test".into(),
            vec![finding(
                CheckKind::Test,
                Severity::Error,
                "src/a.rs",
                3,
                "assertion failed",
            )],
        );
        assert!(matches!(run(&w).verdict, Verdict::Fail(_)));
        assert_eq!(w.calls(), ["test t"]);

        let mut w = mutation_world();
        w.run_fails = vec!["test".into()];
        assert!(matches!(run(&w).verdict, Verdict::Degraded(_)));
        assert_eq!(w.calls(), ["test t"]);

        let mut w = mutation_world();
        w.timeouts = vec!["test".into()];
        assert!(matches!(run(&w).verdict, Verdict::Degraded(_)));
        assert_eq!(w.calls(), ["test t"]);
    }

    #[test]
    fn mutation_runs_after_green_tests_and_when_no_tests_ran() {
        let w = mutation_world();
        assert_eq!(run(&w), Outcome::pass());
        assert_eq!(w.calls(), ["test t", "mut src/a.rs"]);

        let mut w = mutation_world();
        w.selection = TestSelection::None;
        assert_eq!(run(&w), Outcome::pass());
        assert_eq!(w.calls(), ["mut src/a.rs"]);
    }

    #[test]
    fn test_warnings_do_not_block_mutation() {
        let mut w = mutation_world();
        w.findings.insert(
            "test".into(),
            vec![finding(
                CheckKind::Test,
                Severity::Warning,
                "src/a.rs",
                3,
                "slow test",
            )],
        );
        run(&w);
        assert_eq!(w.calls(), ["test t", "mut src/a.rs"]);
    }

    #[test]
    fn surviving_mutants_fail_and_are_not_line_filtered() {
        let mut w = world();
        w.toolchain =
            hookah_domain::toolchain::Toolchain::new(vec![tool("mut", CheckKind::Mutation)]);
        w.test_files = vec!["/r/src/b.rs".into()];
        w.mutants = MutationSelection::Targets(vec!["src/a.rs".into()]);
        w.lines = ChangedLines::Ranges(vec![]);
        w.findings.insert(
            "mut".into(),
            vec![finding(
                CheckKind::Mutation,
                Severity::Error,
                "src/a.rs",
                9,
                "mutant survived: replace + with -",
            )],
        );
        let Verdict::Fail(r) = run(&w).verdict else {
            panic!("expected fail");
        };
        assert_eq!(
            r.lines(),
            ["src/a.rs:9: [mutation] mutant survived: replace + with -"]
        );
    }

    #[test]
    fn test_warnings_outside_changed_lines_are_kept_but_lint_warnings_are_not() {
        let mut w = world();
        w.toolchain = hookah_domain::toolchain::Toolchain::new(vec![
            tool("lint", CheckKind::Lint),
            tool("test", CheckKind::Test),
        ]);
        w.selection = TestSelection::Targets(vec!["t".into()]);
        w.lines = ChangedLines::Ranges(vec![]);
        w.findings.insert(
            "lint".into(),
            vec![finding(
                CheckKind::Lint,
                Severity::Warning,
                "src/a.rs",
                1,
                "l",
            )],
        );
        w.findings.insert(
            "test".into(),
            vec![finding(
                CheckKind::Test,
                Severity::Warning,
                "src/a.rs",
                2,
                "t",
            )],
        );
        let Verdict::Fail(r) = run(&w).verdict else {
            panic!("expected fail");
        };
        assert_eq!(r.lines(), ["src/a.rs:2: warning: t"]);
    }

    #[test]
    fn lint_findings_at_stop_are_filtered_by_changed_lines() {
        let mut w = world();
        w.toolchain = hookah_domain::toolchain::Toolchain::new(vec![tool("lint", CheckKind::Lint)]);
        w.findings.insert(
            "lint".into(),
            vec![
                finding(CheckKind::Lint, Severity::Warning, "src/a.rs", 1, "w"),
                finding(CheckKind::Lint, Severity::Error, "src/c.rs", 1, "e"),
            ],
        );
        let Verdict::Fail(r) = run(&w).verdict else {
            panic!("expected fail");
        };
        assert_eq!(r.lines(), ["src/c.rs:1: e", "src/a.rs:1: warning: w"]);
    }

    #[test]
    fn missing_tools_become_notices_per_phase_rules() {
        let mut w = world();
        let missing = vec![
            MissingTool::new("fmt", CheckKind::Format, "h"),
            MissingTool::new("tsc", CheckKind::Typecheck, "h"),
            MissingTool::new("runner", CheckKind::Test, "h"),
            MissingTool::new("mutator", CheckKind::Mutation, "h"),
        ];
        w.toolchain = hookah_domain::toolchain::Toolchain::default().with_missing(missing);
        let names = |o: &Outcome| -> Vec<String> {
            o.notices
                .iter()
                .map(|n| match n {
                    Notice::MissingTool(t) => t.name.clone(),
                    other => panic!("unexpected {other:?}"),
                })
                .collect()
        };
        // No related tests and no changed test: only the static kind is missing-relevant.
        let out = run(&w);
        assert_eq!(out.verdict, Verdict::Pass);
        assert_eq!(names(&out), ["tsc"]);
        // Related tests and a changed test file: everything but Format.
        w.selection = TestSelection::Targets(vec!["t".into()]);
        w.test_files = vec!["/r/src/b.rs".into()];
        assert_eq!(names(&run(&w)), ["tsc", "runner", "mutator"]);
    }

    #[test]
    fn failing_tests_fail_the_verdict() {
        let mut w = world();
        w.selection = TestSelection::Targets(vec!["t".into()]);
        w.findings.insert(
            "test".into(),
            vec![finding(
                CheckKind::Test,
                Severity::Error,
                "src/a.rs",
                3,
                "assertion failed",
            )],
        );
        let Verdict::Fail(r) = run(&w).verdict else {
            panic!("expected fail");
        };
        assert_eq!(r.lines(), ["src/a.rs:3: assertion failed"]);
    }

    #[test]
    fn nested_project_paths_are_relative_to_the_display_root() {
        let mut w = world();
        w.manifests = vec![
            hookah_domain::project::Manifest::from_path(Path::new("/r/pkg/Cargo.toml")).unwrap(),
        ];
        w.files = vec!["/r/pkg/src/a.rs".into()];
        w.selection = TestSelection::Targets(vec!["t".into()]);
        w.findings.insert(
            "test".into(),
            vec![finding(
                CheckKind::Test,
                Severity::Error,
                "src/a.rs",
                3,
                "boom",
            )],
        );
        let lines = |req: StopRequest| {
            let Verdict::Fail(r) = CheckSession::new(w.ports(), 20).run(&req).verdict else {
                panic!("expected fail");
            };
            r.lines()
        };
        assert_eq!(lines(StopRequest::new("/r")), ["pkg/src/a.rs:3: boom"]);
        assert_eq!(
            lines(StopRequest::new("/r").with_display_root("/r/pkg")),
            ["src/a.rs:3: boom"]
        );
        assert_eq!(
            lines(StopRequest::new("/r").with_display_root("/other")),
            ["/r/pkg/src/a.rs:3: boom"]
        );
    }

    #[test]
    fn sibling_project_paths_render_normalized_like_in_the_edit_phase() {
        let mut w = world();
        w.manifests = vec![
            hookah_domain::project::Manifest::from_path(Path::new("/r/core/Cargo.toml")).unwrap(),
        ];
        w.files = vec!["/r/core/src/a.rs".into()];
        w.selection = TestSelection::Targets(vec!["t".into()]);
        w.findings.insert(
            "test".into(),
            vec![finding(
                CheckKind::Test,
                Severity::Error,
                "src/a.rs",
                3,
                "boom",
            )],
        );
        let lines = |req: StopRequest| {
            let Verdict::Fail(r) = CheckSession::new(w.ports(), 20).run(&req).verdict else {
                panic!("expected fail");
            };
            r.lines()
        };
        // A non-normalized display root renders the same as its normalized form.
        assert_eq!(
            lines(StopRequest::new("/r").with_display_root("/r/app/..")),
            ["core/src/a.rs:3: boom"]
        );
        // A sibling directory is outside the display root: absolute, never `core/../`.
        assert_eq!(
            lines(StopRequest::new("/r").with_display_root("/r/app")),
            ["/r/core/src/a.rs:3: boom"]
        );
    }

    #[test]
    fn port_errors_degrade() {
        let mut w = world();
        w.files_fail = true;
        assert!(matches!(run(&w).verdict, Verdict::Degraded(_)));
        let mut w = world();
        w.select_fails = true;
        assert!(matches!(run(&w).verdict, Verdict::Degraded(_)));
        let mut w = world();
        w.selection = TestSelection::Targets(vec!["t".into()]);
        w.timeouts = vec!["test".into()];
        assert!(matches!(run(&w).verdict, Verdict::Degraded(_)));
    }

    mod baseline {
        use hookah_domain::finding::baseline::Baseline;

        use super::*;
        use crate::ports::BaselineState;

        fn lint_world() -> World {
            let mut w = World::new(
                "/r/Cargo.toml",
                vec![tool("lint", CheckKind::Lint), tool("test", CheckKind::Test)],
            );
            w.files = vec!["/r/src/a.rs".into()];
            w.selection = TestSelection::Targets(vec!["t".into()]);
            w
        }

        fn run_in_session(w: &World, session: Option<&str>) -> Outcome {
            let request = StopRequest::new("/r").with_session(session.map(Into::into));
            CheckSession::new(w.ports(), 20).run(&request)
        }

        fn lines(out: Outcome) -> Vec<String> {
            match out.verdict {
                Verdict::Fail(r) => r.lines(),
                _ => vec![],
            }
        }

        #[test]
        fn only_new_static_findings_are_reported_and_tests_never_filtered() {
            let mut w = lint_world();
            let old = finding(CheckKind::Lint, Severity::Error, "src/other.rs", 1, "old");
            let new = finding(CheckKind::Lint, Severity::Warning, "src/other.rs", 2, "new");
            let test = finding(CheckKind::Test, Severity::Error, "src/other.rs", 1, "boom");
            w.findings.insert("lint".into(), vec![old.clone(), new]);
            w.findings.insert("test".into(), vec![test.clone()]);
            assert_eq!(
                lines(run_in_session(&w, None)),
                ["src/other.rs:1: old", "src/other.rs:1: boom"]
            );
            w.set_baseline(
                "s",
                BaselineState::Ready(Baseline::from_findings([&old, &test])),
            );
            assert_eq!(
                lines(run_in_session(&w, Some("s"))),
                ["src/other.rs:1: boom", "src/other.rs:2: warning: new"]
            );
        }

        #[test]
        fn the_stop_phase_never_starts_a_baseline_job() {
            let w = lint_world();
            run_in_session(&w, Some("s"));
            assert!(w.spawned.borrow().is_empty());
            assert_eq!(w.baseline_state("s"), BaselineState::Absent);
        }
    }

    #[test]
    fn records_the_stop_status_of_each_project() {
        use hookah_domain::status::Standing;
        let mut w = world();
        w.selection = TestSelection::Targets(vec!["t".into()]);
        w.findings.insert(
            "test".into(),
            vec![finding(
                CheckKind::Test,
                Severity::Error,
                "src/a.rs",
                3,
                "boom",
            )],
        );
        run(&w);
        let statuses = w.statuses.borrow();
        let status = &statuses[Path::new("/r")];
        assert_eq!(status.phase, Phase::Stop);
        assert_eq!(status.standing, Standing::Fail);
        assert_eq!(status.problems, 1);
    }

    #[test]
    fn a_clean_session_replaces_an_old_failure() {
        use hookah_domain::status::Standing;
        let mut w = world();
        w.files = vec![];
        w.slop_config.mode = SlopMode::Warn;
        let failing = Verdict::Degraded("old".into());
        record(&w.ports(), Path::new("/r"), Phase::Edit, &failing, None);
        assert_eq!(run(&w), Outcome::pass());
        assert_eq!(w.slop_project_calls.get(), 0);
        let statuses = w.statuses.borrow();
        assert_eq!(statuses[Path::new("/r")].standing, Standing::Pass);
        assert_eq!(statuses[Path::new("/r")].phase, Phase::Stop);
    }

    #[test]
    fn an_unwritable_status_store_changes_no_verdict() {
        let mut w = world();
        w.record_fails = true;
        assert_eq!(run(&w), Outcome::pass());
    }

    mod dir_filter {
        use std::path::PathBuf;

        use hookah_domain::project::Manifest;
        use hookah_domain::status::Standing;

        use super::*;

        #[test]
        fn discover_scopes_returns_unique_config_dirs_before_filtering() {
            // Arrange
            let mut w = world();
            w.files = vec![
                "/r/src/a.rs".into(),
                "/r/src/b.rs".into(),
                "/r/tests/t.rs".into(),
                "/r/README.md".into(),
            ];
            let allow = |dir: &Path| dir != Path::new("/r/tests");

            // Act
            let scopes = CheckSession::new(w.ports(), 20)
                .with_dir_filter(&allow)
                .discover_scopes(Path::new("/r"));

            // Assert
            assert_eq!(scopes, [PathBuf::from("/r/src"), PathBuf::from("/r/tests")]);
        }

        #[test]
        fn discover_scopes_falls_back_to_root_when_no_checkable_files_changed() {
            // Arrange
            let mut w = world();
            w.files = vec!["/r/README.md".into()];

            // Act
            let scopes = CheckSession::new(w.ports(), 20).discover_scopes(Path::new("/r"));

            // Assert
            assert_eq!(scopes, [PathBuf::from("/r")]);
        }

        #[test]
        fn discover_scopes_falls_back_to_root_on_enumeration_error() {
            // Arrange
            let mut w = world();
            w.files_fail = true;

            // Act
            let scopes = CheckSession::new(w.ports(), 20).discover_scopes(Path::new("/r"));

            // Assert
            assert_eq!(scopes, [PathBuf::from("/r")]);
        }

        #[test]
        fn enumeration_error_passes_when_root_is_denied() {
            // Arrange
            let mut w = world();
            w.files_fail = true;
            let allow = |dir: &Path| dir != Path::new("/r");

            // Act
            let outcome = CheckSession::new(w.ports(), 20)
                .with_dir_filter(&allow)
                .run(&StopRequest::new("/r"));

            // Assert
            assert_eq!(outcome, Outcome::pass());
            assert!(w.statuses.borrow().is_empty());
        }

        #[test]
        fn enumeration_error_degrades_when_root_is_allowed() {
            // Arrange
            let mut w = world();
            w.files_fail = true;
            let allow = |dir: &Path| dir == Path::new("/r");

            // Act
            let outcome = CheckSession::new(w.ports(), 20)
                .with_dir_filter(&allow)
                .run(&StopRequest::new("/r"));

            // Assert
            assert!(
                matches!(outcome.verdict, Verdict::Degraded(r) if r.contains("reading changes"))
            );
        }

        #[test]
        fn dir_filter_checks_only_allowed_changed_scopes() {
            // Arrange
            let mut w = World::new("/r/a/Cargo.toml", vec![tool("lint", CheckKind::Lint)]);
            w.manifests
                .push(Manifest::from_path(Path::new("/r/b/Cargo.toml")).unwrap());
            w.files = vec!["/r/a/src/one.rs".into(), "/r/b/src/two.rs".into()];
            let allow = |dir: &Path| dir == Path::new("/r/a/src");

            // Act
            let outcome = CheckSession::new(w.ports(), 20)
                .with_dir_filter(&allow)
                .run(&StopRequest::new("/r"));

            // Assert
            assert_eq!(outcome, Outcome::pass());
            assert_eq!(w.calls(), ["lint src/one.rs"]);
            let statuses = w.statuses.borrow();
            assert!(statuses.contains_key(Path::new("/r/a")));
            assert!(!statuses.contains_key(Path::new("/r/b")));
        }

        #[test]
        fn denied_changed_files_do_not_record_clean_status() {
            // Arrange
            let mut w = world();
            w.files = vec!["/r/src/a.rs".into()];
            record(
                &w.ports(),
                Path::new("/r"),
                Phase::Edit,
                &Verdict::Degraded("old".into()),
                None,
            );
            let allow = |dir: &Path| dir != Path::new("/r/src");

            // Act
            let outcome = CheckSession::new(w.ports(), 20)
                .with_dir_filter(&allow)
                .run(&StopRequest::new("/r"));

            // Assert
            assert_eq!(outcome, Outcome::pass());
            assert!(w.calls().is_empty());
            let status = &w.statuses.borrow()[Path::new("/r")];
            assert_eq!(status.phase, Phase::Edit);
            assert_eq!(status.standing, Standing::Degraded);
        }

        #[test]
        fn clean_session_preserves_old_status_when_request_root_is_denied() {
            // Arrange
            let mut w = world();
            w.files = vec![];
            record(
                &w.ports(),
                Path::new("/r"),
                Phase::Edit,
                &Verdict::Degraded("old".into()),
                None,
            );
            let allow = |dir: &Path| dir != Path::new("/r");

            // Act
            let outcome = CheckSession::new(w.ports(), 20)
                .with_dir_filter(&allow)
                .run(&StopRequest::new("/r"));

            // Assert
            assert_eq!(outcome, Outcome::pass());
            let status = &w.statuses.borrow()[Path::new("/r")];
            assert_eq!(status.phase, Phase::Edit);
            assert_eq!(status.standing, Standing::Degraded);
        }

        #[test]
        fn clean_session_preserves_old_status_when_project_root_is_denied() {
            // Arrange
            let mut w = world();
            w.files = vec![];
            record(
                &w.ports(),
                Path::new("/r"),
                Phase::Edit,
                &Verdict::Degraded("old".into()),
                None,
            );
            let allow = |dir: &Path| dir == Path::new("/r/sub");

            // Act
            let outcome = CheckSession::new(w.ports(), 20)
                .with_dir_filter(&allow)
                .run(&StopRequest::new("/r/sub"));

            // Assert
            assert_eq!(outcome, Outcome::pass());
            let status = &w.statuses.borrow()[Path::new("/r")];
            assert_eq!(status.phase, Phase::Edit);
            assert_eq!(status.standing, Standing::Degraded);
        }

        #[test]
        fn stop_clears_stale_nested_failures_without_touching_clean_or_unchecked_siblings() {
            // Arrange: workspace with sibling crates /r/a (changed), /r/b (stale fail),
            // /r/c (already passing edit), /r/d (never checked), /r/e (denied stale fail).
            let mut w = World::new("/r/Cargo.toml", vec![tool("lint", CheckKind::Lint)]);
            for sub in ["a", "b", "c", "d", "e"] {
                let dir = PathBuf::from(format!("/r/{sub}"));
                w.manifests
                    .push(Manifest::from_path(&dir.join("Cargo.toml")).unwrap());
                w.nested.push(dir);
            }
            w.files = vec!["/r/a/src/lib.rs".into()];
            record(
                &w.ports(),
                Path::new("/r/b"),
                Phase::Edit,
                &Verdict::Degraded("stale".into()),
                None,
            );
            record(
                &w.ports(),
                Path::new("/r/c"),
                Phase::Edit,
                &Verdict::Pass,
                None,
            );
            record(
                &w.ports(),
                Path::new("/r/e"),
                Phase::Edit,
                &Verdict::Degraded("denied".into()),
                None,
            );
            let allow = |dir: &Path| dir != Path::new("/r/e");

            // Act
            let outcome = CheckSession::new(w.ports(), 20)
                .with_dir_filter(&allow)
                .run(&StopRequest::new("/r"));

            // Assert
            assert_eq!(outcome, Outcome::pass());
            let statuses = w.statuses.borrow();
            assert_eq!(statuses[Path::new("/r/a")].standing, Standing::Pass);
            assert_eq!(statuses[Path::new("/r/b")].phase, Phase::Stop);
            assert_eq!(statuses[Path::new("/r/b")].standing, Standing::Pass);
            assert_eq!(statuses[Path::new("/r/c")].phase, Phase::Edit);
            assert!(!statuses.contains_key(Path::new("/r/d")));
            assert_eq!(statuses[Path::new("/r/e")].standing, Standing::Degraded);
            assert!(!statuses.contains_key(Path::new("/r")));
        }

        #[test]
        fn clean_subdir_denied_by_filter_does_not_record_pass_on_allowed_parent() {
            // Arrange
            let mut w = world();
            w.files = vec![];
            let allow = |dir: &Path| dir != Path::new("/r/sub");

            // Act
            let outcome = CheckSession::new(w.ports(), 20)
                .with_dir_filter(&allow)
                .run(&StopRequest::new("/r/sub"));

            // Assert
            assert_eq!(outcome, Outcome::pass());
            assert!(w.statuses.borrow().is_empty());
        }
    }

    #[test]
    fn stop_phase_omits_edit_only_targets() {
        use hookah_domain::toolchain::{Arg, CommandSpec, Tool};
        use std::time::Duration;

        let ty = Tool {
            name: "ty".into(),
            kind: CheckKind::Typecheck,
            command: CommandSpec::new(
                "ty",
                vec![Arg::Literal("check".into()), Arg::EditTargets],
                "/r",
                Duration::from_secs(60),
            ),
        };
        let mut w = World::new("/r/pyproject.toml", vec![ty]);
        w.files = vec!["/r/src/a.py".into()];
        let outcome = CheckSession::new(w.ports(), 20).run(&StopRequest::new("/r"));
        assert_eq!(outcome, Outcome::pass());
        assert_eq!(
            w.expanded_calls.borrow().as_slice(),
            [("ty".into(), vec!["check".into()])]
        );
    }

    #[test]
    fn stop_phase_runs_builtin_and_external_slop_with_baseline_filtering() {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;
        use hookah_domain::slop::{FileSlop, SlopMode};

        let mut w = World::new("/r/pyproject.toml", vec![tool("pyscn", CheckKind::Slop)]);
        w.files = vec!["/r/src/a.py".into()];
        w.slop_config.mode = SlopMode::Block;
        w.slop_project.files = vec![FileSlop {
            path: "src/a.py".into(),
            ..Default::default()
        }];
        let old = Finding::new(
            CheckKind::Slop,
            Severity::Error,
            Location::line("src/a.py", 3),
            "legacy has high complexity (21)",
        )
        .with_rule("pyscn/complexity");
        let fresh = Finding::new(
            CheckKind::Slop,
            Severity::Error,
            Location::line("src/a.py", 45),
            "dead code in dispatch: unreachable_after_return",
        )
        .with_rule("pyscn/dead-code");
        w.set_baseline(
            "s",
            BaselineState::Ready(Baseline::from_findings(std::slice::from_ref(&old))),
        );
        w.findings.insert("pyscn".into(), vec![old, fresh]);
        let request = StopRequest::new("/r").with_session(Some("s".into()));

        let detailed =
            CheckSession::new(w.ports(), 20).run_detailed(&request, &CheckPolicy::assist());

        assert_eq!(w.calls(), ["pyscn src/a.py"]);
        assert_eq!(detailed.checks[0].tool, "hookah-slop");
        assert_eq!(detailed.checks[0].status, CheckStatus::Pass);
        assert_eq!(detailed.checks[1].tool, "pyscn");
        assert_eq!(detailed.checks[1].status, CheckStatus::Fail);
        assert_eq!(detailed.checks[1].findings_count, 1);
        assert!(matches!(
            detailed.outcome.verdict,
            Verdict::Fail(r) if r.lines() == ["src/a.py:45: [slop] dead code in dispatch: unreachable_after_return [pyscn/dead-code]"]
        ));
    }

    #[test]
    fn stop_phase_external_slop_warn_mode_emits_advisory_without_failing() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.files = vec!["/r/src/a.rs".into()];
        w.slop_config.mode = SlopMode::Warn;
        w.findings.insert(
            "polyscan".into(),
            vec![
                Finding::new(
                    CheckKind::Slop,
                    Severity::Error,
                    Location::line("src/a.rs", 9),
                    "run has high complexity (24)",
                )
                .with_rule("polyscan/complexity"),
            ],
        );

        let detailed = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(detailed.outcome.verdict, Verdict::Pass);
        assert_eq!(detailed.checks[1].status, CheckStatus::Fail);
        assert_eq!(
            detailed.outcome.notices,
            [Notice::Advisory(
                "src/a.rs:9: [slop] run has high complexity (24) [polyscan/complexity]".into()
            )]
        );
    }

    #[test]
    fn stop_phase_external_slop_parse_error_records_error_and_degrades_in_assist_mode() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.files = vec!["/r/src/a.rs".into()];
        w.slop_config.mode = SlopMode::Block;
        w.parse_results.insert(
            "polyscan".into(),
            Err(crate::PortError::new(
                "polyscan analysis error (exit 2): bad config",
            )),
        );

        let detailed = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(detailed.checks[1].status, CheckStatus::Error);
        assert!(matches!(
            detailed.outcome.verdict,
            Verdict::Degraded(ref msg) if msg.contains("exit 2")
        ));
    }

    #[test]
    fn stop_phase_external_slop_timeout_records_timeout_and_degrades_in_assist_mode() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.files = vec!["/r/src/a.rs".into()];
        w.slop_config.mode = SlopMode::Block;
        w.timeouts.push("polyscan".into());

        let detailed = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(detailed.checks[1].status, CheckStatus::Timeout);
        assert!(matches!(
            detailed.outcome.verdict,
            Verdict::Degraded(ref msg) if msg.contains("timed out")
        ));
    }

    #[test]
    fn stop_phase_strict_policy_fails_closed_on_external_slop_error() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.files = vec!["/r/src/a.rs".into()];
        w.slop_config.mode = SlopMode::Warn;
        w.parse_results.insert(
            "polyscan".into(),
            Err(crate::PortError::new("polyscan analysis error (exit 2)")),
        );

        let detailed = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::strict());

        assert_eq!(detailed.checks[1].status, CheckStatus::Error);
        assert!(matches!(
            detailed.outcome.verdict,
            Verdict::Fail(ref report) if report.lines().iter().any(|line| line.contains(POLICY_RULE_ID))
        ));
    }

    #[test]
    fn stop_phase_strict_policy_fails_closed_on_external_slop_timeout() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.files = vec!["/r/src/a.rs".into()];
        w.slop_config.mode = SlopMode::Warn;
        w.timeouts.push("polyscan".into());

        let detailed = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::strict());

        assert_eq!(detailed.checks[1].status, CheckStatus::Timeout);
        assert!(matches!(
            detailed.outcome.verdict,
            Verdict::Fail(ref report) if report.lines().iter().any(|line| line.contains("timed out"))
        ));
    }

    #[test]
    fn stop_phase_strict_policy_escalates_warn_findings_and_honors_waivers() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.files = vec!["/r/src/a.rs".into()];
        w.slop_config.mode = SlopMode::Warn;
        let mut policy = CheckPolicy::strict();
        policy.finding_waivers.push(FindingWaiver {
            rule: Some("polyscan/complexity".into()),
            tool: None,
            path: Some("src/a.rs".into()),
            reason: Some("approved legacy hotspot".into()),
        });
        w.findings.insert(
            "polyscan".into(),
            vec![
                Finding::new(
                    CheckKind::Slop,
                    Severity::Error,
                    Location::line("src/a.rs", 9),
                    "waived complexity",
                )
                .with_rule("polyscan/complexity"),
                Finding::new(
                    CheckKind::Slop,
                    Severity::Warning,
                    Location::line("src/a.rs", 12),
                    "unwaived clone",
                )
                .with_rule("polyscan/clone"),
            ],
        );

        let detailed =
            CheckSession::new(w.ports(), 20).run_detailed(&StopRequest::new("/r"), &policy);

        assert_eq!(detailed.checks[1].status, CheckStatus::Fail);
        assert_eq!(detailed.checks[1].findings_count, 1);
        assert!(matches!(
            detailed.outcome.verdict,
            Verdict::Fail(ref report) if report.lines() == ["src/a.rs:12: [slop] warning: unwaived clone [polyscan/clone]"]
        ));
    }

    #[test]
    fn stop_phase_regular_check_record_counts_findings_after_changed_lines_filtering() {
        use hookah_domain::session::LineRange;

        let mut w = World::new("/r/package.json", vec![tool("eslint", CheckKind::Lint)]);
        w.files = vec!["/r/src/a.ts".into()];
        w.lines = ChangedLines::Ranges(vec![LineRange::new(1, 3).unwrap()]);
        w.findings.insert(
            "eslint".into(),
            vec![Finding::new(
                CheckKind::Lint,
                Severity::Warning,
                Location::line("src/a.ts", 50),
                "untouched warning",
            )],
        );

        let detailed = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(detailed.outcome.verdict, Verdict::Pass);
        assert_eq!(detailed.checks[0].tool, "eslint");
        assert_eq!(detailed.checks[0].status, CheckStatus::Pass);
        assert_eq!(detailed.checks[0].findings_count, 0);
    }

    #[test]
    fn stop_phase_preserves_new_project_level_external_slop_finding_without_baseline() {
        use hookah_domain::session::LineRange;

        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.files = vec!["/r/src/a.rs".into()];
        w.lines = ChangedLines::Ranges(vec![LineRange::new(1, 2).unwrap()]);
        w.slop_config.mode = SlopMode::Block;
        w.findings.insert(
            "polyscan".into(),
            vec![
                Finding::new(
                    CheckKind::Slop,
                    Severity::Warning,
                    Location::file("."),
                    "polyscan reported quality issues (health score 62/100)",
                )
                .with_rule("polyscan/check"),
            ],
        );

        let detailed = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(detailed.checks[1].status, CheckStatus::Fail);
        assert_eq!(detailed.checks[1].findings_count, 1);
        assert!(matches!(detailed.outcome.verdict, Verdict::Fail(_)));
    }

    #[test]
    fn stop_phase_suppresses_preexisting_project_level_external_slop_finding_in_baseline() {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;

        let mut w = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        w.files = vec!["/r/src/a.rs".into()];
        w.slop_config.mode = SlopMode::Block;
        let existing = Finding::new(
            CheckKind::Slop,
            Severity::Warning,
            Location::file("."),
            "polyscan reported quality issues (health score 62/100)",
        )
        .with_rule("polyscan/check");
        w.set_baseline(
            "s",
            BaselineState::Ready(Baseline::from_findings(std::slice::from_ref(&existing))),
        );
        w.findings.insert("polyscan".into(), vec![existing]);
        let request = StopRequest::new("/r").with_session(Some("s".into()));

        let detailed =
            CheckSession::new(w.ports(), 20).run_detailed(&request, &CheckPolicy::assist());

        assert_eq!(detailed.checks[1].status, CheckStatus::Pass);
        assert_eq!(detailed.checks[1].findings_count, 0);
        assert_eq!(detailed.outcome.verdict, Verdict::Pass);
    }

    #[test]
    fn stop_phase_strict_policy_waiver_suppresses_native_slop_regression() {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;
        use hookah_domain::slop::{AnalysisState, FileSlop, ProjectSlop, snapshot_from_project};

        let mut w = world();
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![FileSlop {
            path: "src/a.rs".into(),
            sloc: 500,
            state: AnalysisState::Complete,
            ..FileSlop::default()
        }];
        let before =
            snapshot_from_project(&ProjectSlop::default(), &Default::default(), &w.slop_config);
        w.set_baseline(
            "s",
            BaselineState::Ready(Baseline::default().with_slop(before)),
        );
        let request = StopRequest::new("/r").with_session(Some("s".into()));
        let mut policy = CheckPolicy::strict();
        policy.finding_waivers.push(FindingWaiver::rule("slop/*"));

        let detailed = CheckSession::new(w.ports(), 20).run_detailed(&request, &policy);

        assert_eq!(detailed.outcome.verdict, Verdict::Pass);
        assert!(detailed.outcome.notices.is_empty());
        assert_eq!(detailed.checks[0].tool, "hookah-slop");
        assert_eq!(detailed.checks[0].status, CheckStatus::Pass);
        assert_eq!(detailed.checks[0].findings_count, 0);
    }

    fn fail_rules(verdict: &Verdict) -> Vec<(CheckKind, Option<String>)> {
        match verdict {
            Verdict::Fail(report) => report
                .findings()
                .iter()
                .map(|f| (f.kind, f.rule.clone()))
                .collect(),
            other => panic!("expected Fail verdict, got {other:?}"),
        }
    }

    fn budget_skip_world() -> World {
        let mut w = world();
        w.selection = TestSelection::Targets(vec!["a".into(), "b".into(), "c".into()]);
        w
    }

    #[test]
    fn detailed_stop_records_budget_skip_timeout_and_error() {
        let mut w = World::new(
            "/r/Cargo.toml",
            vec![
                tool("lint", CheckKind::Lint),
                tool("types", CheckKind::Typecheck),
                tool("test", CheckKind::Test),
            ],
        );
        w.files = vec!["/r/src/a.rs".into()];
        w.timeouts = vec!["lint".into()];
        w.run_fails = vec!["types".into()];
        w.selection = TestSelection::Targets(vec!["t1".into(), "t2".into(), "t3".into()]);

        let run = CheckSession::new(w.ports(), 20)
            .with_budgets(Budgets::new(1, 3, 150))
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        let statuses: Vec<(CheckKind, CheckStatus)> =
            run.checks.iter().map(|c| (c.kind, c.status)).collect();
        assert_eq!(
            statuses,
            vec![
                (CheckKind::Test, CheckStatus::Skipped),
                (CheckKind::Lint, CheckStatus::Timeout),
                (CheckKind::Typecheck, CheckStatus::Error),
            ]
        );
        assert_eq!(
            run.outcome.verdict,
            Verdict::Degraded("lint timed out after 5s; types: not found".into())
        );
    }

    #[test]
    fn detailed_stop_records_budget_zero_skip_reason() {
        let w = budget_skip_world();

        let run = CheckSession::new(w.ports(), 20)
            .with_budgets(Budgets::new(0, 3, 150))
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        let test_rec = run
            .checks
            .iter()
            .find(|c| c.kind == CheckKind::Test)
            .unwrap();
        assert_eq!(test_rec.status, CheckStatus::Skipped);
        assert_eq!(test_rec.reason.as_deref(), Some("disabled by budget=0"));
    }

    #[test]
    fn strict_stop_fails_closed_on_budget_skip() {
        let w = budget_skip_world();

        let run = CheckSession::new(w.ports(), 20)
            .with_budgets(Budgets::new(1, 3, 150))
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::strict());

        let rules = fail_rules(&run.outcome.verdict);
        assert_eq!(rules, vec![(CheckKind::Test, Some(POLICY_RULE_ID.into()))]);
    }

    #[test]
    fn strict_stop_waives_budget_skip() {
        use hookah_domain::light::PolicyWaiver;

        let w = budget_skip_world();
        let mut policy = CheckPolicy::strict();
        policy.waivers.push(PolicyWaiver {
            check: CheckKind::Test,
            reason: "full suite runs in CI".into(),
        });

        let run = CheckSession::new(w.ports(), 20)
            .with_budgets(Budgets::new(1, 3, 150))
            .run_detailed(&StopRequest::new("/r"), &policy);

        let test_rec = run
            .checks
            .iter()
            .find(|c| c.kind == CheckKind::Test)
            .unwrap();
        assert_eq!(run.outcome.verdict, Verdict::Pass);
        assert_eq!(test_rec.status, CheckStatus::Skipped);
        assert!(test_rec.waived);
    }

    #[test]
    fn strict_stop_enforces_required_checks_when_no_related_tests_exist() {
        let w = world();
        let mut policy = CheckPolicy::strict();
        policy.required_checks = vec![CheckKind::Test];

        let run = CheckSession::new(w.ports(), 20).run_detailed(&StopRequest::new("/r"), &policy);

        let rules = fail_rules(&run.outcome.verdict);
        let test_rec = run
            .checks
            .iter()
            .find(|c| c.kind == CheckKind::Test)
            .unwrap();
        assert_eq!(rules, vec![(CheckKind::Test, Some(POLICY_RULE_ID.into()))]);
        assert_eq!(test_rec.status, CheckStatus::Skipped);
        assert!(!test_rec.waived);
    }

    #[test]
    fn run_detailed_with_policy_resolves_distinct_policy_per_project() {
        use hookah_domain::light::PolicyWaiver;
        use hookah_domain::project::Manifest;

        let mut w = World::new("/r/a/Cargo.toml", vec![tool("lint", CheckKind::Lint)]);
        w.manifests
            .push(Manifest::from_path(Path::new("/r/b/Cargo.toml")).unwrap());
        w.files = vec!["/r/a/src/lib.rs".into(), "/r/b/src/lib.rs".into()];
        let mut strict_b = CheckPolicy::strict();
        strict_b.required_checks = vec![CheckKind::Lint, CheckKind::Mutation];
        strict_b.waivers.push(PolicyWaiver {
            check: CheckKind::Test,
            reason: "waived in b".into(),
        });
        let policies = std::collections::BTreeMap::from([
            (PathBuf::from("/r/a"), CheckPolicy::assist()),
            (PathBuf::from("/r/b"), strict_b),
        ]);
        let policy_for = |dir: &Path| policies.get(dir).cloned().unwrap_or_default();

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed_with_policy(&StopRequest::new("/r"), &policy_for);

        let rules = fail_rules(&run.outcome.verdict);
        let missing = run
            .checks
            .iter()
            .find(|c| c.kind == CheckKind::Mutation)
            .unwrap();
        assert_eq!(run.policy.mode, PolicyMode::Strict);
        assert_eq!(
            run.policy.required_checks,
            vec![CheckKind::Lint, CheckKind::Mutation]
        );
        assert_eq!(run.policy.waivers.len(), 1);
        assert_eq!(
            rules,
            vec![(CheckKind::Mutation, Some(POLICY_RULE_ID.into()))]
        );
        assert_eq!(missing.project, PathBuf::from("b"));
    }

    #[test]
    fn run_detailed_with_policy_uses_root_policy_when_no_files_changed() {
        let mut w = world();
        w.files = Vec::new();
        let policy_for = |_: &Path| CheckPolicy::strict();

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed_with_policy(&StopRequest::new("/r"), &policy_for);

        assert_eq!(run.outcome, Outcome::pass());
        assert_eq!(run.policy, CheckPolicy::strict());
        assert!(run.scope.is_empty());
    }

    #[test]
    fn discover_scopes_includes_manifestless_supported_source_dirs() {
        let mut w = world();
        w.files = vec![
            "/elsewhere/sub/orphan.rs".into(),
            "/elsewhere/notes.md".into(),
        ];

        let scopes = CheckSession::new(w.ports(), 20).discover_scopes(Path::new("/elsewhere"));

        assert_eq!(scopes, [PathBuf::from("/elsewhere/sub")]);
    }

    #[test]
    fn manifestless_supported_source_passes_in_assist_stop() {
        let mut w = world();
        w.files = vec!["/elsewhere/orphan.rs".into()];

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/elsewhere"), &CheckPolicy::assist());

        assert_eq!(run.outcome, Outcome::pass());
        assert!(run.checks.is_empty());
        assert!(run.scope.is_empty());
    }

    #[test]
    fn manifestless_supported_source_fails_closed_in_strict_stop() {
        let mut w = world();
        w.files = vec!["/elsewhere/orphan.rs".into()];

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/elsewhere"), &CheckPolicy::strict());

        let rules = fail_rules(&run.outcome.verdict);
        assert_eq!(rules, vec![(CheckKind::Lint, Some(POLICY_RULE_ID.into()))]);
        assert_eq!(run.scope, vec![PathBuf::from("orphan.rs")]);
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].tool, "project");
        assert_eq!(run.checks[0].status, CheckStatus::Skipped);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("no project manifest found")
        );
    }

    #[test]
    fn manifestless_supported_source_enforces_required_checks_in_strict_stop() {
        let mut w = world();
        w.files = vec!["/elsewhere/orphan.rs".into()];
        let mut policy = CheckPolicy::strict();
        policy.required_checks = vec![CheckKind::Lint];

        let run =
            CheckSession::new(w.ports(), 20).run_detailed(&StopRequest::new("/elsewhere"), &policy);

        let rules = fail_rules(&run.outcome.verdict);
        assert_eq!(rules, vec![(CheckKind::Lint, Some(POLICY_RULE_ID.into()))]);
        assert_eq!(run.scope, vec![PathBuf::from("orphan.rs")]);
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].kind, CheckKind::Lint);
        assert_eq!(run.checks[0].status, CheckStatus::Skipped);
    }

    #[test]
    fn manifestless_unsupported_file_passes_in_strict_stop() {
        let mut w = world();
        w.files = vec!["/elsewhere/notes.md".into()];

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/elsewhere"), &CheckPolicy::strict());

        assert_eq!(run.outcome, Outcome::pass());
        assert!(run.checks.is_empty());
        assert!(run.scope.is_empty());
    }

    #[test]
    fn manifestless_supported_source_denied_by_dir_filter_passes_in_strict_stop() {
        let mut w = world();
        w.files = vec!["/elsewhere/orphan.rs".into()];
        let allow = |dir: &Path| dir != Path::new("/elsewhere");

        let run = CheckSession::new(w.ports(), 20)
            .with_dir_filter(&allow)
            .run_detailed(&StopRequest::new("/elsewhere"), &CheckPolicy::strict());

        assert_eq!(run.outcome, Outcome::pass());
        assert!(run.checks.is_empty());
    }

    #[test]
    fn manifestless_strict_failure_preserves_stale_nested_status() {
        use hookah_domain::project::Manifest;
        use hookah_domain::status::Standing;

        let mut w = world();
        w.manifests
            .push(Manifest::from_path(Path::new("/elsewhere/sub/Cargo.toml")).unwrap());
        w.nested.push(PathBuf::from("/elsewhere/sub"));
        w.files = vec!["/elsewhere/orphan.rs".into()];
        record(
            &w.ports(),
            Path::new("/elsewhere/sub"),
            Phase::Edit,
            &Verdict::Degraded("stale".into()),
            None,
        );

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/elsewhere"), &CheckPolicy::strict());

        let rules = fail_rules(&run.outcome.verdict);
        let status = &w.statuses.borrow()[Path::new("/elsewhere/sub")];
        assert_eq!(rules, vec![(CheckKind::Lint, Some(POLICY_RULE_ID.into()))]);
        assert_eq!(status.standing, Standing::Degraded);
    }

    #[test]
    fn run_detailed_with_policy_does_not_leak_strict_root_policy_into_assist_project() {
        let mut w = World::new("/r/a/Cargo.toml", vec![tool("lint", CheckKind::Lint)]);
        w.files = vec!["/r/a/src/lib.rs".into()];
        let policies = std::collections::BTreeMap::from([
            (PathBuf::from("/r"), CheckPolicy::strict()),
            (PathBuf::from("/r/a"), CheckPolicy::assist()),
        ]);
        let policy_for = |dir: &Path| policies.get(dir).cloned().unwrap_or_default();

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed_with_policy(&StopRequest::new("/r"), &policy_for);

        assert_eq!(run.outcome, Outcome::pass());
        assert_eq!(run.policy, CheckPolicy::assist());
    }

    #[test]
    fn stop_phase_records_locate_error_and_degrades_in_assist_mode() {
        let mut w = world();
        w.locate_fails = true;
        w.files = vec!["/r/src/a.rs".into()];

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(
            run.outcome.verdict,
            Verdict::Degraded("locating project: walk failed".into())
        );
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].tool, "locate");
        assert_eq!(run.checks[0].status, CheckStatus::Error);
    }

    #[test]
    fn stop_phase_locate_error_fails_closed_under_strict_root_policy() {
        let mut w = world();
        w.locate_fails = true;
        w.files = vec!["/r/src/a.rs".into()];

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::strict());

        let rules = fail_rules(&run.outcome.verdict);
        assert_eq!(rules, vec![(CheckKind::Lint, Some(POLICY_RULE_ID.into()))]);
        assert_eq!(run.policy, CheckPolicy::strict());
        assert_eq!(run.checks[0].tool, "locate");
        assert_eq!(run.checks[0].status, CheckStatus::Error);
    }

    #[test]
    fn stop_phase_ignores_missing_external_slop_tool_when_slop_is_off() {
        let mut w = World::new("/r/pyproject.toml", vec![]);
        w.files = vec!["/r/src/a.py".into()];
        w.slop_config.mode = SlopMode::Off;
        w.slop_config.external.enabled = true;
        w.toolchain = w.toolchain.clone().with_missing(vec![MissingTool::new(
            "pyscn",
            CheckKind::Slop,
            "pip install pyscn",
        )]);

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(run.outcome, Outcome::pass());
        assert!(run.checks.is_empty());
    }

    #[test]
    fn stop_phase_ignores_missing_external_slop_tool_when_external_slop_is_disabled() {
        let mut w = World::new("/r/pyproject.toml", vec![]);
        w.files = vec!["/r/src/a.py".into()];
        w.slop_config.mode = SlopMode::Warn;
        w.slop_config.external.enabled = false;
        w.toolchain = w.toolchain.clone().with_missing(vec![MissingTool::new(
            "pyscn",
            CheckKind::Slop,
            "pip install pyscn",
        )]);

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(run.outcome.verdict, Verdict::Pass);
        assert!(run.outcome.notices.is_empty());
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].tool, "hookah-slop");
    }

    #[test]
    fn stop_phase_reports_missing_external_slop_tool_when_enabled() {
        let mut w = World::new("/r/pyproject.toml", vec![]);
        w.files = vec!["/r/src/a.py".into()];
        w.slop_config.mode = SlopMode::Warn;
        w.slop_config.external.enabled = true;
        let missing = MissingTool::new("pyscn", CheckKind::Slop, "pip install pyscn");
        w.toolchain = w.toolchain.clone().with_missing(vec![missing.clone()]);

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(run.outcome.verdict, Verdict::Pass);
        assert_eq!(run.outcome.notices, [Notice::MissingTool(missing)]);
        assert_eq!(run.checks[0].tool, "pyscn");
        assert_eq!(run.checks[0].status, CheckStatus::Skipped);
    }

    #[test]
    fn run_detailed_with_policy_merges_and_deduplicates_finding_waivers() {
        use hookah_domain::project::Manifest;

        let mut w = World::new("/r/a/Cargo.toml", vec![tool("lint", CheckKind::Lint)]);
        w.manifests
            .push(Manifest::from_path(Path::new("/r/b/Cargo.toml")).unwrap());
        w.files = vec!["/r/a/src/lib.rs".into(), "/r/b/src/lib.rs".into()];
        let shared = FindingWaiver::rule("slop/*");
        let b_only = FindingWaiver::rule("polyscan/complexity");
        let mut policy_a = CheckPolicy::assist();
        policy_a.finding_waivers.push(shared.clone());
        let mut policy_b = CheckPolicy::assist();
        policy_b.finding_waivers.push(shared.clone());
        policy_b.finding_waivers.push(b_only.clone());
        let policies = std::collections::BTreeMap::from([
            (PathBuf::from("/r/a"), policy_a),
            (PathBuf::from("/r/b"), policy_b),
        ]);
        let policy_for = |dir: &Path| policies.get(dir).cloned().unwrap_or_default();

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed_with_policy(&StopRequest::new("/r"), &policy_for);

        assert_eq!(run.policy.finding_waivers, vec![shared, b_only]);
    }

    #[test]
    fn stop_phase_records_failed_builtin_slop_check_for_finding_without_regression() {
        use hookah_domain::slop::FileSlop;

        let mut w = world();
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![FileSlop {
            path: "src/a.rs".into(),
            findings: vec![finding(
                CheckKind::Slop,
                Severity::Warning,
                "src/a.rs",
                2,
                "sloppy",
            )],
            ..Default::default()
        }];

        let detailed = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(detailed.checks[0].tool, "hookah-slop");
        assert_eq!(detailed.checks[0].status, CheckStatus::Fail);
        assert_eq!(detailed.checks[0].findings_count, 1);
    }

    #[test]
    fn stop_phase_records_verified_slop_regressions_in_warn_mode() {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;
        use hookah_domain::slop::{AnalysisState, FileSlop, ProjectSlop, snapshot_from_project};

        let mut w = world();
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![FileSlop {
            path: "src/a.rs".into(),
            sloc: 500,
            state: AnalysisState::Complete,
            ..FileSlop::default()
        }];
        let before =
            snapshot_from_project(&ProjectSlop::default(), &Default::default(), &w.slop_config);
        w.set_baseline(
            "s",
            BaselineState::Ready(Baseline::default().with_slop(before)),
        );
        let request = StopRequest::new("/r").with_session(Some("s".into()));
        let detailed =
            CheckSession::new(w.ports(), 20).run_detailed(&request, &CheckPolicy::assist());

        assert_eq!(detailed.outcome.verdict, Verdict::Pass);
        assert_eq!(detailed.checks[0].tool, "hookah-slop");
        assert_eq!(detailed.checks[0].status, CheckStatus::Fail);
        assert_eq!(detailed.checks[0].findings_count, 1);
    }

    #[test]
    fn strict_stop_preserves_always_in_phase_invalid_test_config_note_when_selection_is_empty() {
        use hookah_domain::toolchain::{MissingTool, ToolNote, Toolchain};

        let mut invalid = world();
        invalid.files = vec!["/r/src/a.rs".into()];
        invalid.selection = TestSelection::None;
        invalid.toolchain = Toolchain::new(vec![]).with_notes(vec![
            ToolNote::skipped_tool(
                CheckKind::Test,
                "ctest",
                "ctest skipped: no valid [[cpp.test]] mappings remain after validation",
            )
            .always_in_phase(),
        ]);

        let strict_default = CheckSession::new(invalid.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::strict());
        assert!(matches!(strict_default.outcome.verdict, Verdict::Fail(_)));
        assert!(strict_default.checks.iter().any(|c| {
            c.kind == CheckKind::Test
                && c.tool == "ctest"
                && c.status == CheckStatus::Skipped
                && c.reason
                    .as_deref()
                    .is_some_and(|r| r.contains("no valid [[cpp.test]] mappings"))
        }));

        // Unrelated edit on a valid project with a missing test tool stays silent when no tests are selected.
        let mut unrelated = world();
        unrelated.files = vec!["/r/src/a.rs".into()];
        unrelated.selection = TestSelection::None;
        unrelated.toolchain = Toolchain::new(vec![]).with_missing(vec![MissingTool::new(
            "ctest",
            CheckKind::Test,
            "install ctest",
        )]);
        let clean = CheckSession::new(unrelated.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::strict());
        assert_eq!(clean.outcome.verdict, Verdict::Pass);
        assert!(clean.checks.is_empty());
    }
}
