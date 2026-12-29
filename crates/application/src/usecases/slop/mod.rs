//! On-demand native and external sloppiness analysis.

mod external;

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hookah_domain::finding::Finding;
use hookah_domain::light::CheckPolicy;
use hookah_domain::path::{normalize, slashed};
use hookah_domain::project::{Ecosystem, Manifest, Project, locate_project};
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::slop::{
    EvidenceVector, ExternalSlopReport, NativeEvidence, PROJECT_SCOPE, ProjectSlop, SlopConfig,
    SlopMode, clone_findings, compare, is_hotspot_rule,
};

use self::external::ExternalTarget;
use super::baseline::lookup;
use crate::ports::SlopTarget;
use crate::{PortError, Ports};

pub use hookah_domain::slop::FileEvidenceRow as FileAudit;

#[derive(Debug, Clone, Default)]
pub struct SlopRequest {
    pub root: PathBuf,
    pub paths: Vec<PathBuf>,
    pub changed: bool,
    pub fail_on_regression: bool,
    pub session: Option<String>,
    pub policy: CheckPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlopSelection {
    pub mode: &'static str,
    pub selected_paths: Vec<PathBuf>,
    pub peer_universe: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SlopAudit {
    pub root: PathBuf,
    pub scope: &'static str,
    pub changed_only: bool,
    pub selection: SlopSelection,
    pub evidence: EvidenceVector,
    pub files: Vec<FileAudit>,
    pub findings: Vec<Finding>,
    pub external: Vec<ExternalSlopReport>,
    pub gate_failures: Vec<String>,
    pub diagnostics: Vec<String>,
}

/// Resolves each file's nearest owning project (caching candidate manifests per parent directory
/// so co-located manifests select the right ecosystem per file extension regardless of visitation
/// order) and classifies the file using that project's relative path and resolved configuration.
/// Shared by `AuditSlop`, stop-phase slop, and `ComputeBaseline` so nested projects never lose
/// explicit test roles.
pub(crate) struct ProjectRoleClassifier<'a> {
    ports: &'a Ports<'a>,
    fallback: &'a Project,
    manifests_by_dir: RefCell<BTreeMap<PathBuf, Vec<Manifest>>>,
}

impl<'a> ProjectRoleClassifier<'a> {
    pub(crate) fn new(ports: &'a Ports<'a>, fallback: &'a Project) -> Self {
        Self {
            ports,
            fallback,
            manifests_by_dir: RefCell::new(BTreeMap::new()),
        }
    }

    pub(crate) fn is_test(&self, rel: &Path) -> bool {
        let abs = self.fallback.root.join(rel);
        let dir = abs.parent().unwrap_or(&self.fallback.root).to_path_buf();
        let owner = {
            let mut cache = self.manifests_by_dir.borrow_mut();
            let manifests = cache
                .entry(dir)
                .or_insert_with(|| self.ports.locator.manifests_above(&abs).unwrap_or_default());
            locate_project(&abs, manifests).unwrap_or_else(|| self.fallback.clone())
        };
        self.ports
            .detector
            .classify(&owner, &abs, &ChangedLines::All)
            == FileRole::Test
    }
}

pub struct AuditSlop<'a> {
    ports: Ports<'a>,
}

impl<'a> AuditSlop<'a> {
    pub fn new(ports: Ports<'a>) -> Self {
        Self { ports }
    }

    pub fn run(&self, request: &SlopRequest) -> Result<SlopAudit, PortError> {
        let anchor = request.root.join(".hookah");
        let manifests = self.ports.locator.manifests_above(&anchor)?;
        let project = match locate_project(&anchor, &manifests) {
            Some(project) if project.root == request.root => project,
            nearest => Project {
                root: request.root.clone(),
                ecosystem: nearest.map_or(Ecosystem::Rust, |project| project.ecosystem),
                manifests: Vec::new(),
            },
        };
        let (mut config, mut diagnostics) = self.ports.slop.config_with_warnings(&project);
        if config.mode == SlopMode::Off {
            config.mode = SlopMode::Warn;
        }
        let measurement = if request.changed {
            self.changed(&project, &config)?
        } else {
            self.selected(&project, &request.paths, &config)?
        };
        let (gate_failures, gate_diagnostics) = self.gate(request, &project, &config, &measurement);
        diagnostics.extend(gate_diagnostics);
        let external = external::run_external(
            &self.ports,
            &project,
            &measurement.external_targets,
            &measurement.discovered_files,
        );
        let scope = if request.changed {
            "changed"
        } else if request.paths.is_empty() {
            "project"
        } else {
            "path"
        };
        let selection = SlopSelection {
            mode: scope,
            selected_paths: measurement.selected_paths(),
            peer_universe: measurement.peer_universe,
        };
        let (evidence, files, findings) = measurement.present(&config);
        Ok(SlopAudit {
            root: project.root,
            scope,
            changed_only: request.changed,
            selection,
            evidence,
            files,
            findings,
            external,
            gate_failures,
            diagnostics,
        })
    }

    fn gate(
        &self,
        request: &SlopRequest,
        project: &Project,
        config: &SlopConfig,
        measurement: &Measurement,
    ) -> (Vec<String>, Vec<String>) {
        if !request.fail_on_regression {
            return (Vec::new(), Vec::new());
        }
        let filter =
            lookup(&self.ports, project, request.session.as_deref(), false).reporting_filter();
        let scope = if request.paths.is_empty() {
            PROJECT_SCOPE
        } else {
            "path:production"
        };
        let comparison = compare(
            filter.slop_prior(),
            measurement.files(),
            &measurement.native,
            config,
            scope,
            SlopMode::Block,
        );
        let failures = request
            .policy
            .apply_finding_waivers(Some("hookah-slop"), comparison.findings)
            .into_iter()
            .map(|finding| format!("{}: {}", finding.location, finding.message))
            .collect();
        let diagnostics = comparison
            .diagnostics
            .into_iter()
            .map(|(reason, path)| match path {
                Some(path) => format!(
                    "slop comparison skipped for {}: {}",
                    path.display(),
                    reason.message()
                ),
                None => format!("slop comparison skipped: {}", reason.message()),
            })
            .collect();
        (failures, diagnostics)
    }

    fn changed(&self, project: &Project, config: &SlopConfig) -> Result<Measurement, PortError> {
        let touched: BTreeSet<_> = self
            .ports
            .changes
            .changed_files(&project.root)?
            .into_iter()
            .filter_map(|file| {
                normalize(&project.root.join(file))
                    .strip_prefix(&project.root)
                    .ok()
                    .map(Path::to_path_buf)
            })
            .collect();
        let (report, native) = if touched.is_empty() {
            Default::default()
        } else {
            self.analyze_project_evidence_classified(project, config)?
        };
        Ok(Measurement {
            report,
            native,
            external_targets: touched.iter().cloned().map(ExternalTarget::File).collect(),
            selected: Some(touched),
            peer_universe: "project",
            ..Measurement::default()
        })
    }

    fn selected(
        &self,
        project: &Project,
        paths: &[PathBuf],
        config: &SlopConfig,
    ) -> Result<Measurement, PortError> {
        let targets = paths
            .iter()
            .map(|path| self.ports.slop.resolve_target(&project.root, path))
            .collect::<Result<Vec<_>, _>>()?;
        let external_targets = if targets.is_empty() {
            vec![ExternalTarget::Dir(PathBuf::from("."))]
        } else {
            targets
                .iter()
                .map(|target| match target {
                    SlopTarget::File { path, .. } => ExternalTarget::File(path.clone()),
                    SlopTarget::Directory(path) => ExternalTarget::Dir(path.clone()),
                })
                .collect()
        };
        if let [SlopTarget::File { path, is_test }] = targets.as_slice() {
            let classifier = ProjectRoleClassifier::new(&self.ports, project);
            let effective_is_test = *is_test || classifier.is_test(path);
            let (file, native) =
                self.ports
                    .slop
                    .analyze_file_evidence(project, path, effective_is_test, config)?;
            let (production_clones, test_clones) = if file.is_test {
                (Vec::new(), file.clones.clone())
            } else {
                (file.clones.clone(), Vec::new())
            };
            return Ok(Measurement {
                selected: Some(BTreeSet::from([file.path.clone()])),
                peer_universe: "local",
                report: ProjectSlop {
                    files: vec![file],
                    production_clones,
                    test_clones,
                    ..ProjectSlop::default()
                },
                native,
                external_targets,
                ..Measurement::default()
            });
        }
        let (report, native) = self.analyze_project_evidence_classified(project, config)?;
        let discovered_files = report.files.iter().map(|file| file.path.clone()).collect();
        let selected = (!targets.is_empty()).then(|| {
            report
                .files
                .iter()
                .filter(|file| {
                    targets.iter().any(|target| match target {
                        SlopTarget::File { path, .. } => file.path == *path,
                        SlopTarget::Directory(path) => file.path.starts_with(path),
                    })
                })
                .map(|file| file.path.clone())
                .collect()
        });
        Ok(Measurement {
            report,
            native,
            selected,
            peer_universe: "project",
            external_targets,
            discovered_files,
        })
    }

    fn analyze_project_evidence_classified(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        let classifier = ProjectRoleClassifier::new(&self.ports, project);
        self.ports
            .slop
            .analyze_project_evidence_with_roles(project, config, &|rel| classifier.is_test(rel))
    }
}

#[derive(Default)]
struct Measurement {
    report: ProjectSlop,
    native: NativeEvidence,
    selected: Option<BTreeSet<PathBuf>>,
    peer_universe: &'static str,
    external_targets: Vec<ExternalTarget>,
    discovered_files: Vec<PathBuf>,
}

impl Measurement {
    fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected
            .as_ref()
            .map(|paths| paths.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn files(&self) -> impl Iterator<Item = &hookah_domain::slop::FileSlop> {
        self.report.files.iter().filter(|file| {
            self.selected
                .as_ref()
                .is_none_or(|paths| paths.contains(&file.path))
        })
    }

    fn present(&self, config: &SlopConfig) -> (EvidenceVector, Vec<FileAudit>, Vec<Finding>) {
        let selected = self.selected.as_ref();
        let mut evidence =
            EvidenceVector::from_project(&self.report, &self.native, config, selected);
        let mut findings: Vec<_> = self
            .files()
            .flat_map(|file| {
                file.findings
                    .iter()
                    .filter(|finding| {
                        let rule = finding.rule.as_deref();
                        rule != Some("slop/duplication")
                            && (config.rules.complexity || !is_hotspot_rule(rule))
                    })
                    .cloned()
            })
            .collect();
        if config.rules.duplication {
            findings.extend(clone_findings(&self.report.production_clones, selected));
            findings.extend(clone_findings(&self.report.test_clones, selected));
        }
        findings.sort_by(|a, b| {
            (&a.location.path, a.location.line, &a.rule).cmp(&(
                &b.location.path,
                b.location.line,
                &b.rule,
            ))
        });
        let mut counts = std::collections::BTreeMap::new();
        for finding in &findings {
            *counts.entry(&finding.location.path).or_insert(0) += 1;
        }
        let mut production_findings = 0usize;
        let mut test_findings = 0usize;
        let mut files: Vec<_> = self
            .files()
            .map(|file| {
                let mut row = FileAudit::measure(file, self.native.get(&file.path), config);
                row.findings = counts.get(&file.path).copied().unwrap_or_default();
                if row.is_test {
                    test_findings += row.findings;
                } else {
                    production_findings += row.findings;
                }
                row
            })
            .collect();
        evidence.set_role_findings(production_findings, test_findings);
        files.sort_by_cached_key(|file| (Reverse(file.metric_rank()), slashed(&file.path)));
        (evidence, files, findings)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::ports::fakes::{World, tool};
    use hookah_domain::slop::{
        AnalysisState, BodyShape, CloneGroup, CloneMeasurement, CloneMember, EvidenceStatus,
        FileSlop, FunctionMetrics, HandlerBreadth, HandlerSite, NativeFileEvidence, SlopProfile,
        SourceObservations, warning,
    };
    use hookah_domain::toolchain::{CheckKind, Toolchain};

    fn request() -> SlopRequest {
        SlopRequest {
            root: "/r".into(),
            ..SlopRequest::default()
        }
    }

    fn file(path: &str, sloc: u32) -> FileSlop {
        FileSlop {
            path: path.into(),
            sloc,
            state: AnalysisState::Complete,
            ..FileSlop::default()
        }
    }

    fn native_review(path: &str) -> NativeEvidence {
        NativeEvidence::from([(
            path.into(),
            NativeFileEvidence {
                language: Some("rust"),
                structure_state: AnalysisState::Complete,
                duplication: CloneMeasurement {
                    state: AnalysisState::Complete,
                    duplicated_lines: 8,
                    ..Default::default()
                },
                observations: SourceObservations {
                    handlers: vec![HandlerSite {
                        line: 3,
                        breadth: HandlerBreadth::Broad,
                        body: BodyShape::Empty,
                    }],
                    ..Default::default()
                },
            },
        )])
    }

    fn world() -> World {
        let mut world = World::new("/r/Cargo.toml", vec![]);
        let mut source = file("src/new.rs", 40);
        source.functions.push(FunctionMetrics {
            name: "dispatch".into(),
            start_line: 2,
            sloc: 28,
            cc: 13,
            ..FunctionMetrics::default()
        });
        source.duplicated_lines = 8;
        source.findings = vec![
            warning(&source.path, 9, "slop/duplication", "File-local finding"),
            warning(&source.path, 2, "slop/complexity", "Analyzer hotspot"),
            warning(&source.path, 1, "slop/comment-banner", "Banner comment"),
        ];
        let mut peer = file("src/peer.rs", 80);
        peer.duplicated_lines = 8;
        let members = [&source, &peer]
            .into_iter()
            .map(|file| CloneMember {
                path: file.path.clone(),
                start_line: 9,
                end_line: 16,
                token_count: 100,
                line_count: 8,
            })
            .collect();
        world.slop_project = ProjectSlop {
            files: vec![file("src/z.rs", 20), peer, file("src/a.rs", 20), source],
            production_clones: vec![CloneGroup {
                id: "clone-1".into(),
                token_count: 100,
                members,
            }],
            production_duplicated_lines: 16,
            ..ProjectSlop::default()
        };
        world
    }

    #[test]
    fn whole_project_orders_file_rows_and_reports_each_clone_member_once() {
        let world = world();
        let audit = AuditSlop::new(world.ports()).run(&request()).unwrap();

        assert_eq!(audit.evidence.summary().structural_excess, 3);
        assert_eq!(audit.evidence.summary().duplicated_lines, 16);
        let files: Vec<_> = audit.files.iter().map(|file| file.path.as_path()).collect();
        assert_eq!(
            files,
            ["src/new.rs", "src/peer.rs", "src/a.rs", "src/z.rs"].map(Path::new)
        );
        assert_eq!(audit.files[0].max_cc, Some(13));
        assert_eq!(audit.files[0].findings, 3);
        let findings: Vec<_> = audit
            .findings
            .iter()
            .map(|finding| {
                (
                    &finding.location.path,
                    finding.location.line,
                    finding.rule.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            findings,
            [
                (
                    &PathBuf::from("src/new.rs"),
                    Some(1),
                    Some("slop/comment-banner")
                ),
                (
                    &PathBuf::from("src/new.rs"),
                    Some(2),
                    Some("slop/complexity")
                ),
                (
                    &PathBuf::from("src/new.rs"),
                    Some(9),
                    Some("slop/duplication")
                ),
                (
                    &PathBuf::from("src/peer.rs"),
                    Some(9),
                    Some("slop/duplication")
                ),
            ]
        );
        assert!(audit.findings[2].message.contains("src/peer.rs:9"));
        assert_eq!(
            world.slop_analyzed_projects.borrow()[0].manifests,
            world.manifests
        );
    }

    #[test]
    fn changed_audit_skips_analysis_on_a_clean_worktree() {
        let world = world();
        let request = SlopRequest {
            changed: true,
            ..request()
        };

        let audit = AuditSlop::new(world.ports()).run(&request).unwrap();

        assert!(audit.changed_only);
        assert!(!audit.evidence.partial());
        assert_eq!(
            audit.evidence.structural.coverage.status,
            EvidenceStatus::Empty
        );
        assert!(audit.files.is_empty() && audit.findings.is_empty());
        assert_eq!(world.slop_project_calls.get(), 0);
    }

    #[test]
    fn file_rows_break_ties_by_the_emitted_path_string() {
        let mut world = world();
        world.slop_project.files = vec![file("src/alpha/z.rs", 20), file("src/alpha-2.rs", 20)];
        let audit = AuditSlop::new(world.ports()).run(&request()).unwrap();
        let paths: Vec<_> = audit.files.iter().map(|row| slashed(&row.path)).collect();
        assert_eq!(paths, ["src/alpha-2.rs", "src/alpha/z.rs"]);
    }

    #[test]
    fn changed_audit_measures_only_touched_files_but_retains_cross_file_clones() {
        let mut world = world();
        world.slop_native = native_review("src/new.rs");
        world.files = ["/r/src/./new.rs", "src/new.rs", "../outside.rs"]
            .map(PathBuf::from)
            .to_vec();
        let request = SlopRequest {
            changed: true,
            ..request()
        };

        let audit = AuditSlop::new(world.ports()).run(&request).unwrap();

        assert_eq!(audit.evidence.summary().duplicated_lines, 8);
        assert_eq!(audit.evidence.summary().review_sites, 1);
        assert_eq!(audit.selection.peer_universe, "project");
        assert_eq!(audit.selection.selected_paths, [Path::new("src/new.rs")]);
        assert_eq!(audit.evidence.summary().structural_excess, 3);
        assert_eq!(audit.files.len(), 1);
        assert_eq!(audit.files[0].path, Path::new("src/new.rs"));
        assert_eq!(audit.findings.len(), 3);
        assert!(
            audit
                .findings
                .iter()
                .all(|f| f.location.path == Path::new("src/new.rs"))
        );
        assert!(audit.findings[2].message.contains("src/peer.rs:9"));
        assert_eq!(world.slop_project_calls.get(), 1);
    }

    #[test]
    fn changed_audit_sends_only_touched_files_to_external_analysis() {
        let mut world = world();
        world.files = vec!["src/new.rs".into()];
        world.toolchain = Toolchain::new(vec![tool("polyscan", CheckKind::Slop)]);
        let request = SlopRequest {
            changed: true,
            ..request()
        };

        let audit = AuditSlop::new(world.ports()).run(&request).unwrap();

        assert_eq!(
            world.calls(),
            [format!(
                "polyscan {}",
                Path::new("src").join("new.rs").display()
            )]
        );
        assert_eq!(audit.external.len(), 1);
    }

    #[test]
    fn a_single_file_uses_the_file_analyzer_and_honors_its_test_role() {
        let mut world = world();
        let mut source = world.slop_project.files[3].clone();
        source.is_test = true;
        world.slop_targets.insert(
            "/r/src/new.rs".into(),
            SlopTarget::File {
                path: source.path.clone(),
                is_test: true,
            },
        );
        world.slop_files.insert(source.path.clone(), source.clone());
        let request = SlopRequest {
            paths: vec!["/r/src/new.rs".into()],
            ..request()
        };

        let audit = AuditSlop::new(world.ports()).run(&request).unwrap();

        assert_eq!(
            audit.evidence.structural.coverage.status,
            EvidenceStatus::Empty
        );
        assert_eq!(audit.files.len(), 1);
        assert!(audit.files[0].is_test);
        assert_eq!(audit.files[0].findings, 2);
        assert_eq!(audit.evidence.summary().test.findings_count, 2);
        assert_eq!(audit.selection.peer_universe, "local");
        assert_eq!(audit.selection.selected_paths, [Path::new("src/new.rs")]);
        assert_eq!(world.slop_project_calls.get(), 0);
        assert_eq!(*world.slop_file_calls.borrow(), vec![(source.path, true)]);
    }

    #[test]
    fn single_file_audit_preserves_native_review_and_production_clone_findings() {
        let mut world = world();
        let mut source = world.slop_project.files[3].clone();
        source.clones = world.slop_project.production_clones.clone();
        world.slop_native = native_review("src/new.rs");
        world.slop_targets.insert(
            source.path.clone(),
            SlopTarget::File {
                path: source.path.clone(),
                is_test: false,
            },
        );
        world.slop_files.insert(source.path.clone(), source);
        let request = SlopRequest {
            paths: vec!["src/new.rs".into()],
            ..request()
        };

        let audit = AuditSlop::new(world.ports()).run(&request).unwrap();

        assert_eq!(audit.evidence.summary().review_sites, 1);
        assert_eq!(audit.evidence.summary().production.findings_count, 3);
        assert_eq!(audit.evidence.duplication.clone_groups, 1);
        assert_eq!(audit.findings[2].rule.as_deref(), Some("slop/duplication"));
    }

    #[test]
    fn single_file_audit_reports_test_clone_findings_in_the_test_role() {
        let mut world = world();
        let mut source = world.slop_project.files[3].clone();
        source.is_test = true;
        source.clones = world.slop_project.production_clones.clone();
        world.slop_targets.insert(
            source.path.clone(),
            SlopTarget::File {
                path: source.path.clone(),
                is_test: true,
            },
        );
        world.slop_files.insert(source.path.clone(), source);
        let request = SlopRequest {
            paths: vec!["src/new.rs".into()],
            ..request()
        };

        let audit = AuditSlop::new(world.ports()).run(&request).unwrap();

        assert_eq!(audit.evidence.summary().test.findings_count, 3);
        assert_eq!(audit.evidence.summary().production.findings_count, 0);
        assert_eq!(audit.findings[2].rule.as_deref(), Some("slop/duplication"));
    }

    #[test]
    fn explicit_audit_reenables_off_mode_and_preserves_the_remaining_config() {
        let mut world = world();
        world.slop_config = SlopConfig::for_profile(SlopProfile::Strict);
        world.slop_config.mode = SlopMode::Off;
        world.slop_config.thresholds.max_cc = 9;
        world.slop_config.rules.duplication = false;

        let audit = AuditSlop::new(world.ports()).run(&request()).unwrap();

        let expected = SlopConfig {
            mode: SlopMode::Warn,
            ..world.slop_config.clone()
        };
        assert_eq!(*world.slop_configs_used.borrow(), [expected]);
        assert!(
            audit
                .findings
                .iter()
                .any(|f| f.rule.as_deref() == Some("slop/complexity"))
        );
        assert!(
            audit
                .findings
                .iter()
                .all(|f| f.rule.as_deref() != Some("slop/duplication"))
        );
    }

    #[test]
    fn scoped_audit_uses_the_requested_root_with_the_ancestor_ecosystem() {
        let mut world = World::new("/r/package.json", vec![]);
        world.slop_config.mode = SlopMode::Block;
        let request = SlopRequest {
            root: "/r/packages/lib".into(),
            ..request()
        };

        let audit = AuditSlop::new(world.ports()).run(&request).unwrap();

        assert_eq!(audit.root, request.root);
        let projects = world.slop_analyzed_projects.borrow();
        assert_eq!(projects[0].ecosystem, Ecosystem::Node);
        assert!(projects[0].manifests.is_empty());
        assert_eq!(world.slop_configs_used.borrow()[0].mode, SlopMode::Block);
    }

    #[test]
    fn multiple_targets_select_a_file_and_directory_without_counting_test_clones() {
        let mut world = world();
        let mut test = file("tests/dispatch.rs", 20);
        test.is_test = true;
        test.duplicated_lines = 20;
        world.slop_project.files.push(test);
        world.slop_targets.extend([
            (
                "src/new.rs".into(),
                SlopTarget::File {
                    path: "src/new.rs".into(),
                    is_test: false,
                },
            ),
            ("tests".into(), SlopTarget::Directory("tests".into())),
        ]);
        world.slop_config.rules.complexity = false;
        let request = SlopRequest {
            paths: vec!["src/new.rs".into(), "tests".into()],
            ..request()
        };

        let audit = AuditSlop::new(world.ports()).run(&request).unwrap();

        assert_eq!(
            audit
                .files
                .iter()
                .map(|file| file.path.as_path())
                .collect::<Vec<_>>(),
            [Path::new("tests/dispatch.rs"), Path::new("src/new.rs")]
        );
        assert_eq!(audit.evidence.duplication.counts.duplicated_lines, 8);
        assert_eq!(audit.evidence.duplication.clone_groups, 1);
        assert!(
            audit
                .findings
                .iter()
                .all(|finding| !hookah_domain::slop::is_hotspot_rule(finding.rule.as_deref()))
        );
        assert_eq!(world.slop_project_calls.get(), 1);
        assert!(world.slop_file_calls.borrow().is_empty());
    }

    #[test]
    fn regression_gate_requires_comparable_session_evidence() {
        use crate::ports::BaselineState;
        use hookah_domain::finding::baseline::Baseline;
        use hookah_domain::slop::snapshot_from_project;

        let world = world();
        let request = SlopRequest {
            fail_on_regression: true,
            session: Some("s".into()),
            ..request()
        };
        let audit = AuditSlop::new(world.ports());
        let absent = audit.run(&request).unwrap();
        assert!(absent.gate_failures.is_empty());
        assert!(absent.diagnostics[0].contains("Absent"));

        let before = snapshot_from_project(
            &ProjectSlop::default(),
            &Default::default(),
            &world.slop_config,
        );
        world.set_baseline(
            "s",
            BaselineState::Ready(Baseline::default().with_slop(before)),
        );
        let compared = audit.run(&request).unwrap();
        assert_eq!(compared.gate_failures.len(), 1);
        assert!(compared.gate_failures[0].contains("cyclomatic complexity 13"));
    }

    #[test]
    fn project_role_classifier_handles_colocated_manifests_in_both_visitation_orders() {
        use crate::ports::{ProcessOutput, ToolchainDetector};
        use hookah_domain::toolchain::{TestSelection, Tool, Toolchain};

        struct EcoAwareClassifier;
        impl ToolchainDetector for EcoAwareClassifier {
            fn detect(&self, _: &Project) -> Result<Toolchain, PortError> {
                Ok(Toolchain::default())
            }
            fn classify(&self, project: &Project, file: &Path, _: &ChangedLines) -> FileRole {
                if project.ecosystem == Ecosystem::Cpp && file.ends_with("t.cpp") {
                    FileRole::Test
                } else {
                    FileRole::Source
                }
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
                Ok(Vec::new())
            }
        }

        let mut world = World::new("/r/package.json", vec![]);
        world
            .manifests
            .push(Manifest::from_path(Path::new("/r/sub/package.json")).unwrap());
        world
            .manifests
            .push(Manifest::from_path(Path::new("/r/sub/CMakeLists.txt")).unwrap());
        let detector = EcoAwareClassifier;
        let mut ports = world.ports();
        ports.detector = &detector;
        let root_proj = Project {
            root: "/r".into(),
            ecosystem: Ecosystem::Node,
            manifests: vec![],
        };

        // Order 1: a.js before t.cpp
        let c1 = ProjectRoleClassifier::new(&ports, &root_proj);
        assert!(!c1.is_test(Path::new("sub/a.js")));
        assert!(c1.is_test(Path::new("sub/t.cpp")));

        // Order 2: t.cpp before z.js
        let c2 = ProjectRoleClassifier::new(&ports, &root_proj);
        assert!(c2.is_test(Path::new("sub/t.cpp")));
        assert!(!c2.is_test(Path::new("sub/z.js")));
    }
}
