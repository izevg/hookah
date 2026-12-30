//! Read-only snapshots for native branch comparison.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hookah_domain::session::LineRange;
use hookah_domain::slop::{NativeEvidence, ProjectSlop, SlopConfig};

use crate::PortError;

pub type SourceSnapshot = BTreeMap<PathBuf, Result<String, PortError>>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TouchedFiles {
    pub before: usize,
    pub after: usize,
    pub shared: usize,
    pub added: usize,
    pub modified: usize,
    pub renamed: usize,
    pub deleted: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchSnapshot {
    pub resolved_base: String,
    pub merge_base: String,
    pub before: SourceSnapshot,
    pub after: SourceSnapshot,
    pub changed_lines: BTreeMap<PathBuf, Vec<LineRange>>,
    pub changed_lines_partial: bool,
    pub touched_files: TouchedFiles,
}

pub trait BranchSource {
    fn branch_snapshot(
        &self,
        root: &Path,
        base: &str,
        include_uncommitted: bool,
    ) -> Result<BranchSnapshot, PortError>;
}

pub trait SnapshotAnalyzer {
    fn analyze_snapshot(
        &self,
        snapshot: &SourceSnapshot,
        config: &SlopConfig,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError>;
}
