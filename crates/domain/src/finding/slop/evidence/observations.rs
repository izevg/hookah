use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DecisionKind {
    Conditional,
    Loop,
    Arm,
    Handler,
    Logical,
    ConditionalExpression,
    Nullish,
    OptionalAccess,
}

impl DecisionKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Conditional => "conditional",
            Self::Loop => "loop",
            Self::Arm => "arm",
            Self::Handler => "handler",
            Self::Logical => "logical",
            Self::ConditionalExpression => "conditional_expression",
            Self::Nullish => "nullish",
            Self::OptionalAccess => "optional_access",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionProfile {
    /// Index into the accompanying legacy function measurements.
    pub function_index: usize,
    pub histogram: BTreeMap<(u32, DecisionKind), u64>,
    pub event_count: u64,
    pub load: Option<u64>,
    pub complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandlerBreadth {
    Bare,
    Broad,
    Specific,
    Unknown,
}

impl HandlerBreadth {
    pub fn name(self) -> &'static str {
        match self {
            Self::Bare => "bare",
            Self::Broad => "broad",
            Self::Specific => "specific",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyShape {
    Empty,
    ExplicitNoop,
    SoleLiteralFallback,
    Rethrow,
    LogOnly,
    Other,
    Unknown,
}

impl BodyShape {
    pub fn name(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::ExplicitNoop => "explicit_noop",
            Self::SoleLiteralFallback => "sole_literal_fallback",
            Self::Rethrow => "rethrow",
            Self::LogOnly => "log_only",
            Self::Other => "other",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandlerSite {
    pub line: u32,
    pub breadth: HandlerBreadth,
    pub body: BodyShape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceholderKind {
    RustTodo,
    RustUnimplemented,
    PythonNotImplemented,
    UnsupportedOperation,
}

impl PlaceholderKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::RustTodo => "rust_todo",
            Self::RustUnimplemented => "rust_unimplemented",
            Self::PythonNotImplemented => "python_not_implemented",
            Self::UnsupportedOperation => "unsupported_operation",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceholderSite {
    pub line: u32,
    pub start_byte: usize,
    pub kind: PlaceholderKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuppressionBreadth {
    Named(Vec<String>),
    Blanket,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuppressionScope {
    Line(u32),
    File,
    Region { start_line: u32, end_line: u32 },
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuppressionSite {
    pub line: u32,
    pub directive: &'static str,
    pub breadth: SuppressionBreadth,
    pub scope: SuppressionScope,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SuppressionReport {
    pub sites: Vec<SuppressionSite>,
    /// Sorted distinct code-line IDs in known affected scopes.
    pub affected_code_lines: Vec<u32>,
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

impl CommentTag {
    pub fn name(self) -> &'static str {
        match self {
            Self::Banner => "banner",
            Self::Emoji => "emoji",
            Self::Narration => "narration",
            Self::EndMarker => "end_marker",
            Self::EmptyLabel => "empty_label",
            Self::VagueTodo => "vague_todo",
            Self::Obvious => "obvious",
            Self::Density => "density",
            Self::LongBlock => "long_block",
        }
    }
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
pub struct SourceObservations {
    pub source_unavailable: bool,
    pub structure_incomplete: bool,
    pub decisions: Vec<DecisionProfile>,
    pub handlers: Vec<HandlerSite>,
    pub placeholders: Vec<PlaceholderSite>,
    pub suppressions: SuppressionReport,
    pub comments: CommentEvidence,
}

/// Public per-(role, language) clone bucket evidence, preserving exact class totals and
/// bucket-specific truncation even for test buckets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneBucketEvidence {
    pub is_test: bool,
    pub language: &'static str,
    pub status: &'static str,
    pub clone_search_truncated: bool,
    pub truncation_reason: Option<String>,
    pub peers: Vec<PathBuf>,
    pub unavailable_peers: Vec<usize>,
    pub eligible_tokens: u64,
    pub eligible_lines: u64,
    pub exact_tokens: u64,
    pub exact_lines: u64,
    pub parameterized_tokens: u64,
    pub parameterized_lines: u64,
    pub union_tokens: u64,
    pub union_lines: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_kind_has_stable_report_name() {
        assert_eq!(DecisionKind::OptionalAccess.name(), "optional_access");
    }

    #[test]
    fn handler_breadth_has_stable_report_name() {
        assert_eq!(HandlerBreadth::Specific.name(), "specific");
    }

    #[test]
    fn handler_body_shape_has_stable_report_name() {
        assert_eq!(
            BodyShape::SoleLiteralFallback.name(),
            "sole_literal_fallback"
        );
    }

    #[test]
    fn placeholder_kind_has_stable_report_name() {
        assert_eq!(PlaceholderKind::RustTodo.name(), "rust_todo");
    }

    #[test]
    fn comment_tag_has_stable_report_name() {
        assert_eq!(CommentTag::VagueTodo.name(), "vague_todo");
    }
}
