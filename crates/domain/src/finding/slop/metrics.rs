use std::collections::BTreeMap;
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

impl FunctionMetrics {
    pub fn mass(&self) -> f64 {
        function_mass(self.cc, self.sloc)
    }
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlopSnapshot {
    pub index: u8,
    /// Keyed by project-relative path and function name. Repeated names receive a source-order suffix.
    pub functions: BTreeMap<(PathBuf, String), FunctionSnapshot>,
    /// Source lines keyed by the project-relative file path.
    pub file_sloc: BTreeMap<PathBuf, u32>,
}

pub fn function_mass(cc: u32, sloc: u32) -> f64 {
    f64::from(cc) * f64::from(sloc).sqrt()
}

pub fn is_eroded(cc: u32, max_cc: u32) -> bool {
    cc > max_cc
}

pub fn eroded_share(functions: &[FunctionMetrics], max_cc: u32) -> Option<f64> {
    let (total, eroded) = functions
        .iter()
        .fold((0.0, 0.0), |(total, eroded), function| {
            let mass = function.mass();
            (
                total + mass,
                eroded
                    + if is_eroded(function.cc, max_cc) {
                        mass
                    } else {
                        0.0
                    },
            )
        });
    (total > 0.0).then_some(eroded / total)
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
    fn function_mass_and_erosion() {
        assert_eq!(function_mass(5, 9), 15.0);
        assert!(!is_eroded(10, 10));
        assert!(is_eroded(11, 10));
        assert_eq!(eroded_share(&[], 10), None);
        let functions = [
            FunctionMetrics {
                cc: 12,
                sloc: 4,
                ..Default::default()
            },
            FunctionMetrics {
                cc: 8,
                sloc: 16,
                ..Default::default()
            },
        ];
        assert_eq!(functions[0].mass(), 24.0);
        assert_eq!(eroded_share(&functions, 10), Some(24.0 / 56.0));
    }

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
