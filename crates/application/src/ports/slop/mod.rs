//! Native source analysis independent of each project's configured tools.

use std::path::{Path, PathBuf};

use hookah_domain::project::Project;
use hookah_domain::slop::{FileSlop, ProjectSlop, SlopConfig};

use crate::error::PortError;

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
}
