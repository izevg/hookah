//! Storage and background-job ports for finding baselines.
//!
//! - `BaselineStore`: the baseline of one (project root, agent session) pair and its lifecycle:
//!   not started, in progress, failed, or ready.
//! - `BaselineSpawner`: starts the job that computes a baseline without making the caller wait.
//! - `StatusStore`: the latest check status of a project.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use hookah_domain::finding::baseline::Baseline;
use hookah_domain::slop::ComparisonReason;
use hookah_domain::status::{RecordedStatus, Status};
use hookah_domain::verdict::ReportingFilter;

use crate::error::PortError;

/// Where the baseline of a (project root, session) pair stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaselineState {
    /// Nothing recorded (or the record is unreadable).
    Absent,
    /// A job is computing it.
    InProgress,
    /// The job failed or never finished; the reason is for display. Reporting falls back to the
    /// changed-lines filter.
    Failed(String),
    /// An incompatible baseline was recorded for this session.
    Schema,
    /// The baseline is ready.
    Ready(Baseline),
}

/// Content identity of one pre-edit file captured when a baseline claim is created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileDigest {
    pub len: u64,
    pub sha256: [u8; 32],
}

/// Claim-bound set of eligible project files and their pre-edit content digests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreEditManifest {
    pub files: BTreeMap<PathBuf, FileDigest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineClaim {
    pub generation: String,
    pub pre_edit_at: Option<SystemTime>,
    pub pre_edit_manifest: Option<PreEditManifest>,
}

impl BaselineState {
    pub fn reporting_filter(self) -> ReportingFilter {
        let filter = ReportingFilter::new();
        match self {
            Self::Ready(baseline) => filter.with_baseline(baseline),
            Self::Absent => filter,
            Self::InProgress => filter.with_slop_unavailable(ComparisonReason::InProgress),
            Self::Failed(_) => filter.with_slop_unavailable(ComparisonReason::Failed),
            Self::Schema => filter.with_slop_unavailable(ComparisonReason::Schema),
        }
    }
}

/// Remembers baselines per project root and session id.
pub trait BaselineStore {
    /// The current state. An unreadable record is [`BaselineState::Absent`].
    fn state(&self, root: &Path, session: &str) -> BaselineState;

    /// Marks the baseline as in progress. Returns `false` when a record already exists, so only
    /// one job runs per pair. An unreadable record does not count as existing.
    fn begin(&self, root: &Path, session: &str) -> Result<bool, PortError>;

    /// A claim first encountered after a file edit cannot certify pre-edit source evidence.
    fn begin_after_edit(&self, root: &Path, session: &str) -> Result<bool, PortError> {
        self.begin(root, session)
    }

    fn claim(&self, _root: &Path, _session: &str) -> Result<Option<BaselineClaim>, PortError> {
        Ok(None)
    }

    fn publish(
        &self,
        root: &Path,
        session: &str,
        _claim: Option<&BaselineClaim>,
        result: &Result<Baseline, String>,
    ) -> Result<(), PortError> {
        match result {
            Ok(baseline) => self.save(root, session, baseline),
            Err(reason) => self.fail(root, session, reason),
        }
    }

    /// Stores a finished counts-only baseline. Numeric slop snapshots require a claimed
    /// [`Self::publish`] generation.
    fn save(&self, root: &Path, session: &str, baseline: &Baseline) -> Result<(), PortError>;

    /// Records that computing the baseline failed.
    fn fail(&self, root: &Path, session: &str, reason: &str) -> Result<(), PortError>;
}

/// Starts the baseline job for a (project root, session) pair and returns without waiting for it
/// (an implementation may wait when told to, for tests).
pub trait BaselineSpawner {
    /// Starts the job. An error means it could not be started.
    fn spawn(&self, root: &Path, session: &str) -> Result<(), PortError>;

    fn spawn_claimed(
        &self,
        root: &Path,
        session: &str,
        _generation: Option<&str>,
    ) -> Result<(), PortError> {
        self.spawn(root, session)
    }
}

/// Remembers the latest check status of each project, for tools that want to show it.
pub trait StatusStore {
    /// Stores `status` as the latest of the project at `root`, stamped with the current time.
    fn record(&self, root: &Path, status: &Status) -> Result<(), PortError>;

    /// The latest status of the project at `root`. An unreadable record is `None`.
    fn latest(&self, root: &Path) -> Option<RecordedStatus>;
}
