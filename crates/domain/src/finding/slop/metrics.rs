use std::path::PathBuf;

use crate::finding::Finding;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AnalysisState {
    Complete,
    Incomplete(String),
    Unsupported,
    #[default]
    NotApplicable,
}

impl AnalysisState {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Incomplete(_) => "incomplete",
            Self::Unsupported => "unsupported",
            Self::NotApplicable => "not_applicable",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FunctionMetrics {
    pub name: String,
    pub start_line: u32,
    pub end_line: u32,
    pub sloc: u32,
    pub cc: u32,
    pub max_nesting: u32,
    pub param_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CcDistribution {
    pub p50: u32,
    pub p90: u32,
    pub max: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneMember {
    /// Path relative to the analyzed project root.
    pub path: PathBuf,
    pub start_line: u32,
    pub end_line: u32,
    pub token_count: usize,
    pub line_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneGroup {
    pub id: String,
    pub token_count: usize,
    pub members: Vec<CloneMember>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSlop {
    /// Path relative to the analyzed project root.
    pub path: PathBuf,
    pub is_test: bool,
    pub sloc: u32,
    pub comment_lines: u32,
    pub functions: Vec<FunctionMetrics>,
    pub findings: Vec<Finding>,
    pub slop_comment_count: u32,
    pub escape_count: u32,
    pub swallowed_error_count: u32,
    pub clones: Vec<CloneGroup>,
    pub duplicated_lines: u32,
    pub state: AnalysisState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectSlop {
    pub files: Vec<FileSlop>,
    pub production_clones: Vec<CloneGroup>,
    pub test_clones: Vec<CloneGroup>,
    pub production_duplicated_lines: u32,
    pub test_duplicated_lines: u32,
    /// Completeness of production duplication analysis. Test file states are tracked separately.
    pub duplication_state: AnalysisState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FunctionSnapshot {
    pub cc: u32,
    pub max_nesting: u32,
    pub sloc: u32,
    pub param_count: u32,
}

pub fn cc_distribution(values: &[u32]) -> Option<CcDistribution> {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    Some(CcDistribution {
        p50: *sorted.get(n.div_ceil(2).checked_sub(1)?)?,
        p90: *sorted.get(n - n / 10 - 1)?,
        max: *sorted.last()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_nearest_rank() {
        assert_eq!(cc_distribution(&[]), None);
        assert_eq!(
            cc_distribution(&[9, 30, 1, 4]),
            Some(CcDistribution {
                p50: 4,
                p90: 30,
                max: 30
            })
        );
        assert_eq!(
            cc_distribution(&[10, 9, 8, 7, 6, 5, 4, 3, 2, 1]).map(|d| d.p90),
            Some(9)
        );
    }
}
