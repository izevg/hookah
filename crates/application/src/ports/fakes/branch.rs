use std::cell::RefCell;
use std::path::{Path, PathBuf};

use hookah_domain::slop::{NativeEvidence, ProjectSlop, SlopConfig};

use super::World;
use crate::PortError;
use crate::ports::slop::branch::{BranchSnapshot, BranchSource, SnapshotAnalyzer, SourceSnapshot};

pub(crate) struct BranchFixture {
    pub snapshot: Result<BranchSnapshot, PortError>,
    pub calls: RefCell<Vec<(PathBuf, String, bool)>>,
}

pub(crate) type SnapshotResponses = Vec<(
    SourceSnapshot,
    Result<(ProjectSlop, NativeEvidence), PortError>,
)>;

impl BranchSource for BranchFixture {
    fn branch_snapshot(
        &self,
        root: &Path,
        base: &str,
        include_uncommitted: bool,
    ) -> Result<BranchSnapshot, PortError> {
        self.calls
            .borrow_mut()
            .push((root.into(), base.into(), include_uncommitted));
        self.snapshot.clone()
    }
}

impl SnapshotAnalyzer for World {
    fn analyze_snapshot(
        &self,
        snapshot: &SourceSnapshot,
        config: &SlopConfig,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        self.slop_configs_used.borrow_mut().push(config.clone());
        self.snapshot_responses
            .iter()
            .find(|(input, _)| input == snapshot)
            .ok_or_else(|| PortError::new("Unexpected snapshot for analysis"))?
            .1
            .clone()
    }
}
