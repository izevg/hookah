//! Native source analysis independent of each project's configured tools.

pub mod branch;

use std::path::{Path, PathBuf};

use hookah_domain::project::Project;
use hookah_domain::slop::{FileSlop, NativeEvidence, ProjectSlop, SlopConfig};
use hookah_domain::toolchain::Tool;

use crate::error::PortError;
use crate::ports::{BaselineClaim, ProcessOutput};

/// An existing explicit target, resolved relative to the audit root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlopTarget {
    File { path: PathBuf, is_test: bool },
    Directory(PathBuf),
}

pub trait SlopAnalyzer {
    fn config_for(&self, _project: &Project) -> SlopConfig {
        SlopConfig::default()
    }

    fn config_with_warnings(&self, project: &Project) -> (SlopConfig, Vec<String>) {
        (self.config_for(project), Vec::new())
    }

    /// Resolve an explicit file or directory, rejecting missing targets and targets outside
    /// the audit root. Classify files using the same test conventions as project discovery.
    fn resolve_target(&self, root: &Path, path: &Path) -> Result<SlopTarget, PortError>;

    fn analyze_file(
        &self,
        project: &Project,
        file: &Path,
        is_test: bool,
        config: &SlopConfig,
    ) -> Result<FileSlop, PortError>;
    fn analyze_project(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<ProjectSlop, PortError>;

    /// Like [`SlopAnalyzer::analyze_project`], allowing the caller to mark additional files as
    /// tests (using project-relative paths) from adapter-level configuration without coupling the
    /// analyzer to any adapter. Default delegates to [`SlopAnalyzer::analyze_project`].
    fn analyze_project_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<ProjectSlop, PortError> {
        let _ = is_test_override;
        self.analyze_project(project, config)
    }

    fn analyze_file_evidence(
        &self,
        project: &Project,
        path: &Path,
        is_test: bool,
        config: &SlopConfig,
    ) -> Result<(FileSlop, NativeEvidence), PortError> {
        self.analyze_file(project, path, is_test, config)
            .map(|file| (file, NativeEvidence::new()))
    }

    fn analyze_project_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        self.analyze_project(project, config)
            .map(|report| (report, NativeEvidence::new()))
    }

    /// Like [`SlopAnalyzer::analyze_project_evidence`], honoring caller-supplied explicit test
    /// role overrides (e.g. C++ `[[cpp.test]]` `test_sources`) without coupling the analyzer to
    /// any ecosystem adapter. Default delegates to [`SlopAnalyzer::analyze_project_evidence`].
    fn analyze_project_evidence_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        let _ = is_test_override;
        self.analyze_project_evidence(project, config)
    }

    /// Measures the native baseline and verifies its claim-bound pre-edit manifest when available.
    ///
    /// Default implementations cannot certify pre-edit coherence and therefore return `false`.
    fn analyze_baseline_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
        _claim: Option<&BaselineClaim>,
    ) -> Result<(ProjectSlop, NativeEvidence, bool), PortError> {
        self.analyze_project_evidence(project, config)
            .map(|(report, native)| (report, native, false))
    }

    /// Like [`SlopAnalyzer::analyze_baseline_evidence`], honoring caller-supplied explicit test
    /// role overrides. Default delegates to [`SlopAnalyzer::analyze_baseline_evidence`].
    fn analyze_baseline_evidence_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        claim: Option<&BaselineClaim>,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<(ProjectSlop, NativeEvidence, bool), PortError> {
        let _ = is_test_override;
        self.analyze_baseline_evidence(project, config, claim)
    }

    /// Extracts an optional 0-100 health score from an external sloppiness analyzer output.
    fn external_health_score(&self, _tool: &Tool, _output: &ProcessOutput) -> Option<u8> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use hookah_domain::toolchain::{CheckKind, CommandSpec};

    use super::*;

    struct Plain;

    impl SlopAnalyzer for Plain {
        fn resolve_target(&self, _: &Path, path: &Path) -> Result<SlopTarget, PortError> {
            Ok(SlopTarget::Directory(path.to_path_buf()))
        }

        fn analyze_file(
            &self,
            _: &Project,
            path: &Path,
            _: bool,
            _: &SlopConfig,
        ) -> Result<FileSlop, PortError> {
            Ok(FileSlop {
                path: path.to_path_buf(),
                ..Default::default()
            })
        }

        fn analyze_project(&self, _: &Project, _: &SlopConfig) -> Result<ProjectSlop, PortError> {
            Ok(ProjectSlop {
                files: vec![FileSlop {
                    path: "src/parser.rs".into(),
                    ..Default::default()
                }],
                ..Default::default()
            })
        }
    }

    #[test]
    fn default_file_evidence_analysis_delegates_to_analyze_file() {
        let project = Project {
            root: "/r".into(),
            ecosystem: hookah_domain::project::Ecosystem::Rust,
            manifests: vec![],
        };

        let analyzed = Plain.analyze_file_evidence(
            &project,
            Path::new("src/file.rs"),
            false,
            &SlopConfig::default(),
        );

        assert!(matches!(analyzed, Ok((file, _)) if file.path == Path::new("src/file.rs")));
    }

    #[test]
    fn default_project_analysis_with_roles_delegates_to_analyze_project() {
        let project = Project {
            root: "/r".into(),
            ecosystem: hookah_domain::project::Ecosystem::Rust,
            manifests: vec![],
        };

        let analyzed =
            Plain.analyze_project_with_roles(&project, &SlopConfig::default(), &|_| true);

        assert!(matches!(analyzed, Ok(project)
            if matches!(project.files.as_slice(), [file] if file.path == Path::new("src/parser.rs"))));
    }

    #[test]
    fn default_baseline_analysis_measures_project_without_certifying_coherence() {
        let project = Project {
            root: "/r".into(),
            ecosystem: hookah_domain::project::Ecosystem::Rust,
            manifests: vec![],
        };

        let analyzed = Plain.analyze_baseline_evidence(&project, &SlopConfig::default(), None);

        assert!(matches!(analyzed, Ok((project, _, false))
            if project.files.first().is_some_and(|file| file.path == Path::new("src/parser.rs"))));
    }

    #[test]
    fn external_health_score_defaults_to_none() {
        let tool = Tool {
            name: "polyscan".into(),
            kind: CheckKind::Slop,
            command: CommandSpec::new("polyscan", vec![], "/r", Duration::from_secs(1)),
        };

        let score = Plain.external_health_score(&tool, &ProcessOutput::default());

        assert_eq!(score, None);
    }
}
