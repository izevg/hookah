//! `CheckEdit`: the edit phase.
//!
//! Locate the project, detect the toolchain, then format and lint the changed file. A formatter
//! that rewrites the file yields a `FileRewritten` notice. Changed lines are read after
//! formatting so they match the final text, then native sloppiness analysis checks the edited
//! file. Errors anywhere never fail the verdict. Tools the
//! project lacks become non-blocking `MissingTool` notices.
//!
//! With a session baseline, only static findings that are new against it are reported (any
//! severity, anywhere); otherwise the changed-lines filter decides. A session without a baseline
//! gets its baseline job started by its first edit, which is itself not baseline-filtered.

use std::path::{Path, PathBuf};
use std::time::Instant;

use hookah_domain::light::CheckPolicy;
use hookah_domain::path::display_path;
use hookah_domain::project::{Ecosystem, Project, locate_project};
use hookah_domain::session::{ChangedLines, FileRole, Phase};
use hookah_domain::slop::{PROJECT_SCOPE, SlopConfig, SlopMode, compare, is_hotspot_rule};
use hookah_domain::toolchain::{CheckKind, Toolchain};
use hookah_domain::verdict::{CheckStatus, Notice, ReportingFilter};

use super::baseline::lookup;
use super::request::{CheckRun, EditRequest, ExternalSlopContext, Outcome, RunLog, elapsed_ms};
use super::status::record;
use crate::ports::Ports;

/// Runs format and lint on one changed file.
pub struct CheckEdit<'a> {
    ports: Ports<'a>,
    report_limit: usize,
}

impl<'a> CheckEdit<'a> {
    /// Creates the use case; `report_limit` caps the findings rendered in the report.
    pub fn new(ports: Ports<'a>, report_limit: usize) -> Self {
        Self {
            ports,
            report_limit,
        }
    }

    /// Checks `request.file` in default Assist mode. Never panics and never fails on a port error.
    pub fn run(&self, request: &EditRequest) -> Outcome {
        self.run_detailed(request, &CheckPolicy::assist()).outcome
    }

    /// Checks `request.file` under `policy` and returns full per-check execution evidence.
    pub fn run_detailed(&self, request: &EditRequest, policy: &CheckPolicy) -> CheckRun {
        let scope = vec![request.shown_file()];
        let (project, rel, toolchain) = match self.prepare(request, policy, &scope) {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return CheckRun::pass(policy.clone(), scope),
            Err(run) => return *run,
        };
        let targets = [rel.to_string_lossy().into_owned()];
        // Looked up before tools run so a baseline job spawned by this edit is not read by it.
        let baseline = lookup(&self.ports, &project, request.session.as_deref(), true);
        let project_display = display_path(&project.root, &request.display_root);

        let mut log = RunLog::for_project(project_display);
        if let Some(err) = toolchain.detection_error() {
            log.record_error(
                CheckKind::Lint,
                "detect",
                Vec::new(),
                format!("detecting toolchain: {err}"),
            );
        }
        log.report_missing(&toolchain, |k| Phase::Edit.check_kinds().contains(&k));
        self.run_edit_tools(&project, &toolchain, request, &targets, &mut log);

        let (filter, edit_lines) =
            self.build_filter(&project, request.file.as_path(), rel, baseline, &mut log);
        log.filter(&filter, policy, &project.root, &request.display_root);
        let slop_config =
            self.check_slop(&project, request, &edit_lines, &filter, policy, &mut log);
        if slop_config.mode != SlopMode::Off {
            if slop_config.external.runs_in(Phase::Edit) {
                log.report_missing(&toolchain, |k| k == CheckKind::Slop);
            }
            let ctx = ExternalSlopContext {
                ports: &self.ports,
                project: &project,
                phase: Phase::Edit,
                targets: &targets,
                filter: &filter,
                mode: slop_config.mode,
                policy,
                display_root: &request.display_root,
                limit: self.report_limit,
            };
            log.run_external_slop_tools(&ctx, &toolchain, &slop_config.external);
        }
        log.apply_policy(policy, Phase::Edit);

        let run = log.finish_run(self.report_limit, policy.clone(), scope);
        record(
            &self.ports,
            &project.root,
            Phase::Edit,
            &run.outcome.verdict,
            None,
        );
        run
    }

    fn prepare(
        &self,
        request: &EditRequest,
        policy: &CheckPolicy,
        scope: &[PathBuf],
    ) -> Result<Option<(Project, PathBuf, Toolchain)>, Box<CheckRun>> {
        let file = request.file.as_path();
        let manifests = match self.ports.locator.manifests_above(file) {
            Ok(m) => m,
            Err(e) => {
                return Err(Box::new(self.error_run(
                    Path::new("."),
                    "locate",
                    format!("locating project: {e}"),
                    policy,
                    scope,
                )));
            }
        };
        let Some(project) = locate_project(file, &manifests) else {
            if policy.is_strict() && is_supported_source(file) {
                return Err(Box::new(
                    self.manifestless_strict_run(request, policy, scope),
                ));
            }
            return Ok(None);
        };
        if !project.ecosystem.can_check(file) {
            return Ok(None);
        }
        let project_display = display_path(&project.root, &request.display_root);
        let rel = match project.relative(file) {
            Ok(r) => r,
            Err(e) => {
                return Err(Box::new(self.error_run(
                    &project_display,
                    "locate",
                    e.to_string(),
                    policy,
                    scope,
                )));
            }
        };
        let toolchain = match self.ports.detector.detect(&project) {
            Ok(t) => t,
            Err(e) => {
                return Err(Box::new(self.error_run(
                    &project_display,
                    "detect",
                    format!("detecting toolchain: {e}"),
                    policy,
                    scope,
                )));
            }
        };
        Ok(Some((project, rel, toolchain)))
    }

    fn manifestless_strict_run(
        &self,
        request: &EditRequest,
        policy: &CheckPolicy,
        scope: &[PathBuf],
    ) -> CheckRun {
        let shown = request.shown_file();
        let mut log = RunLog::for_project(shown.clone());
        if policy.required_checks.is_empty() {
            log.record_skipped(
                CheckKind::Lint,
                "project",
                vec![shown.to_string_lossy().into_owned()],
                "no project manifest found",
            );
        }
        log.apply_policy(policy, Phase::Edit);
        log.finish_run(self.report_limit, policy.clone(), scope.to_vec())
    }

    fn error_run(
        &self,
        project_display: &Path,
        tool: &str,
        reason: String,
        policy: &CheckPolicy,
        scope: &[PathBuf],
    ) -> CheckRun {
        let mut log = RunLog::for_project(project_display.to_path_buf());
        let targets = scope
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        log.record_error(CheckKind::Lint, tool, targets, reason);
        log.apply_policy(policy, Phase::Edit);
        log.finish_run(self.report_limit, policy.clone(), scope.to_vec())
    }

    fn run_edit_tools(
        &self,
        project: &Project,
        toolchain: &Toolchain,
        request: &EditRequest,
        targets: &[String],
        log: &mut RunLog,
    ) {
        let file = request.file.as_path();
        for &kind in Phase::Edit.check_kinds() {
            for tool in toolchain.of_kind(kind) {
                let before = self.ports.hasher.content_hash(file).ok();
                log.run_tool(&self.ports, project, Phase::Edit, tool, targets);
                if kind == CheckKind::Format {
                    let after = self.ports.hasher.content_hash(file).ok();
                    let rewritten = matches!((before, after), (Some(b), Some(a)) if a != b);
                    let notice = Notice::FileRewritten(display_path(file, &request.display_root));
                    if rewritten && !log.notices.contains(&notice) {
                        log.notices.push(notice);
                    }
                }
            }
        }
    }

    fn build_filter(
        &self,
        project: &Project,
        file: &Path,
        rel: PathBuf,
        baseline: crate::ports::BaselineState,
        log: &mut RunLog,
    ) -> (ReportingFilter, ChangedLines) {
        let mut filter = baseline.reporting_filter();
        let edit_lines = match self.ports.changes.changed_lines(&project.root, file) {
            Ok(lines) => lines,
            Err(e) => {
                log.fail(format!("reading changes: {e}"));
                ChangedLines::Ranges(vec![])
            }
        };
        filter.track(rel, edit_lines.clone());
        (filter, edit_lines)
    }

    fn check_slop(
        &self,
        project: &Project,
        request: &EditRequest,
        edit_lines: &ChangedLines,
        filter: &ReportingFilter,
        policy: &CheckPolicy,
        log: &mut RunLog,
    ) -> SlopConfig {
        let (config, warnings) = self.ports.slop.config_with_warnings(project);
        log.notices
            .extend(warnings.into_iter().map(Notice::Degraded));
        if config.mode == SlopMode::Off {
            return config;
        }
        let file = &request.file;
        let scope = vec![request.shown_file().to_string_lossy().into_owned()];
        let started = Instant::now();
        let is_test = self.ports.detector.classify(project, file, edit_lines) == FileRole::Test;
        let mode = policy.effective_slop_mode(config.mode);
        let mut local_config = config.clone();
        local_config.rules.duplication = false;
        let (file_slop, evidence) =
            match self
                .ports
                .slop
                .analyze_file_evidence(project, file, is_test, &local_config)
            {
                Ok(file_slop) => file_slop,
                Err(e) => {
                    log.report_slop_analysis_error(
                        filter,
                        &config,
                        mode,
                        elapsed_ms(started),
                        scope,
                        &e,
                    );
                    return config;
                }
            };
        let duration_ms = elapsed_ms(started);
        let comparison = compare(
            filter.slop_prior(),
            [&file_slop],
            &evidence,
            &config,
            PROJECT_SCOPE,
            mode,
        );
        log.report_slop_diagnostics(mode, &comparison);
        let findings = policy.apply_finding_waivers(Some("hookah-slop"), comparison.findings);
        let status = if findings.is_empty() {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        };
        log.record_slop_check(status, duration_ms, scope, findings.len(), None);
        log.report_slop(
            mode,
            findings,
            &project.root,
            &request.display_root,
            self.report_limit,
        );
        let advisories = edit_slop_advisories(file_slop, filter, policy);
        log.report_slop(
            SlopMode::Warn,
            advisories,
            &project.root,
            &request.display_root,
            self.report_limit,
        );
        config
    }
}

fn edit_slop_advisories(
    file: hookah_domain::slop::FileSlop,
    filter: &ReportingFilter,
    policy: &CheckPolicy,
) -> Vec<hookah_domain::finding::Finding> {
    let advisories = filter.apply(
        file.findings
            .into_iter()
            .filter(|f| {
                !is_hotspot_rule(f.rule.as_deref()) && f.rule.as_deref() != Some("slop/duplication")
            })
            .collect(),
    );
    policy.apply_finding_waivers(Some("hookah-slop"), advisories)
}

const ALL_ECOSYSTEMS: [Ecosystem; 5] = [
    Ecosystem::Java,
    Ecosystem::Node,
    Ecosystem::Php,
    Ecosystem::Python,
    Ecosystem::Rust,
];

fn is_supported_source(file: &Path) -> bool {
    ALL_ECOSYSTEMS.iter().any(|eco| eco.can_check(file))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::Path;

    use hookah_domain::finding::{Finding, Location, Severity};
    use hookah_domain::session::LineRange;
    use hookah_domain::toolchain::{MissingTool, ToolNote};
    use hookah_domain::verdict::Verdict;

    use super::*;
    use crate::ports::fakes::{World, tool};

    fn world() -> World {
        World::new(
            "/r/Cargo.toml",
            vec![
                tool("lint", CheckKind::Lint),
                tool("fmt", CheckKind::Format),
                tool("test", CheckKind::Test),
            ],
        )
    }

    fn run(w: &World) -> Outcome {
        run_with(w, "/r/src/a.rs", "/r")
    }

    fn run_with(w: &World, file: &str, root: &str) -> Outcome {
        CheckEdit::new(w.ports(), 20).run(&EditRequest::new(file, root))
    }

    fn slop_file(cc: u32, sloc: u32) -> hookah_domain::slop::FileSlop {
        use hookah_domain::slop::{FileSlop, FunctionMetrics};
        FileSlop {
            path: "src/a.rs".into(),
            sloc,
            state: hookah_domain::slop::AnalysisState::Complete,
            functions: vec![FunctionMetrics {
                name: "parse".into(),
                start_line: 4,
                cc,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn slop_edit_world(mode: SlopMode) -> World {
        let mut world = world();
        world.slop_config.mode = mode;
        world.test_files.push("/r/src/a.rs".into());
        world.lines = ChangedLines::Ranges(vec![LineRange::new(4, 4).unwrap()]);
        world
            .slop_files
            .insert("/r/src/a.rs".into(), slop_file(14, 440));
        world
    }

    #[test]
    fn slop_edit_off_does_not_analyze_the_file() {
        let world = slop_edit_world(SlopMode::Off);

        let outcome = run(&world);

        assert_eq!(outcome, Outcome::pass());
        assert!(world.slop_file_calls.borrow().is_empty());
    }

    #[test]
    fn slop_edit_warn_analyzes_only_the_edited_file() {
        let world = slop_edit_world(SlopMode::Warn);

        let outcome = run(&world);

        assert_eq!(outcome.verdict, Verdict::Pass);
        assert!(outcome.notices.is_empty());
        assert_eq!(
            *world.slop_file_calls.borrow(),
            [(Path::new("/r/src/a.rs").to_path_buf(), true)]
        );
        assert_eq!(world.slop_project_calls.get(), 0);
    }

    #[test]
    fn slop_edit_reports_discrete_advisory_only() {
        use hookah_domain::slop::warning;

        let mut world = slop_edit_world(SlopMode::Warn);
        let path = Path::new("src/a.rs");
        let mut file = slop_file(14, 440);
        file.findings = vec![
            warning(path, 4, "slop/comment-banner", "Banner comment"),
            warning(path, 4, "slop/complexity", "Absolute hotspot"),
            warning(path, 4, "slop/duplication", "File-local clone"),
        ];
        world.slop_files.insert("/r/src/a.rs".into(), file);

        let outcome = run(&world);

        assert!(matches!(&outcome.notices[..], [Notice::Advisory(message)]
            if message.contains("Banner comment")));
    }

    #[test]
    fn slop_edit_block_fails_open_without_a_baseline() {
        let world = slop_edit_world(SlopMode::Block);

        let outcome = run(&world);

        assert_eq!(outcome.verdict, Verdict::Pass);
    }

    #[test]
    fn slop_edit_analysis_error_degrades_the_result() {
        let mut world = slop_edit_world(SlopMode::Block);
        world.slop_fails = true;

        let outcome = run(&world);

        assert_eq!(
            outcome.verdict,
            Outcome::degraded("slop: analysis failed").verdict
        );
    }

    fn slop_edit_session(before: u32, after: u32) -> Outcome {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;
        use hookah_domain::slop::{ProjectSlop, SlopMode, snapshot_from_project};

        let mut w = world();
        w.slop_config.mode = SlopMode::Warn;
        w.lines = ChangedLines::Ranges(vec![LineRange::new(9, 9).unwrap()]);
        let request = EditRequest::new("/r/src/a.rs", "/r").with_session(Some("s".into()));
        let snapshot = snapshot_from_project(
            &ProjectSlop {
                files: vec![slop_file(before, 450)],
                ..Default::default()
            },
            &Default::default(),
            &w.slop_config,
        );
        w.set_baseline(
            "s",
            BaselineState::Ready(Baseline::default().with_slop(snapshot)),
        );
        w.slop_files
            .insert("/r/src/a.rs".into(), slop_file(after, 440));

        CheckEdit::new(w.ports(), 20).run(&request)
    }

    #[test]
    fn slop_edit_warns_on_comparable_growth() {
        let outcome = slop_edit_session(12, 14);

        assert_eq!(outcome.verdict, Verdict::Pass);
        assert!(
            matches!(&outcome.notices[..], [Notice::Advisory(message)] if message.contains("complexity 14"))
        );
    }

    #[test]
    fn slop_edit_is_silent_when_existing_hotspot_improves() {
        let outcome = slop_edit_session(16, 12);

        assert_eq!(outcome, Outcome::pass());
    }

    #[test]
    fn slop_edit_does_not_treat_uncompared_hotspots_as_regressions() {
        use hookah_domain::slop::{SlopMode, warning};

        let mut w = world();
        w.slop_config.mode = SlopMode::Warn;
        let mut file = slop_file(14, 440);
        file.findings
            .push(warning(&file.path, 4, "slop/complexity", "Raw hotspot"));
        w.slop_files.insert("/r/src/a.rs".into(), file);

        w.lines = ChangedLines::Ranges(vec![]);
        let warn = run(&w);
        assert_eq!(warn.verdict, Verdict::Pass);
        assert!(warn.notices.is_empty());

        w.slop_config.rules.complexity = false;
        assert_eq!(run(&w).verdict, Verdict::Pass);
    }

    fn lint(sev: Severity, path: &str, line: u32) -> Finding {
        Finding::new(CheckKind::Lint, sev, Location::line(path, line), "msg")
    }

    #[test]
    fn passes_and_runs_format_then_lint_only_on_relative_target() {
        let w = world();
        let out = run(&w);
        assert_eq!(out, Outcome::pass());
        assert_eq!(w.calls(), ["fmt src/a.rs", "lint src/a.rs"]);
    }

    #[test]
    fn skips_unsupported_files_and_missing_projects() {
        let w = world();
        let out = run_with(&w, "/r/README.md", "/r");
        assert_eq!(out, Outcome::pass());
        let out = run_with(&w, "/elsewhere/a.rs", "/r");
        assert_eq!(out, Outcome::pass());
        assert!(w.calls().is_empty());
    }

    #[test]
    fn error_findings_in_other_files_are_reported_warnings_outside_changes_are_not() {
        let mut w = world();
        w.lines = ChangedLines::Ranges(vec![LineRange::new(5, 6).unwrap()]);
        w.findings.insert(
            "lint".into(),
            vec![
                lint(Severity::Error, "src/other.rs", 1),
                lint(Severity::Warning, "src/a.rs", 5),
                lint(Severity::Warning, "src/a.rs", 50),
            ],
        );
        let Verdict::Fail(report) = run(&w).verdict else {
            panic!("expected fail");
        };
        assert_eq!(
            report.lines(),
            ["src/other.rs:1: msg", "src/a.rs:5: warning: msg"]
        );
    }

    #[test]
    fn runs_typecheck_and_architecture_after_lint_in_order() {
        let w = World::new(
            "/r/Cargo.toml",
            vec![
                tool("arch", CheckKind::Architecture),
                tool("types", CheckKind::Typecheck),
                tool("lint", CheckKind::Lint),
                tool("fmt", CheckKind::Format),
                tool("mut", CheckKind::Mutation),
            ],
        );
        run(&w);
        assert_eq!(
            w.calls(),
            [
                "fmt src/a.rs",
                "lint src/a.rs",
                "types src/a.rs",
                "arch src/a.rs"
            ]
        );
    }

    #[test]
    fn a_tool_the_detector_specializes_runs_as_each_command_it_returns() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("types", CheckKind::Typecheck)]);
        w.specialized.insert(
            "types".into(),
            vec![
                tool("types-a", CheckKind::Typecheck),
                tool("types-b", CheckKind::Typecheck),
            ],
        );
        run(&w);
        assert_eq!(w.calls(), ["types-a src/a.rs", "types-b src/a.rs"]);
        // Nothing applies: the tool is skipped, and that is not a failure.
        w.calls.borrow_mut().clear();
        w.specialized.insert("types".into(), vec![]);
        assert_eq!(run(&w), Outcome::pass());
        assert!(w.calls().is_empty());
    }

    #[test]
    fn unused_code_never_runs_in_the_edit_phase() {
        let w = World::new("/r/Cargo.toml", vec![tool("unused", CheckKind::Unused)]);
        assert_eq!(run(&w), Outcome::pass());
        assert!(w.calls().is_empty());
    }

    #[test]
    fn typecheck_findings_show_their_kind() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("types", CheckKind::Typecheck)]);
        w.findings.insert(
            "types".into(),
            vec![Finding::new(
                CheckKind::Typecheck,
                Severity::Error,
                Location::line("src/a.rs", 2),
                "bad type",
            )],
        );
        let Verdict::Fail(report) = run(&w).verdict else {
            panic!("expected fail");
        };
        assert_eq!(report.lines(), ["src/a.rs:2: [typecheck] bad type"]);
    }

    #[test]
    fn paths_are_relative_to_the_display_root_or_absolute() {
        let mut w = world();
        w.findings
            .insert("lint".into(), vec![lint(Severity::Error, "src/a.rs", 3)]);
        let lines = |root| {
            let Verdict::Fail(r) = run_with(&w, "/r/src/a.rs", root).verdict else {
                panic!("expected fail");
            };
            r.lines()
        };
        assert_eq!(lines("/r"), ["src/a.rs:3: msg"]);
        assert_eq!(lines("/"), ["r/src/a.rs:3: msg"]);
        assert_eq!(lines("/r/src"), ["a.rs:3: msg"]);
        assert_eq!(lines("/elsewhere"), ["/r/src/a.rs:3: msg"]);
    }

    #[test]
    fn display_root_is_normalized_and_the_edited_file_is_shown_the_same_way() {
        let mut w = world();
        w.findings
            .insert("lint".into(), vec![lint(Severity::Error, "src/a.rs", 3)]);
        let req = EditRequest::new("/r/src/a.rs", "/r/x/..");
        assert_eq!(req.shown_file(), Path::new("src/a.rs"));
        let Verdict::Fail(r) = CheckEdit::new(w.ports(), 20).run(&req).verdict else {
            panic!("expected fail");
        };
        assert_eq!(r.lines(), ["src/a.rs:3: msg"]);
        let outside = EditRequest::new("/r/src/../src/a.rs", "/elsewhere");
        assert_eq!(outside.shown_file(), Path::new("/r/src/a.rs"));
    }

    #[test]
    fn missing_tools_become_notices_but_only_for_edit_kinds() {
        let mut w = world();
        w.toolchain = w.toolchain.clone().with_missing(vec![
            MissingTool::new("tsc", CheckKind::Typecheck, "npm i -D typescript"),
            MissingTool::new("cargo-mutants", CheckKind::Mutation, "cargo install"),
        ]);
        let out = run(&w);
        assert_eq!(out.verdict, Verdict::Pass);
        assert_eq!(
            out.notices,
            [Notice::MissingTool(MissingTool::new(
                "tsc",
                CheckKind::Typecheck,
                "npm i -D typescript"
            ))]
        );
    }

    #[test]
    fn tool_notes_become_notices_but_only_for_edit_kinds() {
        let mut w = world();
        w.toolchain = w.toolchain.clone().with_notes(vec![
            ToolNote::new(CheckKind::Typecheck, "dependents left out"),
            ToolNote::new(CheckKind::Mutation, "not for the edit phase"),
        ]);
        let out = run(&w);
        assert_eq!(out.verdict, Verdict::Pass);
        assert_eq!(
            out.notices,
            [Notice::Degraded("dependents left out".into())]
        );
    }

    #[test]
    fn reports_rewritten_file() {
        let mut w = world();
        w.rewrite = true;
        let out = run(&w);
        assert_eq!(out.verdict, Verdict::Pass);
        assert_eq!(out.notices, [Notice::FileRewritten("src/a.rs".into())]);
    }

    #[test]
    fn rewritten_file_is_shown_relative_to_the_display_root() {
        let mut w = world();
        w.rewrite = true;
        let out = run_with(&w, "/r/src/a.rs", "/r/src");
        assert_eq!(out.notices, [Notice::FileRewritten("a.rs".into())]);
        let out = run_with(&w, "/r/src/a.rs", "/elsewhere");
        assert_eq!(out.notices, [Notice::FileRewritten("/r/src/a.rs".into())]);
    }

    #[test]
    fn only_a_formatter_can_rewrite_the_file() {
        let mut w = World::new("/r/Cargo.toml", vec![tool("lint", CheckKind::Lint)]);
        w.rewrite = true;
        assert_eq!(run(&w), Outcome::pass());
    }

    #[test]
    fn missing_tool_degrades_but_never_fails() {
        let mut w = world();
        w.run_fails = vec!["lint".into()];
        let out = run(&w);
        assert!(matches!(out.verdict, Verdict::Degraded(ref r) if r.contains("lint")));
    }

    #[test]
    fn timeout_degrades() {
        let mut w = world();
        w.timeouts = vec!["lint".into()];
        let out = run(&w);
        assert!(matches!(out.verdict, Verdict::Degraded(ref r) if r.contains("timed out")));
    }

    #[test]
    fn findings_survive_partial_failure_with_a_notice() {
        let mut w = world();
        w.run_fails = vec!["fmt".into()];
        w.findings
            .insert("lint".into(), vec![lint(Severity::Error, "src/a.rs", 1)]);
        let out = run(&w);
        assert!(matches!(out.verdict, Verdict::Fail(_)));
        assert!(matches!(out.notices.as_slice(), [Notice::Degraded(_)]));
    }

    #[test]
    fn port_errors_degrade() {
        let mut w = world();
        w.locate_fails = true;
        assert!(matches!(run(&w).verdict, Verdict::Degraded(_)));
        let mut w = world();
        w.detect_fails = true;
        assert!(matches!(run(&w).verdict, Verdict::Degraded(_)));
    }

    #[test]
    fn unreadable_changes_drop_warnings_keep_errors() {
        let mut w = world();
        w.lines_fail = true;
        w.findings.insert(
            "lint".into(),
            vec![
                lint(Severity::Warning, "src/a.rs", 1),
                lint(Severity::Error, "src/a.rs", 2),
            ],
        );
        let out = run(&w);
        let Verdict::Fail(report) = out.verdict else {
            panic!("expected fail");
        };
        assert_eq!(report.findings().len(), 1);
        assert_eq!(out.notices.len(), 1);
    }

    mod baseline {
        use hookah_domain::finding::baseline::Baseline;

        use super::*;
        use crate::ports::BaselineState;

        fn run_in_session(w: &World, session: Option<&str>) -> Outcome {
            let request =
                EditRequest::new("/r/src/a.rs", "/r").with_session(session.map(Into::into));
            CheckEdit::new(w.ports(), 20).run(&request)
        }

        fn lines(out: Outcome) -> Vec<String> {
            match out.verdict {
                Verdict::Fail(r) => r.lines(),
                Verdict::Pass => vec![],
                Verdict::Degraded(d) => panic!("degraded: {d}"),
            }
        }

        fn ready(w: &World, old: &[Finding]) {
            w.set_baseline("s", BaselineState::Ready(Baseline::from_findings(old)));
        }

        #[test]
        fn a_pre_existing_error_elsewhere_is_hidden() {
            let mut w = world();
            let old = lint(Severity::Error, "src/other.rs", 1);
            w.findings.insert("lint".into(), vec![old.clone()]);
            assert_eq!(
                lines(run_in_session(&w, Some("s"))),
                ["src/other.rs:1: msg"]
            );
            ready(&w, &[old]);
            assert!(lines(run_in_session(&w, Some("s"))).is_empty());
        }

        #[test]
        fn a_new_error_is_reported_and_an_old_one_after_a_line_shift_is_not() {
            let mut w = world();
            let old = lint(Severity::Error, "src/other.rs", 1);
            ready(&w, &[old]);
            let mut fresh = lint(Severity::Error, "src/a.rs", 4);
            fresh.message = "brand new".into();
            w.findings.insert(
                "lint".into(),
                vec![lint(Severity::Error, "src/other.rs", 25), fresh],
            );
            assert_eq!(
                lines(run_in_session(&w, Some("s"))),
                ["src/a.rs:4: brand new"]
            );
        }

        #[test]
        fn warnings_anywhere_are_reported_when_new_and_hidden_when_old() {
            let mut w = world();
            w.lines = ChangedLines::Ranges(vec![LineRange::new(5, 6).unwrap()]);
            let old = lint(Severity::Warning, "src/a.rs", 50);
            ready(&w, std::slice::from_ref(&old));
            let mut fresh = lint(Severity::Warning, "src/other.rs", 2);
            fresh.message = "fresh".into();
            w.findings.insert("lint".into(), vec![old, fresh]);
            assert_eq!(
                lines(run_in_session(&w, Some("s"))),
                ["src/other.rs:2: warning: fresh"]
            );
        }

        #[test]
        fn one_more_occurrence_than_the_baseline_is_one_new_finding() {
            let mut w = world();
            ready(&w, &[lint(Severity::Error, "src/a.rs", 1)]);
            w.findings.insert(
                "lint".into(),
                vec![
                    lint(Severity::Error, "src/a.rs", 1),
                    lint(Severity::Error, "src/a.rs", 8),
                ],
            );
            assert_eq!(lines(run_in_session(&w, Some("s"))), ["src/a.rs:8: msg"]);
        }

        #[test]
        fn an_absent_baseline_starts_the_job_once_and_the_edit_uses_the_fallback() {
            let mut w = world();
            w.findings.insert(
                "lint".into(),
                vec![lint(Severity::Error, "src/other.rs", 1)],
            );
            assert_eq!(
                lines(run_in_session(&w, Some("s"))),
                ["src/other.rs:1: msg"]
            );
            assert_eq!(*w.spawned.borrow(), [("/r".into(), "s".to_string())]);
            assert_eq!(w.baseline_state("s"), BaselineState::InProgress);
            assert_eq!(
                lines(run_in_session(&w, Some("s"))),
                ["src/other.rs:1: msg"]
            );
            assert_eq!(w.spawned.borrow().len(), 1);
        }

        #[test]
        fn no_session_id_means_no_baseline_and_no_job() {
            let mut w = world();
            w.findings.insert(
                "lint".into(),
                vec![lint(Severity::Error, "src/other.rs", 1)],
            );
            assert_eq!(lines(run_in_session(&w, None)), ["src/other.rs:1: msg"]);
            assert_eq!(lines(run_in_session(&w, Some(""))), ["src/other.rs:1: msg"]);
            assert!(w.spawned.borrow().is_empty());
        }

        #[test]
        fn a_failed_or_running_baseline_falls_back_without_a_new_job() {
            let mut w = world();
            w.lines = ChangedLines::Ranges(vec![]);
            w.findings.insert(
                "lint".into(),
                vec![
                    lint(Severity::Error, "src/other.rs", 1),
                    lint(Severity::Warning, "src/a.rs", 1),
                ],
            );
            for state in [BaselineState::InProgress, BaselineState::Failed("x".into())] {
                w.set_baseline("s", state);
                assert_eq!(
                    lines(run_in_session(&w, Some("s"))),
                    ["src/other.rs:1: msg"]
                );
            }
            assert!(w.spawned.borrow().is_empty());
        }

        #[test]
        fn a_job_that_cannot_start_never_blocks_the_edit() {
            let mut w = world();
            w.spawn_fails = true;
            w.findings
                .insert("lint".into(), vec![lint(Severity::Error, "src/a.rs", 1)]);
            assert_eq!(lines(run_in_session(&w, Some("s"))), ["src/a.rs:1: msg"]);
            assert!(matches!(w.baseline_state("s"), BaselineState::Failed(_)));
        }
    }

    #[test]
    fn records_the_edit_status() {
        use hookah_domain::status::Standing;
        let mut w = world();
        w.findings
            .insert("lint".into(), vec![lint(Severity::Error, "src/a.rs", 1)]);
        run(&w);
        {
            let statuses = w.statuses.borrow();
            assert_eq!(statuses[Path::new("/r")].standing, Standing::Fail);
            assert_eq!(statuses[Path::new("/r")].phase, Phase::Edit);
        }
        w.findings.clear();
        run(&w);
        assert_eq!(
            w.statuses.borrow()[Path::new("/r")].standing,
            Standing::Pass
        );
    }

    #[test]
    fn a_skipped_file_records_nothing() {
        let w = world();
        run_with(&w, "/r/README.md", "/r");
        assert!(w.statuses.borrow().is_empty());
    }

    #[test]
    fn edit_phase_expands_edit_only_targets() {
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
        let w = World::new("/r/pyproject.toml", vec![ty]);
        run_with(&w, "/r/src/a.py", "/r");
        assert_eq!(
            w.expanded_calls.borrow().as_slice(),
            [("ty".into(), vec!["check".into(), "src/a.py".into()])]
        );
    }

    #[test]
    fn external_slop_is_skipped_in_edit_phase_by_default() {
        use hookah_domain::slop::SlopMode;
        use hookah_domain::verdict::CheckStatus;

        let mut w = World::new("/r/pyproject.toml", vec![tool("pyscn", CheckKind::Slop)]);
        w.slop_config.mode = SlopMode::Warn;
        w.findings.insert(
            "pyscn".into(),
            vec![
                Finding::new(
                    CheckKind::Slop,
                    Severity::Error,
                    Location::line("src/a.py", 3),
                    "high complexity",
                )
                .with_rule("pyscn/complexity"),
            ],
        );

        let detailed = CheckEdit::new(w.ports(), 20).run_detailed(
            &EditRequest::new("/r/src/a.py", "/r"),
            &CheckPolicy::assist(),
        );

        assert!(w.calls().is_empty());
        assert_eq!(detailed.outcome.verdict, Verdict::Pass);
        assert!(detailed.outcome.notices.is_empty());
        assert_eq!(detailed.checks.len(), 2);
        assert_eq!(detailed.checks[0].tool, "hookah-slop");
        assert_eq!(detailed.checks[1].tool, "pyscn");
        assert_eq!(detailed.checks[1].status, CheckStatus::Skipped);
    }

    #[test]
    fn external_slop_runs_on_edited_file_when_phase_is_both() {
        use hookah_domain::slop::{ExternalSlopPhase, SlopMode};
        use hookah_domain::verdict::CheckStatus;

        let mut w = World::new("/r/pyproject.toml", vec![tool("pyscn", CheckKind::Slop)]);
        w.slop_config.mode = SlopMode::Block;
        w.slop_config.external.phase = ExternalSlopPhase::Both;
        w.findings.insert(
            "pyscn".into(),
            vec![
                Finding::new(
                    CheckKind::Slop,
                    Severity::Error,
                    Location::line("src/a.py", 3),
                    "dispatch has high complexity (21)",
                )
                .with_rule("pyscn/complexity"),
            ],
        );

        let detailed = CheckEdit::new(w.ports(), 20).run_detailed(
            &EditRequest::new("/r/src/a.py", "/r"),
            &CheckPolicy::assist(),
        );

        assert_eq!(w.calls(), ["pyscn src/a.py"]);
        assert_eq!(detailed.checks[1].tool, "pyscn");
        assert_eq!(detailed.checks[1].status, CheckStatus::Fail);
        assert_eq!(detailed.checks[1].findings_count, 1);
        assert!(matches!(
            detailed.outcome.verdict,
            Verdict::Fail(r) if r.lines() == ["src/a.py:3: [slop] dispatch has high complexity (21) [pyscn/complexity]"]
        ));
    }

    #[test]
    fn strict_policy_preserves_primary_detection_error_while_running_external_slop() {
        use hookah_domain::light::POLICY_RULE_ID;
        use hookah_domain::slop::{ExternalSlopPhase, SlopMode};
        use hookah_domain::toolchain::Toolchain;
        use hookah_domain::verdict::CheckStatus;

        let mut w = World::new("/r/Cargo.toml", vec![]);
        w.toolchain = Toolchain::new(vec![tool("polyscan", CheckKind::Slop)])
            .with_detection_error("primary toolchain detection failed: cargo metadata failed");
        w.slop_config.mode = SlopMode::Warn;
        w.slop_config.external.phase = ExternalSlopPhase::Both;

        let detailed = CheckEdit::new(w.ports(), 20).run_detailed(
            &EditRequest::new("/r/src/lib.rs", "/r"),
            &CheckPolicy::strict(),
        );

        let polyscan = detailed
            .checks
            .iter()
            .find(|c| c.tool == "polyscan")
            .unwrap();
        assert_eq!(w.calls(), ["polyscan src/lib.rs"]);
        assert_eq!(polyscan.status, CheckStatus::Pass);
        assert!(matches!(
            detailed.outcome.verdict,
            Verdict::Fail(ref report)
                if report.lines().iter().any(|line| line.contains("primary toolchain detection failed")
                    && line.contains(POLICY_RULE_ID))
        ));
    }

    #[test]
    fn detailed_edit_records_distinct_pass_fail_skipped_timeout_and_error_statuses() {
        let mut w = World::new(
            "/r/Cargo.toml",
            vec![
                tool("fmt", CheckKind::Format),
                tool("lint", CheckKind::Lint),
                tool("types", CheckKind::Typecheck),
                tool("arch", CheckKind::Architecture),
            ],
        );
        w.toolchain = w.toolchain.clone().with_missing(vec![MissingTool::new(
            "dep-check",
            CheckKind::Architecture,
            "install dep-check",
        )]);
        w.findings
            .insert("lint".into(), vec![lint(Severity::Error, "src/a.rs", 2)]);
        w.timeouts = vec!["types".into()];
        w.run_fails = vec!["arch".into()];

        let run = CheckEdit::new(w.ports(), 20).run_detailed(
            &EditRequest::new("/r/src/a.rs", "/r"),
            &CheckPolicy::assist(),
        );

        assert_eq!(run.scope, vec![PathBuf::from("src/a.rs")]);
        let statuses: Vec<(&str, CheckStatus, usize)> = run
            .checks
            .iter()
            .map(|c| (c.tool.as_str(), c.status, c.findings_count))
            .collect();
        assert_eq!(
            statuses,
            vec![
                ("dep-check", CheckStatus::Skipped, 0),
                ("fmt", CheckStatus::Pass, 0),
                ("lint", CheckStatus::Fail, 1),
                ("types", CheckStatus::Timeout, 0),
                ("arch", CheckStatus::Error, 0),
            ]
        );
    }

    #[test]
    fn filtered_out_warning_leaves_check_status_as_pass() {
        let mut w = world();
        w.lines = ChangedLines::Ranges(vec![LineRange::new(1, 1).unwrap()]);
        w.findings
            .insert("lint".into(), vec![lint(Severity::Warning, "src/a.rs", 50)]);

        let run = CheckEdit::new(w.ports(), 20).run_detailed(
            &EditRequest::new("/r/src/a.rs", "/r"),
            &CheckPolicy::assist(),
        );

        assert_eq!(run.outcome.verdict, Verdict::Pass);
        let lint_check = run.checks.iter().find(|c| c.tool == "lint").unwrap();
        assert_eq!(lint_check.status, CheckStatus::Pass);
        assert_eq!(lint_check.findings_count, 0);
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

    #[test]
    fn strict_edit_fails_closed_on_tool_timeout() {
        use hookah_domain::light::POLICY_RULE_ID;

        let mut w = world();
        w.timeouts = vec!["lint".into()];
        let req = EditRequest::new("/r/src/a.rs", "/r");

        let run = CheckEdit::new(w.ports(), 20).run_detailed(&req, &CheckPolicy::strict());

        let rules = fail_rules(&run.outcome.verdict);
        assert_eq!(rules, vec![(CheckKind::Lint, Some(POLICY_RULE_ID.into()))]);
    }

    #[test]
    fn strict_edit_waives_tool_timeout_and_preserves_degraded_verdict() {
        use hookah_domain::light::PolicyWaiver;

        let mut w = world();
        w.timeouts = vec!["lint".into()];
        let mut policy = CheckPolicy::strict();
        policy.waivers.push(PolicyWaiver {
            check: CheckKind::Lint,
            reason: "lint timeout accepted temporarily".into(),
        });
        let req = EditRequest::new("/r/src/a.rs", "/r");

        let run = CheckEdit::new(w.ports(), 20).run_detailed(&req, &policy);

        let lint_rec = run.checks.iter().find(|c| c.tool == "lint").unwrap();
        assert_eq!(
            run.outcome.verdict,
            Verdict::Degraded("lint timed out after 5s".into())
        );
        assert_eq!(lint_rec.status, CheckStatus::Timeout);
        assert!(lint_rec.waived);
    }

    #[test]
    fn manifestless_supported_source_passes_in_assist_mode() {
        let w = world();
        let req = EditRequest::new("/elsewhere/a.rs", "/elsewhere");

        let run = CheckEdit::new(w.ports(), 20).run_detailed(&req, &CheckPolicy::assist());

        assert_eq!(run.outcome, Outcome::pass());
        assert!(run.checks.is_empty());
    }

    #[test]
    fn manifestless_supported_source_fails_closed_in_strict_mode() {
        use hookah_domain::light::POLICY_RULE_ID;

        let w = world();
        let req = EditRequest::new("/elsewhere/a.rs", "/elsewhere");

        let run = CheckEdit::new(w.ports(), 20).run_detailed(&req, &CheckPolicy::strict());

        let rules = fail_rules(&run.outcome.verdict);
        assert_eq!(rules, vec![(CheckKind::Lint, Some(POLICY_RULE_ID.into()))]);
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].tool, "project");
        assert_eq!(run.checks[0].status, CheckStatus::Skipped);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("no project manifest found")
        );
    }

    #[test]
    fn manifestless_supported_source_fails_closed_with_explicit_required_checks() {
        use hookah_domain::light::POLICY_RULE_ID;

        let w = world();
        let mut policy = CheckPolicy::strict();
        policy.required_checks = vec![CheckKind::Lint];
        let req = EditRequest::new("/elsewhere/a.rs", "/elsewhere");

        let run = CheckEdit::new(w.ports(), 20).run_detailed(&req, &policy);

        let rules = fail_rules(&run.outcome.verdict);
        assert_eq!(rules, vec![(CheckKind::Lint, Some(POLICY_RULE_ID.into()))]);
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].kind, CheckKind::Lint);
        assert_eq!(run.checks[0].status, CheckStatus::Skipped);
    }

    #[test]
    fn manifestless_unsupported_file_passes_in_strict_mode() {
        let w = world();
        let req = EditRequest::new("/elsewhere/README.md", "/elsewhere");

        let run = CheckEdit::new(w.ports(), 20).run_detailed(&req, &CheckPolicy::strict());

        assert_eq!(run.outcome, Outcome::pass());
        assert!(run.checks.is_empty());
    }

    #[test]
    fn edit_phase_reports_only_slop_missing_tools_when_external_slop_runs_in_edit() {
        use hookah_domain::slop::{ExternalSlopPhase, SlopMode};

        let mut w = World::new("/r/pyproject.toml", vec![]);
        w.slop_config.mode = SlopMode::Warn;
        w.slop_config.external.phase = ExternalSlopPhase::Both;
        let missing_slop = MissingTool::new("pyscn", CheckKind::Slop, "pip install pyscn");
        let missing_mut = MissingTool::new("mutmut", CheckKind::Mutation, "pip install mutmut");
        w.toolchain = w
            .toolchain
            .clone()
            .with_missing(vec![missing_slop.clone(), missing_mut]);

        let detailed = CheckEdit::new(w.ports(), 20).run_detailed(
            &EditRequest::new("/r/src/a.py", "/r"),
            &CheckPolicy::assist(),
        );

        assert_eq!(detailed.outcome.verdict, Verdict::Pass);
        assert_eq!(
            detailed.outcome.notices,
            [Notice::MissingTool(missing_slop)]
        );
        assert_eq!(detailed.checks[1].tool, "pyscn");
        assert_eq!(detailed.checks[1].status, CheckStatus::Skipped);
        assert_eq!(detailed.checks.len(), 2);
    }
}
