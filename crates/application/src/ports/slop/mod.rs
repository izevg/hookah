//! Native source analysis independent of each project's configured tools.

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
            _: &Path,
            _: bool,
            _: &SlopConfig,
        ) -> Result<FileSlop, PortError> {
            Ok(FileSlop::default())
        }

        fn analyze_project(&self, _: &Project, _: &SlopConfig) -> Result<ProjectSlop, PortError> {
            Ok(ProjectSlop::default())
        }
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
