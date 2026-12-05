use super::{AnalysisState, FileSlop, ProjectSlop, SlopThresholds, is_eroded};

pub const SCORING_VERSION: &str = "0.1.0-provisional";

#[derive(Debug, Clone, PartialEq)]
pub struct DimensionScore {
    pub dimension: &'static str,
    pub weight: f64,
    pub normalized: f64,
    pub exact_points: f64,
    pub points: u8,
    pub degraded: bool,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SlopScore {
    pub scoring_version: &'static str,
    pub index: u8,
    pub partial: bool,
    pub dimensions: Vec<DimensionScore>,
}

pub fn normalize_density(value: f64, saturates_at: f64) -> f64 {
    if saturates_at <= 0.0 {
        return 0.0;
    }
    (value / saturates_at).clamp(0.0, 1.0) * 100.0
}

pub fn normalize_count(count: u32, scale: f64) -> f64 {
    let b = (f64::from(count) / scale).ln_1p();
    100.0 * b / (1.0 + b)
}

pub fn round_half_up(value: f64) -> u8 {
    (value + 0.5).floor().clamp(0.0, 100.0) as u8
}

/// Allocates whole points in input order, breaking equal remainders by dimension name.
pub fn apportion_points(total: f64, parts: &[(&'static str, f64)]) -> Vec<(&'static str, u8)> {
    let target = round_half_up(total);
    let sum: f64 = parts.iter().map(|&(_, points)| points.max(0.0)).sum();
    let mut shares: Vec<_> = parts
        .iter()
        .map(|&(key, points)| {
            let quota = if sum == 0.0 {
                f64::from(target) / parts.len() as f64
            } else if (sum - total).abs() < 1e-9 && sum <= 100.0 {
                points.max(0.0)
            } else {
                (points.max(0.0) / sum) * f64::from(target)
            };
            (key, quota.floor() as u8, quota.fract())
        })
        .collect();
    let mut by_remainder: Vec<_> = (0..shares.len()).collect();
    by_remainder.sort_unstable_by(|&left, &right| {
        shares[right]
            .2
            .total_cmp(&shares[left].2)
            .then_with(|| shares[left].0.cmp(shares[right].0))
    });
    let remaining = target.saturating_sub(shares.iter().map(|part| part.1).sum());
    for index in by_remainder.into_iter().take(usize::from(remaining)) {
        shares[index].1 += 1;
    }
    shares
        .into_iter()
        .map(|(key, points, _)| (key, points))
        .collect()
}

#[derive(Default)]
struct Debt {
    sloc: u32,
    comments: u32,
    escapes: u32,
    eroded_count: u32,
    eroded_mass: f64,
    total_mass: f64,
    partial: bool,
}

impl Debt {
    fn add(&mut self, file: &FileSlop, thresholds: &SlopThresholds) {
        self.sloc = self.sloc.saturating_add(file.sloc);
        self.comments = self.comments.saturating_add(file.slop_comment_count);
        self.escapes = self
            .escapes
            .saturating_add(file.escape_count)
            .saturating_add(file.swallowed_error_count);
        self.partial |= matches!(file.state, AnalysisState::Incomplete(_));
        for function in &file.functions {
            let mass = function.mass();
            self.total_mass += mass;
            if is_eroded(function.cc, thresholds.max_cc) {
                self.eroded_mass += mass;
                self.eroded_count += 1;
            }
        }
    }

    fn score(
        self,
        cloned_lines: u32,
        groups: usize,
        duplication: &AnalysisState,
        file: bool,
    ) -> SlopScore {
        let scale = |project| if file { 3.0 } else { project };
        let count = |count, project_scale| normalize_count(count, scale(project_scale));
        let density = |lines| f64::from(lines) / f64::from(self.sloc.max(1));
        let erosion = if self.total_mass > 0.0 {
            self.eroded_mass / self.total_mass
        } else {
            0.0
        };
        let groups = u32::try_from(groups).unwrap_or(u32::MAX);
        let incomplete = matches!(duplication, AnalysisState::Incomplete(_));
        let duplication_score = if incomplete {
            100.0
        } else {
            (normalize_density(density(cloned_lines), 0.15) + count(groups, 15.0)) / 2.0
        };
        let duplication_summary = match duplication {
            AnalysisState::Incomplete(reason) => {
                format!("Duplication analysis incomplete: {reason}")
            }
            _ => format!("{cloned_lines} duplicated lines in {groups} clone groups"),
        };
        let measurements = [
            (
                "complexity-erosion",
                0.45,
                (normalize_density(erosion, 0.25) + count(self.eroded_count, 20.0)) / 2.0,
                false,
                format!("{} functions over the complexity limit", self.eroded_count),
            ),
            (
                "duplication",
                0.25,
                duplication_score,
                incomplete,
                duplication_summary,
            ),
            (
                "ai-hygiene",
                0.15,
                (normalize_density(density(self.comments), 0.08) + count(self.comments, 25.0))
                    / 2.0,
                false,
                format!("{} comment findings", self.comments),
            ),
            (
                "safety-escapes",
                0.15,
                (normalize_density(density(self.escapes), 0.05) + count(self.escapes, 15.0)) / 2.0,
                false,
                format!("{} escape hatches and swallowed errors", self.escapes),
            ),
        ];
        let parts = measurements
            .each_ref()
            .map(|(name, weight, normalized, _, _)| (*name, weight * normalized));
        let total = parts.iter().map(|(_, points)| points).sum();
        let dimensions = measurements
            .into_iter()
            .zip(apportion_points(total, &parts))
            .map(
                |((dimension, weight, normalized, degraded, summary), (_, points))| {
                    DimensionScore {
                        dimension,
                        weight,
                        normalized,
                        exact_points: weight * normalized,
                        points,
                        degraded,
                        summary,
                    }
                },
            )
            .collect();
        SlopScore {
            scoring_version: SCORING_VERSION,
            index: round_half_up(total),
            partial: self.partial || incomplete,
            dimensions,
        }
    }
}

pub fn score_project(project: &ProjectSlop, thresholds: &SlopThresholds) -> SlopScore {
    let mut debt = Debt::default();
    for file in project.files.iter().filter(|file| !file.is_test) {
        debt.add(file, thresholds);
    }
    debt.score(
        project.production_duplicated_lines,
        project.production_clones.len(),
        &project.duplication_state,
        false,
    )
}

pub fn score_file(file: &FileSlop, thresholds: &SlopThresholds) -> SlopScore {
    let mut debt = Debt::default();
    debt.add(file, thresholds);
    debt.score(file.duplicated_lines, file.clones.len(), &file.state, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_and_point_allocation() {
        assert_eq!(normalize_density(2.0, 4.0), 50.0);
        assert_eq!(normalize_density(20.0, 4.0), 100.0);
        assert_eq!(normalize_density(20.0, 0.0), 0.0);
        assert!(normalize_count(10, 3.0) < normalize_count(100, 3.0));
        assert!(normalize_count(u32::MAX, 3.0) < 100.0);
        let points = apportion_points(8.5, &[("z", 4.25), ("a", 4.25)]);
        assert_eq!(points, [("z", 4), ("a", 5)]);
        assert_eq!(
            points.iter().map(|(_, p)| p).sum::<u8>(),
            round_half_up(8.5)
        );
    }

    #[test]
    fn project_scores_production_and_marks_incomplete_duplication() {
        let mut project = ProjectSlop {
            files: vec![FileSlop {
                sloc: 30,
                escape_count: 3,
                ..Default::default()
            }],
            duplication_state: AnalysisState::Complete,
            ..Default::default()
        };
        let thresholds = SlopThresholds::default();
        let before = score_project(&project, &thresholds);
        project.files.extend([
            FileSlop {
                is_test: true,
                sloc: 600,
                ..Default::default()
            },
            FileSlop {
                is_test: true,
                sloc: 600,
                slop_comment_count: 500,
                ..Default::default()
            },
        ]);
        assert_eq!(score_project(&project, &thresholds), before);
        project.duplication_state = AnalysisState::Incomplete("budget".into());
        let after = score_project(&project, &thresholds);
        assert!(after.partial);
        assert_eq!(after.dimensions[1].normalized, 100.0);
        assert!(after.dimensions[1].degraded);
        assert_eq!(
            after.dimensions.iter().map(|d| d.points).sum::<u8>(),
            after.index
        );
    }
}
