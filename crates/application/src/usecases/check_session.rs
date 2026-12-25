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

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::light::{Admission, Budgets};
use hookah_domain::path::display_path;
use hookah_domain::project::{Project, locate_project};
use hookah_domain::session::{ChangeSet, ChangedLines, FileRole, Phase, TestRun, mutation_applies};
use hookah_domain::slop::{
    SlopConfig, SlopMode, clone_findings, hotspot_findings, is_hotspot_rule, regression_notice,
    score_project,
};
use hookah_domain::toolchain::{CheckKind, MutationSelection, TestSelection};
use hookah_domain::verdict::{CheckRecord, Notice, ReportingFilter, Verdict};

use super::baseline::{lookup, probe};
use super::request::{CheckRun, ExternalSlopContext, Outcome, RunLog, StopRequest};
use super::status::{project_roots, record};
use crate::ports::Ports;

struct LocatedChanges {
    located: Vec<(hookah_domain::project::Project, std::path::PathBuf)>,
    errors: Vec<String>,
}

struct PreparedProject {
    filter: ReportingFilter,
    static_targets: Vec<String>,
    touched: BTreeSet<PathBuf>,
    tests: Vec<PathBuf>,
    sources: Vec<PathBuf>,
    line_counts: Vec<(PathBuf, Option<usize>)>,
}

struct StopTargets<'a> {
    static_targets: &'a [String],
    test_targets: &'a [String],
    mutant_targets: &'a [String],
    mutation_skip: Option<&'a hookah_domain::light::Skip>,
}

impl<'a> StopTargets<'a> {
    fn for_kind(&self, kind: CheckKind) -> &'a [String] {
        match kind {
            CheckKind::Test => self.test_targets,
            CheckKind::Mutation => self.mutant_targets,
            _ => self.static_targets,
        }
    }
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
    pub fn discover_scopes(&self, root: &Path) -> Vec<std::path::PathBuf> {
        let Ok(found) = self.collect_changed_files(root) else {
            return vec![root.to_path_buf()];
        };
        let mut scopes = Vec::new();
        for (project, file) in found.located {
            let dir = file.parent().unwrap_or(&project.root).to_path_buf();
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
        let mut errors = Vec::new();
        for file in files {
            match self.ports.locator.manifests_above(&file) {
                Err(e) => errors.push(format!("locating project: {e}")),
                Ok(manifests) => {
                    if let Some(p) = locate_project(&file, &manifests)
                        && p.ecosystem.can_check(&file)
                    {
                        located.push((p, file));
                    }
                }
            }
        }
        Ok(LocatedChanges { located, errors })
    }

    /// Runs the stop phase. Never panics and never fails on a port error.
    pub fn run(&self, request: &StopRequest) -> Outcome {
        self.run_detailed(request).outcome
    }

    /// Runs the stop phase and returns per-check records alongside the verdict.
    pub fn run_detailed(&self, request: &StopRequest) -> CheckRun {
        let found = match self.collect_changed_files(&request.root) {
            Ok(found) => found,
            Err(_) if !self.allows(&request.root) => return CheckRun::pass(),
            Err(e) => return CheckRun::degraded(format!("reading changes: {e}")),
        };
        let mut total = RunLog::default();
        for err in found.errors {
            total.fail(err);
        }
        let mut set = ChangeSet::new();
        for (p, file) in &found.located {
            if self.allows(file.parent().unwrap_or(&p.root)) {
                set.add(p, file);
            }
        }

        for group in set.groups() {
            self.run_project(group, request, &mut total);
        }
        self.record_clean(&request.root, &found.located);
        total.finish_detailed(self.report_limit)
    }

    fn run_project(
        &self,
        group: &hookah_domain::session::ProjectChanges,
        request: &StopRequest,
        total: &mut RunLog,
    ) {
        let project = &group.project;
        let toolchain = match self.ports.detector.detect(project) {
            Ok(t) => t,
            Err(e) => {
                total.fail(format!("detecting toolchain: {e}"));
                return;
            }
        };
        let mut log = RunLog::default();
        let prep = self.prepare_project(project, &group.files, request.session.as_deref());
        let test_targets = self.select_test_targets(project, &group.files, &mut log);
        let (mutation, mutant_targets, mutation_skip) =
            self.select_mutation_targets(project, &toolchain, &prep);
        let slop_config = self.ports.slop.config_for(project);
        log.report_missing(&toolchain, |k| match k {
            CheckKind::Format => false,
            CheckKind::Test => !test_targets.is_empty(),
            CheckKind::Mutation => mutation,
            CheckKind::Slop => {
                slop_config.mode != SlopMode::Off && slop_config.external.runs_in(Phase::Stop)
            }
            _ => true,
        });
        let targets = StopTargets {
            static_targets: &prep.static_targets,
            test_targets: &test_targets,
            mutant_targets: &mutant_targets,
            mutation_skip: mutation_skip.as_ref(),
        };
        self.run_stop_tools(project, &toolchain, &targets, &mut log);
        log.filter(&prep.filter, &project.root, &request.display_root);
        let slop_index = self.check_slop(
            project,
            &slop_config,
            &prep.touched,
            &prep.filter,
            &request.display_root,
            &mut log,
        );
        if slop_config.mode != SlopMode::Off {
            let ctx = ExternalSlopContext {
                ports: &self.ports,
                project,
                phase: Phase::Stop,
                targets: &prep.static_targets,
                filter: &prep.filter,
                mode: slop_config.mode,
                display_root: &request.display_root,
                limit: self.report_limit,
            };
            log.run_external_slop_tools(&ctx, &toolchain, &slop_config.external);
        }
        let project_outcome = log.clone().finish(self.report_limit);
        record(
            &self.ports,
            &project.root,
            Phase::Stop,
            &project_outcome.verdict,
            slop_index,
        );
        total.absorb(log);
    }

    fn prepare_project(
        &self,
        project: &Project,
        files: &BTreeSet<PathBuf>,
        session: Option<&str>,
    ) -> PreparedProject {
        let mut filter = ReportingFilter::new();
        if let Some(baseline) = lookup(&self.ports, project, session, false) {
            filter = filter.with_baseline(baseline);
        }
        let mut prep = PreparedProject {
            filter,
            static_targets: Vec::new(),
            touched: BTreeSet::new(),
            tests: Vec::new(),
            sources: Vec::new(),
            line_counts: Vec::new(),
        };
        for file in files {
            let Ok(rel) = project.relative(file) else {
                continue;
            };
            prep.static_targets.push(rel.to_string_lossy().into_owned());
            let lines = self.ports.changes.changed_lines(&project.root, file).ok();
            let fallback = ChangedLines::All;
            let role =
                self.ports
                    .detector
                    .classify(project, file, lines.as_ref().unwrap_or(&fallback));
            match role {
                FileRole::Test => prep.tests.push(file.clone()),
                FileRole::Source => prep.sources.push(file.clone()),
            }
            prep.line_counts
                .push((file.clone(), lines.as_ref().and_then(ChangedLines::count)));
            if let Some(lines) = lines {
                prep.filter.track(&rel, lines);
            }
            prep.touched.insert(rel);
        }
        prep
    }

    fn select_test_targets(
        &self,
        project: &Project,
        files: &BTreeSet<PathBuf>,
        log: &mut RunLog,
    ) -> Vec<String> {
        let changed: Vec<_> = files.iter().cloned().collect();
        match self.ports.detector.select_tests(project, &changed) {
            Ok(TestSelection::Targets(t)) => match self.budgets.admit_tests(t.len()) {
                Admission::Run => t,
                Admission::Off => vec![],
                Admission::Skip(skip) => {
                    log.skipped(&skip);
                    vec![]
                }
            },
            Ok(TestSelection::None) => vec![],
            Err(e) => {
                log.fail(format!("selecting tests: {e}"));
                vec![]
            }
        }
    }

    fn select_mutation_targets(
        &self,
        project: &Project,
        toolchain: &hookah_domain::toolchain::Toolchain,
        prep: &PreparedProject,
    ) -> (bool, Vec<String>, Option<hookah_domain::light::Skip>) {
        let mutation = mutation_applies(
            std::iter::repeat_n(FileRole::Test, prep.tests.len())
                .chain(std::iter::repeat_n(FileRole::Source, prep.sources.len())),
        );
        let mut targets = if mutation {
            match self
                .ports
                .detector
                .select_mutants(project, &prep.tests, &prep.sources)
            {
                MutationSelection::Targets(t) => t,
                MutationSelection::None => vec![],
            }
        } else {
            vec![]
        };
        let mut skip_notice = None;
        if !targets.is_empty() && toolchain.of_kind(CheckKind::Mutation).next().is_some() {
            let lines = self.changed_line_total(&prep.line_counts);
            match self.budgets.admit_mutation(prep.line_counts.len(), lines) {
                Admission::Run => {}
                Admission::Off => targets.clear(),
                Admission::Skip(skip) => {
                    targets.clear();
                    skip_notice = Some(skip);
                }
            }
        }
        (mutation, targets, skip_notice)
    }

    fn run_stop_tools(
        &self,
        project: &Project,
        toolchain: &hookah_domain::toolchain::Toolchain,
        targets: &StopTargets<'_>,
        log: &mut RunLog,
    ) {
        let mut test_run = TestRun::NotRun;
        for &kind in Phase::Stop.check_kinds() {
            if kind == CheckKind::Mutation {
                if !test_run.allows_mutation() {
                    continue;
                }
                if let Some(skip) = targets.mutation_skip {
                    log.skipped(skip);
                    continue;
                }
            }
            let kind_targets = targets.for_kind(kind);
            if kind_targets.is_empty() {
                continue;
            }
            let (found_before, failed_before) = (log.findings.len(), log.failure_count());
            let mut ran = false;
            for tool in toolchain.of_kind(kind) {
                ran = true;
                log.run_tool(&self.ports, project, Phase::Stop, tool, kind_targets);
            }
            if kind == CheckKind::Test {
                let errors = log.findings[found_before..]
                    .iter()
                    .any(|f| f.kind == CheckKind::Test && f.severity == Severity::Error);
                test_run = TestRun::observe(ran, errors, log.failure_count() > failed_before);
            }
        }
    }

    fn check_slop(
        &self,
        project: &Project,
        config: &SlopConfig,
        touched: &BTreeSet<PathBuf>,
        filter: &ReportingFilter,
        display_root: &Path,
        log: &mut RunLog,
    ) -> Option<u8> {
        if config.mode == SlopMode::Off {
            return None;
        }
        let project_slop = match self.ports.slop.analyze_project(project, config) {
            Ok(project_slop) => project_slop,
            Err(e) => {
                let detail = format!("slop: {e}");
                log.checks.push(CheckRecord::error(
                    "hookah-slop",
                    CheckKind::Slop,
                    detail.clone(),
                ));
                log.fail(detail);
                return None;
            }
        };
        let score = score_project(&project_slop, &config.thresholds);
        let snapshot = filter.slop_snapshot();
        let mut discrete = Vec::new();
        let mut hotspots = Vec::new();
        for file_slop in project_slop
            .files
            .into_iter()
            .filter(|file| touched.contains(&file.path))
        {
            if config.rules.complexity {
                hotspots.extend(hotspot_findings(&file_slop, &config.thresholds, snapshot));
            }
            discrete.extend(file_slop.findings.into_iter().filter(|f| {
                !is_hotspot_rule(f.rule.as_deref()) && f.rule.as_deref() != Some("slop/duplication")
            }));
        }
        if config.rules.duplication {
            discrete.extend(clone_findings(
                &project_slop.production_clones,
                Some(touched),
            ));
        }
        if snapshot.is_none() {
            hotspots.retain(|f| filter.keeps(f));
        }
        let mut findings = filter.apply(discrete);
        findings.extend(hotspots);
        let regression =
            snapshot.and_then(|before| regression_notice(before, &score, &config.thresholds));
        let count = findings.len() + usize::from(regression.is_some());
        let record = if count == 0 {
            CheckRecord::pass("hookah-slop", CheckKind::Slop)
        } else {
            CheckRecord::fail("hookah-slop", CheckKind::Slop, count)
        };
        log.checks.push(record);
        log.report_slop(
            config.mode,
            findings,
            &project.root,
            display_root,
            self.report_limit,
        );
        if let Some(message) = regression {
            report_regression(config.mode, message, &project.root, display_root, log);
        }
        Some(score.index)
    }

    /// The changed lines over all files; a new file counts as long as the file is.
    fn changed_line_total(&self, counts: &[(std::path::PathBuf, Option<usize>)]) -> usize {
        counts
            .iter()
            .map(|(file, count)| {
                count.unwrap_or_else(|| self.ports.changes.line_count(file).unwrap_or(0))
            })
            .sum()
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

fn report_regression(
    mode: SlopMode,
    message: String,
    project_root: &Path,
    display_root: &Path,
    log: &mut RunLog,
) {
    match mode {
        SlopMode::Off => {}
        SlopMode::Warn => log.notices.push(Notice::Advisory(message)),
        SlopMode::Block => log.findings.push(
            Finding::new(
                CheckKind::Slop,
                Severity::Warning,
                Location::file(display_path(project_root, display_root)),
                message,
            )
            .with_rule("slop/regression"),
        ),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::Path;

    use hookah_domain::finding::{Finding, Location, Severity};
    use hookah_domain::toolchain::MissingTool;
    use hookah_domain::verdict::{Notice, Verdict};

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
        assert_eq!(w.statuses.borrow()[Path::new("/r")].slop_index, Some(0));

        w.slop_config.mode = SlopMode::Block;
        assert!(
            matches!(run(&w).verdict, Verdict::Fail(r) if r.lines() == ["src/a.rs:2: [slop] warning: sloppy"])
        );

        w.slop_fails = true;
        assert_eq!(run(&w), Outcome::degraded("slop: analysis failed"));
        assert_eq!(w.statuses.borrow()[Path::new("/r")].slop_index, None);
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
        assert_eq!(
            run(&w),
            Outcome::pass(),
            "legacy fallback uses changed lines"
        );

        let snapshot = snapshot_from_project(&w.slop_project, &w.slop_config.thresholds);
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
        assert_eq!(run(&w), Outcome::pass());
        w.lines = ChangedLines::All;
        let outcome = run(&w);
        assert_eq!(outcome.verdict, Verdict::Pass);
        assert!(matches!(&outcome.notices[..], [Notice::Advisory(message)]
            if message.starts_with("src/a.rs:4:") && message.contains("120 duplicated tokens")));

        let known = clone_findings(&w.slop_project.production_clones, None);
        w.set_baseline("s", BaselineState::Ready(Baseline::from_findings(&known)));
        let request = StopRequest::new("/r").with_session(Some("s".into()));
        assert_eq!(
            CheckSession::new(w.ports(), 20).run(&request),
            Outcome::pass()
        );
    }

    #[test]
    fn slop_stop_reports_project_index_regression_in_both_active_modes() {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;
        use hookah_domain::slop::{FileSlop, SlopMode, SlopSnapshot, score_project};

        let mut w = world();
        w.slop_config.rules.complexity = false;
        w.slop_project.files = vec![FileSlop {
            path: "src/a.rs".into(),
            sloc: 500,
            escape_count: 100,
            ..Default::default()
        }];
        let index = score_project(&w.slop_project, &w.slop_config.thresholds).index;
        assert!(index > w.slop_config.thresholds.max_index_delta);
        w.set_baseline(
            "s",
            BaselineState::Ready(Baseline::default().with_slop(SlopSnapshot::default())),
        );
        let request = StopRequest::new("/r").with_session(Some("s".into()));
        let message = format!("Sloppiness index rose from 0 to {index} (allowed increase 3)");

        w.slop_config.mode = SlopMode::Warn;
        let warn = CheckSession::new(w.ports(), 20).run(&request);
        assert_eq!(warn.verdict, Verdict::Pass);
        assert_eq!(warn.notices, [Notice::Advisory(message.clone())]);
        assert_eq!(w.statuses.borrow()[Path::new("/r")].slop_index, Some(index));

        w.slop_config.mode = SlopMode::Block;
        let block = CheckSession::new(w.ports(), 20).run(&request);
        assert!(matches!(block.verdict, Verdict::Fail(r)
            if r.findings().len() == 1
                && r.findings()[0].rule.as_deref() == Some("slop/regression")
                && r.findings()[0].message == message));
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
        use hookah_domain::verdict::CheckStatus;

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

        let detailed = CheckSession::new(w.ports(), 20).run_detailed(&request);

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
    fn stop_phase_external_slop_warn_mode_is_advisory_and_errors_degrade_open() {
        use hookah_domain::slop::SlopMode;
        use hookah_domain::verdict::CheckStatus;

        let mut warn_world = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        warn_world.files = vec!["/r/src/a.rs".into()];
        warn_world.slop_config.mode = SlopMode::Warn;
        warn_world.findings.insert(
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

        let warn_run =
            CheckSession::new(warn_world.ports(), 20).run_detailed(&StopRequest::new("/r"));

        assert_eq!(warn_run.outcome.verdict, Verdict::Pass);
        assert_eq!(warn_run.checks[1].status, CheckStatus::Fail);
        assert_eq!(
            warn_run.outcome.notices,
            [Notice::Advisory(
                "src/a.rs:9: [slop] run has high complexity (24) [polyscan/complexity]".into()
            )]
        );

        let mut err_world = World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        err_world.files = vec!["/r/src/a.rs".into()];
        err_world.slop_config.mode = SlopMode::Block;
        err_world.parse_fails.insert(
            "polyscan".into(),
            "polyscan analysis error (exit 2): bad config".into(),
        );

        let err_run =
            CheckSession::new(err_world.ports(), 20).run_detailed(&StopRequest::new("/r"));

        assert_eq!(err_run.checks[1].status, CheckStatus::Error);
        assert!(
            matches!(err_run.outcome.verdict, Verdict::Degraded(ref msg) if msg.contains("exit 2"))
        );

        let mut timeout_world =
            World::new("/r/Cargo.toml", vec![tool("polyscan", CheckKind::Slop)]);
        timeout_world.files = vec!["/r/src/a.rs".into()];
        timeout_world.slop_config.mode = SlopMode::Block;
        timeout_world.timeouts.push("polyscan".into());

        let timeout_run =
            CheckSession::new(timeout_world.ports(), 20).run_detailed(&StopRequest::new("/r"));

        assert_eq!(timeout_run.checks[1].status, CheckStatus::Timeout);
        assert!(
            matches!(timeout_run.outcome.verdict, Verdict::Degraded(ref msg) if msg.contains("timed out"))
        );
    }
}
