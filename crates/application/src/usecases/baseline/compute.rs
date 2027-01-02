//! `ComputeBaseline`: the background job.
//!
//! Runs every Lint, Typecheck, Architecture, and Unused tool of the project over the whole project (the
//! detector says which targets make a tool cover it) and stores the fingerprints of what they
//! find. When enabled, native sloppiness analysis contributes discrete findings and a numeric
//! snapshot for per-entity regression comparisons. Format never runs: it rewrites files. Test and Mutation do not run: they are not
//! baseline-filtered. A baseline missing the findings of a tool that failed would make old
//! problems look new, so any failure marks the whole baseline failed and the phases fall back to
//! the changed-lines filter. A project without any such tool gets no baseline either.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hookah_domain::finding::baseline::Baseline;
use hookah_domain::project::{Ecosystem, Project, locate_project};
use hookah_domain::session::Phase;
use hookah_domain::slop::{
    ExternalSlopEngine, SlopMode, is_hotspot_rule, snapshot_from_project, unavailable_snapshot,
};
use hookah_domain::toolchain::{CheckKind, SpecializedTool, Tool, Toolchain};

use super::probe;
use crate::error::PortError;
use crate::ports::{BaselineClaim, Ports};
use crate::usecases::request::RunLog;
use crate::usecases::slop::ProjectRoleClassifier;

/// The kinds a baseline covers, in the order they run.
const KINDS: [CheckKind; 4] = [
    CheckKind::Lint,
    CheckKind::Typecheck,
    CheckKind::Architecture,
    CheckKind::Unused,
];

/// Computes and stores the baseline of one project for one session.
pub struct ComputeBaseline<'a> {
    ports: Ports<'a>,
}

impl<'a> ComputeBaseline<'a> {
    /// Creates the use case.
    pub fn new(ports: Ports<'a>) -> Self {
        Self { ports }
    }

    /// Computes the baseline of the project at `root`. On failure the store records it and the
    /// error is returned too.
    pub fn run(&self, root: &Path, session: &str) -> Result<(), PortError> {
        self.run_claimed(root, session, None)
    }

    pub fn run_claimed(
        &self,
        root: &Path,
        session: &str,
        generation: Option<&str>,
    ) -> Result<(), PortError> {
        let claim = match generation {
            Some(generation) => {
                let claim = self
                    .ports
                    .baselines
                    .claim(root, session)?
                    .filter(|claim| claim.generation == generation)
                    .ok_or_else(|| PortError::new("baseline claim is no longer current"))?;
                Some(claim)
            }
            None => None,
        };
        let result = self.compute(root, claim.as_ref());
        self.ports
            .baselines
            .publish(root, session, claim.as_ref(), &result)?;
        result.map(|_| ()).map_err(PortError::new)
    }

    fn compute(&self, root: &Path, claim: Option<&BaselineClaim>) -> Result<Baseline, String> {
        self.ports.detector.begin_request();
        let file = probe(root);
        let manifests = self
            .ports
            .locator
            .manifests_above(&file)
            .map_err(|e| format!("locating project: {e}"))?;
        let project = locate_project(&file, &manifests)
            .ok_or_else(|| format!("no project at {}", root.display()))?;
        let toolchain = self
            .ports
            .detector
            .detect(&project)
            .map_err(|e| format!("detecting toolchain: {e}"))?;
        if let Some(err) = toolchain.detection_error() {
            return Err(format!("detecting toolchain: {err}"));
        }
        let mut log = RunLog::default();
        let mut ran = false;
        let mut incomplete_discovery = false;
        let mut uncovered_kinds = BTreeSet::new();
        let slop_snapshot =
            self.collect_slop(&project, &mut log, &mut ran, &mut uncovered_kinds, claim);

        record_unavailable(&toolchain, &mut uncovered_kinds);
        for kind in KINDS {
            for tool in toolchain.of_kind(kind) {
                let Some(commands) = self.static_commands(&project, tool) else {
                    incomplete_discovery = true;
                    uncovered_kinds.insert(kind);
                    continue;
                };
                ran = true;
                for item in &commands {
                    log.run_tool_direct(&self.ports, &project, &item.tool, &item.covered);
                }
            }
        }
        // Nothing to compare against would make every later finding look new.
        if !log.failures().is_empty() {
            return Err(log.failures().join("; "));
        }
        if !ran {
            return Err(no_tools_error(&uncovered_kinds, incomplete_discovery));
        }
        log.dedup_cross_check_findings();
        let baseline = Baseline::from_findings(&log.findings).with_uncovered_kinds(uncovered_kinds);
        Ok(match slop_snapshot {
            Some(snapshot) => baseline.with_slop(snapshot),
            None => baseline,
        })
    }

    fn static_commands(&self, project: &Project, tool: &Tool) -> Option<Vec<SpecializedTool>> {
        let plan = self
            .ports
            .detector
            .baseline_targets_with_coverage(project, tool);
        if plan.incomplete {
            return None;
        }
        let scoped = tool.for_phase(Phase::Stop);
        let spec = self
            .ports
            .detector
            .specialize_with_coverage(project, &scoped, &plan.targets);
        if spec.commands.is_empty() || !spec.skipped.is_empty() {
            for item in &spec.commands {
                self.ports.detector.cleanup_tool(project, &item.tool);
            }
            return None;
        }
        Some(spec.commands)
    }

    fn collect_slop(
        &self,
        project: &Project,
        log: &mut RunLog,
        ran: &mut bool,
        uncovered_kinds: &mut BTreeSet<CheckKind>,
        claim: Option<&BaselineClaim>,
    ) -> Option<hookah_domain::slop::SlopSnapshot> {
        let slop_config = self.ports.slop.config_for(project);
        if slop_config.mode == SlopMode::Off {
            return None;
        }
        let mut slop_snapshot = None;
        let mut discovered_files = Vec::new();
        let classifier = ProjectRoleClassifier::new(&self.ports, project);
        let has_pre_edit_epoch = claim.is_some_and(|claim| claim.pre_edit_at.is_some());
        match self.ports.slop.analyze_baseline_evidence_with_roles(
            project,
            &slop_config,
            claim,
            &|rel| classifier.is_test(rel),
        ) {
            Ok((project_slop, evidence, coherent)) => {
                *ran = true;
                discovered_files = project_slop
                    .files
                    .iter()
                    .map(|file| file.path.clone())
                    .collect();
                slop_snapshot = has_pre_edit_epoch.then(|| {
                    if coherent {
                        snapshot_from_project(&project_slop, &evidence, &slop_config)
                    } else {
                        unavailable_snapshot(&slop_config)
                    }
                });
                log.findings
                    .extend(project_slop.files.into_iter().flat_map(|file| {
                        file.findings
                            .into_iter()
                            .filter(|f| !is_hotspot_rule(f.rule.as_deref()))
                    }));
            }
            Err(e) => log.fail(format!("slop: {e}")),
        }
        if slop_config.external.enabled && !discovered_files.is_empty() {
            self.collect_external_slop(project, &discovered_files, log, ran, uncovered_kinds);
        }
        slop_snapshot
    }

    fn collect_external_slop(
        &self,
        project: &Project,
        discovered_files: &[PathBuf],
        log: &mut RunLog,
        ran: &mut bool,
        uncovered_kinds: &mut BTreeSet<CheckKind>,
    ) {
        let mut planned = Vec::new();
        for ecosystem in root_ecosystems(project) {
            self.plan_ecosystem_external_slop(
                project,
                ecosystem,
                discovered_files,
                log,
                uncovered_kinds,
                &mut planned,
            );
        }
        let whole_root_engines: BTreeSet<(String, PathBuf)> = planned
            .iter()
            .filter(|entry| entry.covers_root)
            .map(|entry| (entry.tool_name.clone(), entry.cwd.clone()))
            .collect();
        let mut executed = BTreeSet::new();
        for entry in planned {
            if !entry.covers_root
                && whole_root_engines.contains(&(entry.tool_name.clone(), entry.cwd.clone()))
            {
                self.ports
                    .detector
                    .cleanup_tool(&entry.project, &entry.item.tool);
                continue;
            }
            let key = (entry.tool_name, entry.cwd, entry.expanded_args);
            if !executed.insert(key) {
                self.ports
                    .detector
                    .cleanup_tool(&entry.project, &entry.item.tool);
                continue;
            }
            *ran = true;
            log.run_tool_direct(
                &self.ports,
                &entry.project,
                &entry.item.tool,
                &entry.item.covered,
            );
        }
    }

    fn plan_ecosystem_external_slop(
        &self,
        project: &Project,
        ecosystem: Ecosystem,
        discovered_files: &[PathBuf],
        log: &mut RunLog,
        uncovered_kinds: &mut BTreeSet<CheckKind>,
        planned: &mut Vec<PlannedExternal>,
    ) {
        let eco_project = Project {
            root: project.root.clone(),
            ecosystem,
            manifests: project.manifests.clone(),
        };
        let external = match self.ports.detector.detect_external_slop(&eco_project) {
            Ok(external) => external,
            Err(err) => {
                log.fail(format!("detecting external slop: {err}"));
                return;
            }
        };

        record_unavailable_slop(&external, ecosystem, discovered_files, uncovered_kinds);
        for tool in external.of_kind(CheckKind::Slop) {
            if !has_supported_file(ecosystem, &tool.name, discovered_files) {
                continue;
            }
            let targets = self.ports.detector.baseline_targets(&eco_project, tool);
            if targets.is_empty() && ecosystem == Ecosystem::Cpp {
                continue;
            }
            let scoped = tool.for_phase(Phase::Stop);
            let spec =
                self.ports
                    .detector
                    .specialize_with_coverage(&eco_project, &scoped, &targets);

            if !spec.skipped.is_empty() {
                for item in &spec.commands {
                    self.ports.detector.cleanup_tool(&eco_project, &item.tool);
                }
                uncovered_kinds.insert(CheckKind::Slop);
                continue;
            }
            for item in spec.commands {
                let covers_root = item.covered.iter().any(|t| t == ".");
                let expanded_args = item.tool.command.expand_args(&item.covered);
                planned.push(PlannedExternal {
                    project: eco_project.clone(),
                    tool_name: item.tool.name.clone(),
                    cwd: item.tool.command.cwd.clone(),
                    expanded_args,
                    covers_root,
                    item,
                });
            }
        }
    }
}

fn no_tools_error(uncovered: &BTreeSet<CheckKind>, incomplete_discovery: bool) -> String {
    if uncovered.is_empty() {
        return "the project has no static check tools".into();
    }
    let kinds: Vec<_> = uncovered.iter().map(|kind| kind.name()).collect();
    if incomplete_discovery {
        format!("baseline discovery was incomplete for {}", kinds.join(", "))
    } else {
        format!("baseline coverage unavailable for {}", kinds.join(", "))
    }
}

fn record_unavailable(toolchain: &Toolchain, uncovered_kinds: &mut BTreeSet<CheckKind>) {
    for missing in toolchain.missing() {
        if KINDS.contains(&missing.kind) {
            uncovered_kinds.insert(missing.kind);
        }
    }
    for note in toolchain.notes() {
        if note.skipped_tool.is_some() && KINDS.contains(&note.kind) {
            uncovered_kinds.insert(note.kind);
        }
    }
}

fn record_unavailable_slop(
    external: &Toolchain,
    ecosystem: Ecosystem,
    discovered_files: &[PathBuf],
    uncovered_kinds: &mut BTreeSet<CheckKind>,
) {
    for missing in external.missing() {
        if missing.kind == CheckKind::Slop
            && has_supported_file(ecosystem, &missing.name, discovered_files)
        {
            uncovered_kinds.insert(CheckKind::Slop);
        }
    }
    for note in external.notes() {
        if note.kind == CheckKind::Slop && note.skipped_tool.is_some() {
            uncovered_kinds.insert(CheckKind::Slop);
        }
    }
}

struct PlannedExternal {
    project: Project,
    tool_name: String,
    cwd: PathBuf,
    expanded_args: Vec<String>,
    covers_root: bool,
    item: SpecializedTool,
}

fn has_supported_file(ecosystem: Ecosystem, tool_name: &str, files: &[PathBuf]) -> bool {
    ExternalSlopEngine::from_name(tool_name).is_none_or(|engine| {
        files
            .iter()
            .any(|path| ecosystem.can_check(path) && engine.supports_file(path))
    })
}

fn root_ecosystems(project: &Project) -> Vec<Ecosystem> {
    let mut ecosystems: BTreeSet<Ecosystem> = project
        .manifests
        .iter()
        .map(|manifest| manifest.ecosystem)
        .collect();
    ecosystems.insert(project.ecosystem);
    ecosystems.into_iter().collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use hookah_domain::finding::fingerprint::Fingerprint;
    use hookah_domain::finding::{Finding, Location, Severity};
    use hookah_domain::toolchain::{TestSelection, Tool, Toolchain};

    use super::*;
    use crate::ports::fakes::{World, tool};
    use crate::ports::{BaselineState, ProcessOutput, ToolchainDetector};

    fn claimed_world(
        pre_edit_at: Option<std::time::SystemTime>,
        manifest: Option<crate::ports::PreEditManifest>,
        coherent: bool,
    ) -> World {
        let mut world = World::new("/r/Cargo.toml", vec![]);
        world.baseline_claim = Some(crate::ports::BaselineClaim {
            generation: "current".into(),
            pre_edit_at,
            pre_edit_manifest: manifest,
        });
        world.baseline_evidence_coherent = coherent;
        world.slop_config.mode = SlopMode::Warn;
        world.set_baseline("s", BaselineState::InProgress);
        world
    }

    #[test]
    fn stale_generation_cannot_compute_or_publish() {
        let world = claimed_world(
            Some(std::time::UNIX_EPOCH),
            Some(crate::ports::PreEditManifest::default()),
            false,
        );
        let baseline = ComputeBaseline::new(world.ports());

        let error = baseline
            .run_claimed(Path::new("/r"), "s", Some("expired"))
            .unwrap_err();

        assert_eq!(error.message(), "baseline claim is no longer current");
        assert_eq!(world.slop_project_calls.get(), 0);
        assert_eq!(world.baseline_state("s"), BaselineState::InProgress);
    }

    fn prior_reason(world: &World) -> hookah_domain::slop::ComparisonReason {
        use hookah_domain::slop::{PROJECT_SCOPE, compare};

        let filter = world.baseline_state("s").reporting_filter();
        let result = compare(
            filter.slop_prior(),
            [],
            &Default::default(),
            &world.slop_config,
            PROJECT_SCOPE,
            SlopMode::Warn,
        );
        result.diagnostics[0].0
    }

    #[test]
    fn mixed_pre_edit_epoch_publishes_partial_evidence() {
        let world = claimed_world(
            Some(std::time::UNIX_EPOCH),
            Some(crate::ports::PreEditManifest::default()),
            false,
        );
        let baseline = ComputeBaseline::new(world.ports());

        baseline
            .run_claimed(Path::new("/r"), "s", Some("current"))
            .unwrap();

        assert!(
            matches!(world.baseline_state("s"), BaselineState::Ready(baseline)
            if baseline.slop().is_some_and(|slop| !slop.population_complete))
        );
        assert_eq!(
            prior_reason(&world),
            hookah_domain::slop::ComparisonReason::Partial
        );
    }

    #[test]
    fn claim_without_pre_edit_manifest_publishes_partial_evidence() {
        let world = claimed_world(Some(std::time::UNIX_EPOCH), None, true);
        let baseline = ComputeBaseline::new(world.ports());

        baseline
            .run_claimed(Path::new("/r"), "s", Some("current"))
            .unwrap();

        assert!(
            matches!(world.baseline_state("s"), BaselineState::Ready(baseline)
            if baseline.slop().is_some_and(|slop| !slop.population_complete))
        );
        assert_eq!(
            prior_reason(&world),
            hookah_domain::slop::ComparisonReason::Partial
        );
    }

    #[test]
    fn claim_without_pre_edit_epoch_leaves_slop_baseline_absent() {
        let world = claimed_world(None, None, true);
        let baseline = ComputeBaseline::new(world.ports());

        baseline
            .run_claimed(Path::new("/r"), "s", Some("current"))
            .unwrap();

        assert!(
            matches!(world.baseline_state("s"), BaselineState::Ready(baseline) if baseline.slop().is_none())
        );
        assert_eq!(
            prior_reason(&world),
            hookah_domain::slop::ComparisonReason::Absent
        );
    }

    #[test]
    fn unclaimed_run_does_not_publish_numeric_slop_snapshot() {
        use hookah_domain::slop::{FileSlop, SlopMode};

        let mut w = World::new("/r/Cargo.toml", vec![]);
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![FileSlop {
            path: "a.rs".into(),
            sloc: 450,
            state: hookah_domain::slop::AnalysisState::Complete,
            ..Default::default()
        }];

        run(&w).unwrap();

        let BaselineState::Ready(base) = w.baseline_state("s") else {
            panic!("expected ready baseline");
        };
        assert_eq!(base.slop(), None);
        assert_eq!(
            prior_reason(&w),
            hookah_domain::slop::ComparisonReason::Absent
        );
    }

    fn world() -> World {
        let mut w = World::new(
            "/r/Cargo.toml",
            vec![
                tool("fmt", CheckKind::Format),
                tool("lint", CheckKind::Lint),
                tool("types", CheckKind::Typecheck),
                tool("arch", CheckKind::Architecture),
                tool("unused", CheckKind::Unused),
                tool("test", CheckKind::Test),
                tool("mut", CheckKind::Mutation),
            ],
        );
        let f = |kind, line| Finding::new(kind, Severity::Error, Location::line("a.rs", line), "m");
        w.findings.insert(
            "lint".into(),
            vec![f(CheckKind::Lint, 1), f(CheckKind::Lint, 2)],
        );
        w.findings
            .insert("types".into(), vec![f(CheckKind::Typecheck, 3)]);
        w.findings
            .insert("test".into(), vec![f(CheckKind::Test, 4)]);
        w
    }

    #[test]
    fn slop_alone_produces_a_baseline_with_discrete_findings_and_numeric_metrics() {
        use hookah_domain::slop::{FileSlop, SlopMode, warning};

        let mut w = World::new("/r/Cargo.toml", vec![]);
        let comment = warning(Path::new("a.rs"), 2, "slop/comment", "comment");
        let hotspot = warning(Path::new("a.rs"), 1, "slop/file-size", "large");
        w.slop_project.files = vec![FileSlop {
            path: "a.rs".into(),
            sloc: 450,
            state: hookah_domain::slop::AnalysisState::Complete,
            findings: vec![comment.clone(), hotspot.clone()],
            ..Default::default()
        }];

        assert!(run(&w).is_err());
        assert_eq!(w.slop_project_calls.get(), 0);

        w.slop_config.mode = SlopMode::Warn;
        w.baseline_claim = Some(crate::ports::BaselineClaim {
            generation: "current".into(),
            pre_edit_at: Some(std::time::UNIX_EPOCH),
            pre_edit_manifest: Some(crate::ports::PreEditManifest::default()),
        });
        ComputeBaseline::new(w.ports())
            .run_claimed(Path::new("/r"), "s", Some("current"))
            .unwrap();
        let BaselineState::Ready(base) = w.baseline_state("s") else {
            panic!("expected a ready baseline");
        };
        assert_eq!(base.count(&Fingerprint::of(&comment)), 1);
        assert_eq!(base.count(&Fingerprint::of(&hotspot)), 0);
        assert_eq!(base.slop().unwrap().file_sloc[Path::new("a.rs")], 450);
        assert_eq!(w.slop_project_calls.get(), 1);

        w.slop_fails = true;
        assert_eq!(run(&w).unwrap_err().message(), "slop: analysis failed");
        assert_eq!(
            w.baseline_state("s"),
            BaselineState::Failed("slop: analysis failed".into())
        );
    }

    fn run(w: &World) -> Result<(), PortError> {
        ComputeBaseline::new(w.ports()).run("/r".as_ref(), "s")
    }

    #[test]
    fn runs_the_static_tools_over_the_whole_project_in_order() {
        let w = world();
        run(&w).unwrap();
        assert_eq!(w.calls(), ["lint .", "types .", "arch .", "unused ."]);
    }

    #[test]
    fn stores_the_fingerprint_counts_of_static_findings() {
        let w = world();
        run(&w).unwrap();
        let BaselineState::Ready(base) = w.baseline_state("s") else {
            panic!("expected a ready baseline");
        };
        let lint = Fingerprint::from_stored("lint|a.rs||m");
        let types = Fingerprint::from_stored("typecheck|a.rs||m");
        assert_eq!(base.count(&lint), 2);
        assert_eq!(base.count(&types), 1);
        assert_eq!(base.counts().count(), 2);
    }

    #[test]
    fn any_tool_failure_fails_the_baseline() {
        for failing in ["lint", "types"] {
            let mut w = world();
            w.run_fails = vec![failing.into()];
            let err = run(&w).unwrap_err();
            assert!(err.message().contains(failing));
            assert!(
                matches!(w.baseline_state("s"), BaselineState::Failed(r) if r.contains(failing))
            );
        }
        let mut w = world();
        w.timeouts = vec!["arch".into()];
        assert!(run(&w).is_err());
        assert!(matches!(w.baseline_state("s"), BaselineState::Failed(_)));
    }

    #[test]
    fn a_missing_project_or_toolchain_fails_the_baseline() {
        let mut w = world();
        w.manifests = vec![];
        assert!(run(&w).unwrap_err().message().contains("no project"));
        assert!(matches!(w.baseline_state("s"), BaselineState::Failed(_)));
        let mut w = world();
        w.detect_fails = true;
        assert!(run(&w).unwrap_err().message().contains("detecting"));
        let mut w = world();
        w.locate_fails = true;
        assert!(run(&w).unwrap_err().message().contains("locating"));
    }

    #[test]
    fn a_project_without_static_tools_has_no_baseline() {
        let mut w = world();
        w.toolchain = hookah_domain::toolchain::Toolchain::new(vec![
            tool("fmt", CheckKind::Format),
            tool("test", CheckKind::Test),
        ]);
        let err = run(&w).unwrap_err();
        assert!(err.message().contains("no static check tools"));
        assert!(matches!(w.baseline_state("s"), BaselineState::Failed(_)));
        assert!(w.calls().is_empty());
    }

    #[test]
    fn baseline_omits_edit_only_targets_even_when_baseline_targets_are_present() {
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
        run(&w).unwrap();
        assert_eq!(
            w.expanded_calls.borrow().as_slice(),
            [("ty".into(), vec!["check".into()])]
        );
    }

    #[test]
    fn baseline_captures_external_slop_findings_alongside_native_slop() {
        use hookah_domain::slop::{FileSlop, SlopMode};

        let mut w = World::new("/r/pyproject.toml", vec![tool("pyscn", CheckKind::Slop)]);
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![FileSlop {
            path: "src/a.py".into(),
            sloc: 10,
            ..Default::default()
        }];
        let existing = Finding::new(
            CheckKind::Slop,
            Severity::Error,
            Location::line("src/a.py", 3),
            "legacy has high complexity (21)",
        )
        .with_rule("pyscn/complexity");
        w.findings.insert("pyscn".into(), vec![existing.clone()]);

        run(&w).unwrap();

        let BaselineState::Ready(base) = w.baseline_state("s") else {
            panic!("expected ready baseline");
        };
        assert_eq!(w.calls(), ["pyscn ."]);
        assert_eq!(base.count(&Fingerprint::of(&existing)), 1);
    }

    #[test]
    fn baseline_skips_external_slop_when_project_has_zero_supported_source_files() {
        use hookah_domain::slop::SlopMode;

        let mut w = World::new("/r/pyproject.toml", vec![tool("pyscn", CheckKind::Slop)]);
        w.slop_config.mode = SlopMode::Warn;
        w.parse_results.insert(
            "pyscn".into(),
            Err(PortError::new("pyscn returned malformed JSON (exit 1)")),
        );

        let result = run(&w);
        let state = w.baseline_state("s");

        assert!(result.is_ok());
        assert!(w.calls().is_empty());
        assert!(matches!(state, BaselineState::Ready(_)));
    }

    #[test]
    fn missing_static_tools_report_only_unavailable_baseline_kinds() {
        use hookah_domain::toolchain::MissingTool;
        let mut world = World::new("/r/Cargo.toml", vec![]);
        world.toolchain = world.toolchain.with_missing(vec![
            MissingTool::new("tests", CheckKind::Test, "missing test runner"),
            MissingTool::new("lint", CheckKind::Lint, "missing linter"),
        ]);

        let error = run(&world).unwrap_err();

        assert_eq!(error.to_string(), "baseline coverage unavailable for lint");
    }

    #[test]
    fn static_baseline_ignores_informational_and_nonbaseline_skip_notes() {
        use hookah_domain::toolchain::ToolNote;

        let mut world = World::new("/r/Cargo.toml", vec![tool("lint", CheckKind::Lint)]);
        world.toolchain = world.toolchain.with_notes(vec![
            ToolNote::new(CheckKind::Lint, "informational"),
            ToolNote::skipped_tool(CheckKind::Test, "test", "no tests"),
            ToolNote::skipped_tool(CheckKind::Typecheck, "types", "unavailable"),
        ]);

        run(&world).unwrap();
        let BaselineState::Ready(baseline) = world.baseline_state("s") else {
            panic!("expected ready baseline");
        };

        assert_eq!(
            baseline.uncovered_kinds().collect::<Vec<_>>(),
            [CheckKind::Typecheck]
        );
    }

    #[test]
    fn unsupported_cpp_files_do_not_mark_missing_polyscan_as_uncovered() {
        use hookah_domain::toolchain::{MissingTool, ToolNote, Toolchain};

        let project = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let files = ["main.c", "app.ts"].map(PathBuf::from);
        let mut world = World::new("/r/CMakeLists.txt", vec![]);
        world.external_slop_by_project.insert(
            (project.root.clone(), project.ecosystem),
            Ok(Toolchain::default()
                .with_missing(vec![
                    MissingTool::new("polyscan", CheckKind::Slop, "install polyscan"),
                    MissingTool::new("other", CheckKind::Lint, "install other"),
                ])
                .with_notes(vec![
                    ToolNote::new(CheckKind::Slop, "informational"),
                    ToolNote::skipped_tool(CheckKind::Lint, "other", "not available"),
                ])),
        );
        let mut uncovered = BTreeSet::new();

        ComputeBaseline::new(world.ports()).plan_ecosystem_external_slop(
            &project,
            Ecosystem::Cpp,
            &files,
            &mut RunLog::default(),
            &mut uncovered,
            &mut Vec::new(),
        );

        assert!(uncovered.is_empty());
    }

    #[test]
    fn supported_cpp_files_mark_missing_polyscan_as_uncovered() {
        use hookah_domain::toolchain::{MissingTool, Toolchain};

        let project = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let mut world = World::new("/r/CMakeLists.txt", vec![]);
        world.external_slop_by_project.insert(
            (project.root.clone(), project.ecosystem),
            Ok(Toolchain::default().with_missing(vec![MissingTool::new(
                "polyscan",
                CheckKind::Slop,
                "install polyscan",
            )])),
        );
        let mut uncovered = BTreeSet::new();

        ComputeBaseline::new(world.ports()).plan_ecosystem_external_slop(
            &project,
            Ecosystem::Cpp,
            &["main.cpp".into()],
            &mut RunLog::default(),
            &mut uncovered,
            &mut Vec::new(),
        );

        assert_eq!(uncovered, BTreeSet::from([CheckKind::Slop]));
    }

    #[test]
    fn external_slop_skip_note_marks_baseline_uncovered() {
        use hookah_domain::toolchain::{ToolNote, Toolchain};

        let project = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Node,
            manifests: vec![],
        };
        let mut world = World::new("/r/package.json", vec![]);
        world.external_slop_by_project.insert(
            (project.root.clone(), project.ecosystem),
            Ok(Toolchain::default().with_notes(vec![ToolNote::skipped_tool(
                CheckKind::Slop,
                "polyscan",
                "invalid project config",
            )])),
        );
        let mut uncovered = BTreeSet::new();

        ComputeBaseline::new(world.ports()).plan_ecosystem_external_slop(
            &project,
            Ecosystem::Node,
            &["app.ts".into()],
            &mut RunLog::default(),
            &mut uncovered,
            &mut Vec::new(),
        );

        assert_eq!(uncovered, BTreeSet::from([CheckKind::Slop]));
    }

    #[test]
    fn baseline_captures_all_external_slop_engines_in_mixed_ecosystem_repo() {
        use hookah_domain::project::Manifest;
        use hookah_domain::slop::{FileSlop, SlopMode};
        use hookah_domain::toolchain::Toolchain;

        let mut w = World::new("/r/package.json", vec![]);
        w.manifests
            .push(Manifest::from_path(Path::new("/r/pyproject.toml")).unwrap());
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![
            FileSlop {
                path: "src/app.ts".into(),
                sloc: 5,
                ..Default::default()
            },
            FileSlop {
                path: "old.py".into(),
                sloc: 5,
                ..Default::default()
            },
        ];
        w.external_slop_by_project.insert(
            ("/r".into(), Ecosystem::Node),
            Ok(Toolchain::new(vec![tool("polyscan", CheckKind::Slop)])),
        );
        w.external_slop_by_project.insert(
            ("/r".into(), Ecosystem::Python),
            Ok(Toolchain::new(vec![tool("pyscn", CheckKind::Slop)])),
        );
        let preexisting = Finding::new(
            CheckKind::Slop,
            Severity::Error,
            Location::line("old.py", 3),
            "dead code in old: unreachable_after_return",
        )
        .with_rule("pyscn/dead-code");
        w.findings.insert("pyscn".into(), vec![preexisting.clone()]);

        run(&w).unwrap();
        let state = w.baseline_state("s");

        let BaselineState::Ready(base) = state else {
            panic!("expected ready baseline");
        };
        assert_eq!(w.calls(), ["polyscan .", "pyscn ."]);
        assert_eq!(base.count(&Fingerprint::of(&preexisting)), 1);
    }

    #[test]
    fn mixed_ecosystem_baseline_suppresses_preexisting_python_finding_on_comment_edit() {
        use crate::usecases::check_session::CheckSession;
        use crate::usecases::request::StopRequest;
        use hookah_domain::project::Manifest;
        use hookah_domain::session::{ChangedLines, LineRange};
        use hookah_domain::slop::{FileSlop, SlopMode};
        use hookah_domain::toolchain::Toolchain;
        use hookah_domain::verdict::{CheckStatus, Verdict};

        let mut w = World::new("/r/package.json", vec![]);
        w.manifests
            .push(Manifest::from_path(Path::new("/r/pyproject.toml")).unwrap());
        w.slop_config.mode = SlopMode::Block;
        w.slop_project.files = vec![
            FileSlop {
                path: "src/app.ts".into(),
                sloc: 5,
                ..Default::default()
            },
            FileSlop {
                path: "old.py".into(),
                sloc: 12,
                ..Default::default()
            },
        ];
        w.external_slop_by_project.insert(
            ("/r".into(), Ecosystem::Node),
            Ok(Toolchain::new(vec![tool("polyscan", CheckKind::Slop)])),
        );
        w.external_slop_by_project.insert(
            ("/r".into(), Ecosystem::Python),
            Ok(Toolchain::new(vec![tool("pyscn", CheckKind::Slop)])),
        );
        let preexisting = Finding::new(
            CheckKind::Slop,
            Severity::Error,
            Location::line("old.py", 10),
            "dead code in old: unreachable_after_return",
        )
        .with_rule("pyscn/dead-code");
        w.findings.insert("pyscn".into(), vec![preexisting]);
        run(&w).unwrap();
        w.toolchain = Toolchain::new(vec![tool("pyscn", CheckKind::Slop)]);
        w.files = vec!["/r/old.py".into()];
        w.lines = ChangedLines::Ranges(vec![LineRange::new(1, 1).unwrap()]);
        let stop_req = StopRequest::new("/r").with_session(Some("s".into()));

        let detailed = CheckSession::new(w.ports(), 20)
            .run_detailed(&stop_req, &hookah_domain::light::CheckPolicy::assist());

        assert_eq!(detailed.outcome.verdict, Verdict::Pass);
        assert_eq!(detailed.checks[1].tool, "pyscn");
        assert_eq!(detailed.checks[1].status, CheckStatus::Pass);
        assert_eq!(detailed.checks[1].findings_count, 0);
    }

    #[test]
    fn baseline_skips_external_slop_when_external_slop_is_disabled() {
        use hookah_domain::slop::{FileSlop, SlopMode};

        let mut w = World::new("/r/pyproject.toml", vec![tool("pyscn", CheckKind::Slop)]);
        w.slop_config.mode = SlopMode::Warn;
        w.slop_config.external.enabled = false;
        w.slop_project.files = vec![FileSlop {
            path: "src/a.py".into(),
            sloc: 10,
            ..Default::default()
        }];

        let result = run(&w);

        assert!(result.is_ok());
        assert!(w.calls().is_empty());
    }

    #[test]
    fn baseline_skips_external_slop_engine_when_discovered_files_lack_supported_extensions() {
        use hookah_domain::slop::{FileSlop, SlopMode};

        let mut w = World::new("/r/pyproject.toml", vec![tool("pyscn", CheckKind::Slop)]);
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![FileSlop {
            path: "src/lib.rs".into(),
            sloc: 10,
            ..Default::default()
        }];

        let result = run(&w);

        assert!(result.is_ok());
        assert!(w.calls().is_empty());
    }

    #[test]
    fn baseline_deduplicates_shared_external_slop_engine_across_ecosystems() {
        use hookah_domain::project::Manifest;
        use hookah_domain::slop::{FileSlop, SlopMode};
        use hookah_domain::toolchain::Toolchain;

        let mut w = World::new("/r/package.json", vec![]);
        w.manifests
            .push(Manifest::from_path(Path::new("/r/Cargo.toml")).unwrap());
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![FileSlop {
            path: "src/app.ts".into(),
            sloc: 5,
            ..Default::default()
        }];
        let polyscan = Ok(Toolchain::new(vec![tool("polyscan", CheckKind::Slop)]));
        w.external_slop_by_project
            .insert(("/r".into(), Ecosystem::Node), polyscan.clone());
        w.external_slop_by_project
            .insert(("/r".into(), Ecosystem::Rust), polyscan);

        let result = run(&w);

        assert!(result.is_ok());
        assert_eq!(w.calls(), ["polyscan ."]);
    }

    struct CppTargetsDetector<'a> {
        inner: &'a World,
        cpp_targets: Vec<String>,
    }

    impl ToolchainDetector for CppTargetsDetector<'_> {
        fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
            self.inner.detect(project)
        }

        fn detect_external_slop(&self, project: &Project) -> Result<Toolchain, PortError> {
            self.inner.detect_external_slop(project)
        }

        fn select_tests(&self, _: &Project, _: &[PathBuf]) -> Result<TestSelection, PortError> {
            Ok(TestSelection::None)
        }

        fn baseline_targets(&self, project: &Project, tool: &Tool) -> Vec<String> {
            if project.ecosystem == Ecosystem::Cpp && tool.name == "polyscan" {
                self.cpp_targets.clone()
            } else {
                vec![".".into()]
            }
        }

        fn parse(
            &self,
            project: &Project,
            tool: &Tool,
            out: &ProcessOutput,
        ) -> Result<Vec<Finding>, PortError> {
            self.inner.parse(project, tool, out)
        }
    }

    #[test]
    fn baseline_skips_cpp_polyscan_when_discovery_returns_no_targets() {
        let world = World::new("/r/CMakeLists.txt", vec![tool("polyscan", CheckKind::Slop)]);
        let project = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Cpp,
            manifests: world.manifests.clone(),
        };
        let detector = CppTargetsDetector {
            inner: &world,
            cpp_targets: vec![],
        };
        let mut ports = world.ports();
        ports.detector = &detector;
        let mut planned = Vec::new();

        ComputeBaseline::new(ports).plan_ecosystem_external_slop(
            &project,
            Ecosystem::Cpp,
            &["generated/obj/a.cpp".into()],
            &mut RunLog::default(),
            &mut BTreeSet::new(),
            &mut planned,
        );

        assert!(planned.is_empty());
    }

    #[test]
    fn baseline_colocated_cmake_and_node_preserves_node_polyscan_coverage() {
        use hookah_domain::project::Manifest;
        use hookah_domain::slop::{FileSlop, SlopMode};

        // Case 1: Cpp has only generated/obj/a.cpp (0 eligible targets) alongside app.js.
        // Node polyscan baseline MUST still run.
        let mut w1 = World::new("/r/CMakeLists.txt", vec![]);
        w1.manifests
            .push(Manifest::from_path(Path::new("/r/package.json")).unwrap());
        w1.slop_config.mode = SlopMode::Warn;
        w1.slop_project.files = vec![
            FileSlop {
                path: "app.js".into(),
                sloc: 5,
                ..Default::default()
            },
            FileSlop {
                path: "generated/obj/a.cpp".into(),
                sloc: 5,
                ..Default::default()
            },
        ];
        let poly = Ok(Toolchain::new(vec![tool("polyscan", CheckKind::Slop)]));
        w1.external_slop_by_project
            .insert(("/r".into(), Ecosystem::Cpp), poly.clone());
        w1.external_slop_by_project
            .insert(("/r".into(), Ecosystem::Node), poly.clone());
        let det1 = CppTargetsDetector {
            inner: &w1,
            cpp_targets: vec![],
        };
        let mut p1 = w1.ports();
        p1.detector = &det1;
        ComputeBaseline::new(p1).run(Path::new("/r"), "s1").unwrap();
        assert_eq!(w1.calls(), ["polyscan ."]);

        // Case 2: Cpp has real a.cpp alongside app.js.
        // Node's whole-project "." invocation runs (not narrowed to only a.cpp).
        let mut w2 = World::new("/r/CMakeLists.txt", vec![]);
        w2.manifests
            .push(Manifest::from_path(Path::new("/r/package.json")).unwrap());
        w2.slop_config.mode = SlopMode::Warn;
        w2.slop_project.files = vec![
            FileSlop {
                path: "app.js".into(),
                sloc: 5,
                ..Default::default()
            },
            FileSlop {
                path: "a.cpp".into(),
                sloc: 5,
                ..Default::default()
            },
        ];
        w2.external_slop_by_project
            .insert(("/r".into(), Ecosystem::Cpp), poly.clone());
        w2.external_slop_by_project
            .insert(("/r".into(), Ecosystem::Node), poly);
        let det2 = CppTargetsDetector {
            inner: &w2,
            cpp_targets: vec!["a.cpp".into()],
        };
        let mut p2 = w2.ports();
        p2.detector = &det2;
        ComputeBaseline::new(p2).run(Path::new("/r"), "s2").unwrap();
        assert_eq!(w2.calls(), ["polyscan ."]);
    }

    #[test]
    fn baseline_runs_cpp_slop_when_file_discovery_succeeds() {
        use hookah_domain::slop::FileSlop;

        let mut world = World::new("/r/CMakeLists.txt", vec![tool("polyscan", CheckKind::Slop)]);
        world.slop_config.mode = SlopMode::Warn;
        world.slop_project.files = vec![FileSlop {
            path: "main.cpp".into(),
            sloc: 10,
            ..Default::default()
        }];

        run(&world).unwrap();

        assert_eq!(world.calls(), ["polyscan ."]);
    }

    #[test]
    fn external_slop_does_not_run_partial_baseline_specialization() {
        use crate::ports::{ProcessOutput, ToolchainDetector};
        use hookah_domain::toolchain::{
            SkippedTargets, Specialization, TestSelection, Tool, Toolchain,
        };

        struct PartialDetector;

        impl ToolchainDetector for PartialDetector {
            fn detect(&self, _: &Project) -> Result<Toolchain, PortError> {
                Ok(Toolchain::new(vec![tool("polyscan", CheckKind::Slop)]))
            }

            fn select_tests(&self, _: &Project, _: &[PathBuf]) -> Result<TestSelection, PortError> {
                Ok(TestSelection::None)
            }

            fn specialize_with_coverage(
                &self,
                _: &Project,
                tool: &Tool,
                _: &[String],
            ) -> Specialization {
                Specialization {
                    commands: vec![SpecializedTool {
                        tool: tool.clone(),
                        covered: vec!["src/a.cpp".into()],
                    }],
                    skipped: vec![SkippedTargets {
                        targets: vec!["src/b.cpp".into()],
                        reason: "cannot cover src/b.cpp".into(),
                    }],
                }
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

        let world = World::new("/r/CMakeLists.txt", vec![]);
        let project = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let mut ports = world.ports();
        ports.detector = &PartialDetector;
        let mut uncovered = BTreeSet::new();
        let mut planned = Vec::new();

        ComputeBaseline::new(ports).plan_ecosystem_external_slop(
            &project,
            Ecosystem::Cpp,
            &["src/a.cpp".into(), "src/b.cpp".into()],
            &mut RunLog::default(),
            &mut uncovered,
            &mut planned,
        );

        assert!(planned.is_empty());
        assert_eq!(uncovered, BTreeSet::from([CheckKind::Slop]));
    }

    #[test]
    fn baseline_marks_a_tool_without_specialized_commands_uncovered() {
        let mut world = World::new(
            "/r/Cargo.toml",
            vec![
                tool("lint", CheckKind::Lint),
                tool("types", CheckKind::Typecheck),
            ],
        );
        world.specialized.insert("lint".into(), vec![]);

        run(&world).unwrap();

        let BaselineState::Ready(baseline) = world.baseline_state("s") else {
            panic!("expected a ready baseline");
        };
        assert_eq!(world.calls(), ["types ."]);
        assert_eq!(
            baseline.uncovered_kinds().collect::<Vec<_>>(),
            [CheckKind::Lint]
        );
    }

    #[test]
    fn incomplete_baseline_discovery_marks_kind_uncovered_without_running_tool() {
        use crate::ports::{BaselineTargets, ProcessOutput, ToolchainDetector};
        use hookah_domain::slop::{FileSlop, SlopMode};
        use hookah_domain::toolchain::{TestSelection, Tool, Toolchain};

        struct IncompleteLintDetector<'a>(&'a World);
        impl ToolchainDetector for IncompleteLintDetector<'_> {
            fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
                self.0.detect(project)
            }
            fn select_tests(&self, _: &Project, _: &[PathBuf]) -> Result<TestSelection, PortError> {
                Ok(TestSelection::None)
            }
            fn baseline_targets_with_coverage(&self, _: &Project, tool: &Tool) -> BaselineTargets {
                BaselineTargets {
                    targets: vec!["a.cpp".into()],
                    incomplete: tool.kind == CheckKind::Lint,
                }
            }
            fn parse(
                &self,
                project: &Project,
                tool: &Tool,
                out: &ProcessOutput,
            ) -> Result<Vec<Finding>, PortError> {
                self.0.parse(project, tool, out)
            }
        }

        let mut w = World::new(
            "/r/CMakeLists.txt",
            vec![tool("clang-tidy", CheckKind::Lint)],
        );
        w.slop_config.mode = SlopMode::Warn;
        w.slop_project.files = vec![FileSlop {
            path: "a.cpp".into(),
            sloc: 5,
            ..Default::default()
        }];
        let det = IncompleteLintDetector(&w);
        let mut ports = w.ports();
        ports.detector = &det;

        ComputeBaseline::new(ports)
            .run(Path::new("/r"), "s")
            .unwrap();

        let BaselineState::Ready(base) = w.baseline_state("s") else {
            panic!("expected ready baseline");
        };
        assert!(w.calls().is_empty());
        assert_eq!(
            base.uncovered_kinds().collect::<Vec<_>>(),
            vec![CheckKind::Lint]
        );
    }

    #[test]
    fn incomplete_baseline_discovery_as_sole_tool_does_not_claim_no_static_tools() {
        use crate::ports::{BaselineTargets, ProcessOutput, ToolchainDetector};
        use hookah_domain::slop::SlopMode;
        use hookah_domain::toolchain::{TestSelection, Tool, Toolchain};

        struct IncompleteSoleLint<'a>(&'a World);
        impl ToolchainDetector for IncompleteSoleLint<'_> {
            fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
                self.0.detect(project)
            }
            fn select_tests(&self, _: &Project, _: &[PathBuf]) -> Result<TestSelection, PortError> {
                Ok(TestSelection::None)
            }
            fn baseline_targets_with_coverage(&self, _: &Project, tool: &Tool) -> BaselineTargets {
                BaselineTargets {
                    targets: vec!["a.cpp".into()],
                    incomplete: tool.kind == CheckKind::Lint,
                }
            }
            fn parse(
                &self,
                project: &Project,
                tool: &Tool,
                out: &ProcessOutput,
            ) -> Result<Vec<Finding>, PortError> {
                self.0.parse(project, tool, out)
            }
        }

        let mut w = World::new(
            "/r/CMakeLists.txt",
            vec![tool("clang-tidy", CheckKind::Lint)],
        );
        w.slop_config.mode = SlopMode::Off;
        let det = IncompleteSoleLint(&w);
        let mut ports = w.ports();
        ports.detector = &det;

        let err = ComputeBaseline::new(ports)
            .run(Path::new("/r"), "s-r7n3")
            .unwrap_err();
        let BaselineState::Failed(saved_reason) = w.baseline_state("s-r7n3") else {
            panic!("expected failed baseline state");
        };

        assert!(!saved_reason.contains("no static check tools"));
        assert!(saved_reason.contains("incomplete"));
        assert!(saved_reason.contains("lint"));
        assert_eq!(err.message(), saved_reason);
    }
}
