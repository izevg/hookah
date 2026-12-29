use std::collections::BTreeMap;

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
