//! Ports: the traits adapters implement.
//!
//! Grouped by what they abstract: finding things, running things, and remembering things. All traits are object-safe; use cases borrow them as `&dyn` through [`Ports`].

pub mod discovery;
pub mod execution;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
pub(crate) mod fakes;
pub mod slop;
pub mod storage;
pub mod update;

pub use discovery::{
    BaselineTargets, ChangeSource, ParseOutcome, ProjectLocator, TestSelectionOutcome,
    TestSelectionSkip, ToolchainDetector,
};
pub use execution::{CheckRunner, ContentHasher, ProcessOutput};
pub use slop::{SlopAnalyzer, SlopTarget};
pub use storage::{
    BaselineClaim, BaselineSpawner, BaselineState, BaselineStore, FileDigest, PreEditManifest,
    StatusStore,
};
pub use update::{
    Clock, Installer, LockGuard, Package, Release, ReleaseSource, UpdateError, UpdatePorts,
    UpdateSpawner, UpdateStore,
};

/// All ports the use cases need, borrowed. Built by the composition root.
#[derive(Clone, Copy)]
pub struct Ports<'a> {
    /// Finds candidate manifests.
    pub locator: &'a dyn ProjectLocator,
    /// Detects toolchains, selects tests, parses output.
    pub detector: &'a dyn ToolchainDetector,
    /// Runs commands.
    pub runner: &'a dyn CheckRunner,
    /// Reports changes.
    pub changes: &'a dyn ChangeSource,
    /// Hashes file content.
    pub hasher: &'a dyn ContentHasher,
    /// Remembers finding baselines.
    pub baselines: &'a dyn BaselineStore,
    /// Starts baseline jobs in the background.
    pub spawner: &'a dyn BaselineSpawner,
    /// Remembers the latest check status per project.
    pub statuses: &'a dyn StatusStore,
    /// Measures source sloppiness using the project's settings.
    pub slop: &'a dyn SlopAnalyzer,
}
