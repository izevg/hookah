//! Native observations for consumers that need per-rule evidence.

pub(crate) mod placeholders;
mod review;
mod suppressions;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;

use hookah_domain::session::FileRole;

pub use crate::lexer::Language;
pub use review::{
    BodyShape, DecisionKind, DecisionProfile, HandlerBreadth, HandlerSite, PlaceholderKind,
    PlaceholderSite,
};
pub use suppressions::{SuppressionBreadth, SuppressionReport, SuppressionScope, SuppressionSite};

pub(crate) use review::{body_shape, brace_handler, python_handler};
pub(crate) use suppressions::scan as suppressions;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchClass {
    Exact,
    Parameterized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneTruncation {
    Tokens,
    MatchWork,
    PostingList,
    CandidatePairs,
    ExtensionSteps,
    Memory,
    Arithmetic,
}

impl CloneTruncation {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Tokens => "Clone token budget exhausted",
            Self::MatchWork => "Clone match work budget exhausted",
            Self::PostingList => "Clone posting list limit reached",
            Self::CandidatePairs => "Clone candidate pair budget exhausted",
            Self::ExtensionSteps => "Clone extension budget exhausted",
            Self::Memory => "Clone memory budget exhausted",
            Self::Arithmetic => "Clone evidence exceeds the supported range",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneBucketStatus {
    Disabled,
    Complete,
    IncompletePeer,
    Truncated(CloneTruncation),
}

/// Token positions in a bucket peer, after configured exclusions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CloneOccurrence {
    /// Index in `CloneBucketReport::peers`.
    pub peer: usize,
    pub start_token: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClonePair {
    pub left: CloneOccurrence,
    pub right: CloneOccurrence,
    pub token_count: usize,
    pub class: MatchClass,
    pub periodic: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CloneCoverage {
    pub tokens: u64,
    pub code_lines: u64,
}

/// Coverage for the correspondingly indexed peer.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PeerCloneCoverage {
    pub eligible: CloneCoverage,
    pub exact: CloneCoverage,
    pub parameterized: CloneCoverage,
    pub union: CloneCoverage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneBucketReport {
    pub role: FileRole,
    pub language: Language,
    pub peers: Vec<PathBuf>,
    pub unavailable_peers: Vec<usize>,
    pub status: CloneBucketStatus,
    pub clone_search_truncated: bool,
    /// Available when the search finished. Check status for peer comparability.
    pub coverage: Option<Vec<Option<PeerCloneCoverage>>>,
    /// All eligible maximal pairs, before presentation pruning.
    pub pairs: Vec<ClonePair>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CommentTag {
    Banner,
    Emoji,
    Narration,
    EndMarker,
    EmptyLabel,
    VagueTodo,
    Obvious,
    Density,
    LongBlock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentSpan {
    pub bytes: std::ops::Range<usize>,
    pub line: u32,
    pub tags: Vec<CommentTag>,
    pub advisory_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommentRegion {
    pub start_line: u32,
    pub end_line: u32,
    pub tag: CommentTag,
    pub advisory_only: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CommentEvidence {
    pub spans: Vec<CommentSpan>,
    pub regions: Vec<CommentRegion>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileEvidence {
    pub structure_incomplete: bool,
    pub decisions: Vec<DecisionProfile>,
    pub handlers: Vec<HandlerSite>,
    pub placeholders: Vec<PlaceholderSite>,
    pub suppressions: SuppressionReport,
    pub comments: CommentEvidence,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SlopEvidence {
    pub files: BTreeMap<PathBuf, FileEvidence>,
    pub clone_buckets: Vec<CloneBucketReport>,
}
