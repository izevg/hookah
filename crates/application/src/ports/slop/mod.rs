//! Native source analysis independent of each project's configured tools.

use std::path::Path;

use hookah_domain::project::Project;
use hookah_domain::slop::{FileSlop, ProjectSlop, SlopConfig};

use crate::error::PortError;

pub trait SlopAnalyzer {
    fn config_for(&self, _project: &Project) -> SlopConfig {
        SlopConfig::default()
    }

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
