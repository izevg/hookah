//! On-demand sloppiness analysis and optional score gates.

mod external;

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hookah_domain::finding::Finding;
use hookah_domain::path::normalize;
use hookah_domain::project::{Ecosystem, Manifest, Project, locate_project};
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::slop::{
    ExternalSlopReport, FileSlop, ProjectSlop, SlopConfig, SlopMode, SlopScore, SlopThresholds,
    clone_findings, hotspot_findings, index_regression_notice, is_hotspot_rule, score_file,
    score_project,
};

use self::external::ExternalTarget;
use crate::ports::SlopTarget;
use crate::{PortError, Ports};

#[derive(Debug, Clone, Default)]
pub struct SlopRequest {
    pub root: PathBuf,
    pub paths: Vec<PathBuf>,
    pub changed: bool,
    pub max_score: Option<u8>,
    pub fail_on_regression: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAudit {
    pub path: PathBuf,
    pub score: u8,
    pub sloc: u32,
    pub max_cc: u32,
    pub findings: usize,
    pub is_test: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SlopAudit {
    pub root: PathBuf,
    pub changed_only: bool,
    pub score: SlopScore,
    pub files: Vec<FileAudit>,
    pub findings: Vec<Finding>,
    pub external: Vec<ExternalSlopReport>,
    pub previous_index: Option<u8>,
    pub gate_failures: Vec<String>,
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
        let mut config = self.ports.slop.config_for(&project);
        if config.mode == SlopMode::Off {
            config.mode = SlopMode::Warn;
        }
        let (score, mut files, mut findings, external_targets, discovered_files) =
            if request.changed {
                self.changed(&project, &config)?
            } else {
                self.selected(&project, &request.paths, &config)?
            };
        let external =
            external::run_external(&self.ports, &project, &external_targets, &discovered_files);
        files.sort_by(|a, b| {
            (Reverse(a.score), Reverse(a.sloc), &a.path).cmp(&(
                Reverse(b.score),
                Reverse(b.sloc),
                &b.path,
            ))
        });
        findings.sort_by(|a, b| {
            (&a.location.path, a.location.line, &a.rule).cmp(&(
                &b.location.path,
                b.location.line,
                &b.rule,
            ))
        });
        let previous_index = self
            .ports
            .statuses
            .latest(&project.root)
            .and_then(|record| record.status.slop_index);
        let gate_failures = gate_failures(request, score.index, previous_index, &config.thresholds);
        Ok(SlopAudit {
            root: project.root,
            changed_only: request.changed,
            score,
            files,
            findings,
            external,
            previous_index,
            gate_failures,
        })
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
        let measured = if touched.is_empty() {
            ProjectSlop::default()
        } else {
            self.analyze_project_classified(project, config)?
        };
        let external_targets = touched.iter().cloned().map(ExternalTarget::File).collect();
        let (score, files, findings) = measure_project(measured, Some(&touched), config);
        Ok((score, files, findings, external_targets, Vec::new()))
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
            let file = self
                .ports
                .slop
                .analyze_file(project, path, effective_is_test, config)?;
            let score = score_file(&file, &config.thresholds);
            let row = file_row(&file, score.index, file.findings.len());
            return Ok((
                score,
                vec![row],
                file.findings,
                external_targets,
                Vec::new(),
            ));
        }
        let measured = self.analyze_project_classified(project, config)?;
        let discovered_files: Vec<PathBuf> = measured
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect();
        let touched = (!targets.is_empty()).then(|| {
            measured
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
        let (score, files, findings) = measure_project(measured, touched.as_ref(), config);
        Ok((score, files, findings, external_targets, discovered_files))
    }

    fn analyze_project_classified(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<ProjectSlop, PortError> {
        let classifier = ProjectRoleClassifier::new(&self.ports, project);
        self.ports
            .slop
            .analyze_project_with_roles(project, config, &|rel| classifier.is_test(rel))
    }
}

type Measurement = (
    SlopScore,
    Vec<FileAudit>,
    Vec<Finding>,
    Vec<ExternalTarget>,
    Vec<PathBuf>,
);

fn measure_project(
    mut measured: ProjectSlop,
    touched: Option<&BTreeSet<PathBuf>>,
    config: &SlopConfig,
) -> (SlopScore, Vec<FileAudit>, Vec<Finding>) {
    if let Some(touched) = touched {
        measured.files.retain(|file| touched.contains(&file.path));
        measured
            .production_clones
            .retain(|group| group.members.iter().any(|m| touched.contains(&m.path)));
        measured.production_duplicated_lines = measured
            .files
            .iter()
            .filter(|file| !file.is_test)
            .fold(0_u32, |total, file| {
                total.saturating_add(file.duplicated_lines)
            });
    }
    let score = score_project(&measured, &config.thresholds);
    let mut findings = Vec::new();
    if config.rules.duplication {
        findings.extend(clone_findings(&measured.production_clones, touched));
    }
    for file in &mut measured.files {
        if config.rules.complexity {
            findings.extend(hotspot_findings(file, &config.thresholds, None));
        }
        findings.extend(file.findings.drain(..).filter(|finding| {
            let rule = finding.rule.as_deref();
            !is_hotspot_rule(rule) && rule != Some("slop/duplication")
        }));
    }
    let mut counts = BTreeMap::new();
    for finding in &findings {
        *counts.entry(&finding.location.path).or_insert(0) += 1;
    }
    let files = measured
        .files
        .iter()
        .map(|file| {
            file_row(
                file,
                score_file(file, &config.thresholds).index,
                counts.get(&file.path).copied().unwrap_or(0),
            )
        })
        .collect();
    (score, files, findings)
}

fn file_row(file: &FileSlop, score: u8, findings: usize) -> FileAudit {
    FileAudit {
        path: file.path.clone(),
        score,
        sloc: file.sloc,
        max_cc: file
            .functions
            .iter()
            .map(|function| function.cc)
            .max()
            .unwrap_or(0),
        findings,
        is_test: file.is_test,
    }
}

fn gate_failures(
    request: &SlopRequest,
    index: u8,
    previous: Option<u8>,
    thresholds: &SlopThresholds,
) -> Vec<String> {
    let mut failures = Vec::new();
    if let Some(limit) = request.max_score
        && index > limit
    {
        failures.push(format!(
            "Sloppiness index {index} exceeds --max-score {limit}"
        ));
    }
    if request.fail_on_regression
        && let Some(prev) = previous
        && let Some(message) = index_regression_notice(prev, index, thresholds)
    {
        failures.push(message);
    }
    failures
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::ports::StatusStore;
    use crate::ports::fakes::World;
    use hookah_domain::session::Phase;
    use hookah_domain::slop::{CloneGroup, CloneMember, FunctionMetrics, SlopProfile, warning};
    use hookah_domain::status::Status;
    use hookah_domain::verdict::Verdict;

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
            ..FileSlop::default()
        }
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

        assert_eq!(
            audit.score,
            score_project(&world.slop_project, &world.slop_config.thresholds)
        );
        let files: Vec<_> = audit.files.iter().map(|file| file.path.as_path()).collect();
        assert_eq!(
            files,
            ["src/new.rs", "src/peer.rs", "src/a.rs", "src/z.rs"].map(Path::new)
        );
        assert_eq!(audit.files[0].max_cc, 13);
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
        assert!(!audit.score.partial);
        assert_eq!(audit.score.index, 0);
        assert_eq!(audit.score.dimensions.len(), 4);
        assert!(
            audit
                .score
                .dimensions
                .iter()
                .all(|d| d.points == 0 && d.normalized == 0.0)
        );
        assert!(audit.files.is_empty() && audit.findings.is_empty());
        assert_eq!(world.slop_project_calls.get(), 0);
    }

    #[test]
    fn changed_audit_scores_only_touched_files_but_retains_cross_file_clones() {
        let mut world = world();
        world.files = ["/r/src/./new.rs", "src/new.rs", "../outside.rs"]
            .map(PathBuf::from)
            .to_vec();
        let request = SlopRequest {
            changed: true,
            ..request()
        };

        let audit = AuditSlop::new(world.ports()).run(&request).unwrap();

        let mut expected = world.slop_project.clone();
        expected
            .files
            .retain(|file| file.path == Path::new("src/new.rs"));
        expected.production_duplicated_lines = 8;
        assert_eq!(
            audit.score,
            score_project(&expected, &world.slop_config.thresholds)
        );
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
            audit.score,
            score_file(&source, &world.slop_config.thresholds)
        );
        assert_eq!(audit.files.len(), 1);
        assert!(audit.files[0].is_test);
        assert_eq!(audit.files[0].findings, source.findings.len());
        assert_eq!(world.slop_project_calls.get(), 0);
        assert_eq!(*world.slop_file_calls.borrow(), vec![(source.path, true)]);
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
            [Path::new("src/new.rs"), Path::new("tests/dispatch.rs")]
        );
        assert_eq!(
            audit.score.dimensions[1].summary,
            "8 duplicated lines in 1 clone groups"
        );
        assert!(
            audit
                .findings
                .iter()
                .all(|finding| !is_hotspot_rule(finding.rule.as_deref()))
        );
        assert_eq!(world.slop_project_calls.get(), 1);
        assert!(world.slop_file_calls.borrow().is_empty());
    }

    #[test]
    fn a_score_gate_allows_its_limit_and_rejects_scores_above_it() {
        let world = world();
        let audit = AuditSlop::new(world.ports());
        let mut request = request();
        let index = audit.run(&request).unwrap().score.index;

        request.max_score = Some(index);
        assert!(audit.run(&request).unwrap().gate_failures.is_empty());

        request.max_score = Some(index - 1);
        assert_eq!(
            audit.run(&request).unwrap().gate_failures,
            [format!(
                "Sloppiness index {index} exceeds --max-score {}",
                index - 1
            )]
        );
    }

    #[test]
    fn a_regression_gate_uses_the_latest_recorded_index_and_allows_the_configured_delta() {
        let world = world();
        let request = SlopRequest {
            fail_on_regression: true,
            ..request()
        };
        let use_case = AuditSlop::new(world.ports());
        let no_previous = use_case.run(&request).unwrap();
        let index = no_previous.score.index;
        let delta = world.slop_config.thresholds.max_index_delta;
        assert_eq!(no_previous.previous_index, None);
        assert!(no_previous.gate_failures.is_empty());

        let record = |previous| {
            world
                .record(
                    &request.root,
                    &Status::of(Phase::Stop, &Verdict::Pass).with_slop_index(previous),
                )
                .unwrap();
        };
        record(None);
        assert!(use_case.run(&request).unwrap().gate_failures.is_empty());

        record(Some(index - delta));
        let within = use_case.run(&request).unwrap();
        assert_eq!(within.previous_index, Some(index - delta));
        assert!(within.gate_failures.is_empty());

        let previous = index - delta - 1;
        record(Some(previous));
        assert_eq!(
            use_case.run(&request).unwrap().gate_failures,
            [format!(
                "Sloppiness index rose from {previous} to {index} (allowed increase {delta})"
            )]
        );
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
