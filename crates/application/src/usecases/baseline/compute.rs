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
use hookah_domain::toolchain::CheckKind;

use super::probe;
use crate::error::PortError;
use crate::ports::{BaselineClaim, Ports};
use crate::usecases::request::RunLog;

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
        let slop_snapshot = self.collect_slop(&project, &mut log, &mut ran, claim);
        for kind in KINDS {
            for tool in toolchain.of_kind(kind) {
                ran = true;
                let targets = self.ports.detector.baseline_targets(&project, tool);
                log.run_tool(&self.ports, &project, Phase::Stop, tool, &targets);
            }
        }
        // Nothing to compare against would make every later finding look new.
        if !log.failures().is_empty() {
            return Err(log.failures().join("; "));
        }
        if !ran {
            return Err("the project has no static check tools".into());
        }
        let baseline = Baseline::from_findings(&log.findings);
        Ok(match slop_snapshot {
            Some(snapshot) => baseline.with_slop(snapshot),
            None => baseline,
        })
    }

    fn collect_slop(
        &self,
        project: &Project,
        log: &mut RunLog,
        ran: &mut bool,
        claim: Option<&BaselineClaim>,
    ) -> Option<hookah_domain::slop::SlopSnapshot> {
        let slop_config = self.ports.slop.config_for(project);
        if slop_config.mode == SlopMode::Off {
            return None;
        }
        let mut slop_snapshot = None;
        let mut discovered_files = Vec::new();
        let has_pre_edit_epoch = claim.is_some_and(|claim| claim.pre_edit_at.is_some());
        match self
            .ports
            .slop
            .analyze_baseline_evidence(project, &slop_config, claim)
        {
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
            self.collect_external_slop(project, &discovered_files, log, ran);
        }
        slop_snapshot
    }

    fn collect_external_slop(
        &self,
        project: &Project,
        discovered_files: &[PathBuf],
        log: &mut RunLog,
        ran: &mut bool,
    ) {
        let mut seen = BTreeSet::new();
        for ecosystem in root_ecosystems(project) {
            let eco_project = Project {
                root: project.root.clone(),
                ecosystem,
                manifests: project.manifests.clone(),
            };
            match self.ports.detector.detect_external_slop(&eco_project) {
                Ok(external) => {
                    for tool in external.of_kind(CheckKind::Slop) {
                        if !has_supported_file(&tool.name, discovered_files)
                            || !seen.insert(tool.name.clone())
                        {
                            continue;
                        }
                        *ran = true;
                        let targets = self.ports.detector.baseline_targets(&eco_project, tool);
                        log.run_tool(&self.ports, &eco_project, Phase::Stop, tool, &targets);
                    }
                }
                Err(err) => log.fail(format!("detecting external slop: {err}")),
            }
        }
    }
}

fn has_supported_file(tool_name: &str, files: &[PathBuf]) -> bool {
    ExternalSlopEngine::from_name(tool_name)
        .is_none_or(|engine| files.iter().any(|path| engine.supports_file(path)))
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

    use super::*;
    use crate::ports::BaselineState;
    use crate::ports::fakes::{World, tool};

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
}
