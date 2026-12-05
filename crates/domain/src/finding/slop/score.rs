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

pub fn normalize_smooth_ratio(ratio: f64, midpoint: f64) -> f64 {
    if midpoint <= 0.0 || ratio <= 0.0 {
        return 0.0;
    }
    let ratio = ratio.min(1.0);
    100.0 * ((1.0 + midpoint) * ratio / (ratio + midpoint))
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
    swallowed_errors: u32,
    eroded_count: u32,
    eroded_mass: f64,
    total_mass: f64,
    partial: bool,
}

impl Debt {
    fn add(&mut self, file: &FileSlop, thresholds: &SlopThresholds) {
        self.sloc = self.sloc.saturating_add(file.sloc);
        self.comments = self.comments.saturating_add(file.slop_comment_count);
        self.escapes = self.escapes.saturating_add(file.escape_count);
        self.swallowed_errors = self
            .swallowed_errors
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
            (normalize_smooth_ratio(density(cloned_lines), 0.10) + count(groups, 15.0)) / 2.0
        };
        let duplication_summary = match duplication {
            AnalysisState::Incomplete(reason) => {
                format!("Duplication analysis incomplete: {reason}")
            }
            _ => format!("{cloned_lines} duplicated lines in {groups} clone groups"),
        };
        let weighted_escapes = self
            .escapes
            .saturating_add(self.swallowed_errors.saturating_mul(2));
        let measurements = [
            (
                "complexity-erosion",
                0.45,
                (normalize_smooth_ratio(erosion, 0.20) + count(self.eroded_count, 20.0)) / 2.0,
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
                (normalize_density(density(weighted_escapes), 0.05)
                    + count(weighted_escapes, 15.0))
                    / 2.0,
                false,
                format!(
                    "{} escape hatches and {} swallowed errors",
                    self.escapes, self.swallowed_errors
                ),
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
    use crate::slop::{CloneGroup, FunctionMetrics};

    fn assert_close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
    }

    #[test]
    fn normalization_and_point_allocation() {
        assert_eq!(normalize_density(2.0, 4.0), 50.0);
        assert_eq!(normalize_density(20.0, 4.0), 100.0);
        assert_eq!(normalize_density(20.0, 0.0), 0.0);
        assert_eq!(normalize_count(0, 3.0), 0.0);
        assert_close(normalize_count(9, 3.0), 58.094_021_580_359_474);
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
    fn smooth_ratios_keep_increasing_after_the_previous_cutoff() {
        for (midpoint, expected) in [(0.20, 72.0), (0.10, 82.5)] {
            let points =
                [0.0, 0.30, 0.60, 1.0].map(|ratio| normalize_smooth_ratio(ratio, midpoint));
            assert_eq!(points[0], 0.0);
            assert_eq!(normalize_smooth_ratio(-0.0, midpoint).to_bits(), 0);
            assert_close(points[1], expected);
            assert_eq!(points[3], 100.0);
            assert!(points.windows(2).all(|pair| pair[0] < pair[1]));
            assert_eq!(normalize_smooth_ratio(2.0, midpoint), 100.0);
            assert_eq!(normalize_smooth_ratio(-0.1, midpoint), 0.0);
        }
        assert_eq!(normalize_smooth_ratio(0.5, 0.0), 0.0);
        assert_eq!(normalize_smooth_ratio(0.5, -1.0), 0.0);
    }

    #[test]
    fn point_allocation_preserves_matching_shares_and_rescales_other_totals() {
        let parts = [("a", 0.1), ("b", 0.3), ("c", 1.1)];
        assert_eq!(
            apportion_points(1.5, &parts),
            [("a", 0), ("b", 1), ("c", 1)]
        );
        assert_eq!(
            apportion_points(7.0, &parts),
            [("a", 1), ("b", 1), ("c", 5)]
        );
        assert_eq!(
            apportion_points(128.0, &[("a", 64.0), ("b", 64.0)]),
            [("a", 50), ("b", 50)]
        );
        assert_eq!(
            apportion_points(5.0, &[("z", -1.0), ("a", 0.0)]),
            [("z", 2), ("a", 3)]
        );
    }

    #[test]
    fn debt_accumulates_metrics_and_keeps_an_incomplete_file_state() {
        let first = FileSlop {
            sloc: 80,
            slop_comment_count: 2,
            escape_count: 1,
            swallowed_error_count: 1,
            functions: vec![FunctionMetrics {
                cc: 11,
                sloc: 4,
                ..Default::default()
            }],
            state: AnalysisState::Incomplete("file budget".into()),
            ..FileSlop::default()
        };
        let second = FileSlop {
            sloc: 120,
            slop_comment_count: 4,
            escape_count: 1,
            swallowed_error_count: 2,
            functions: vec![FunctionMetrics {
                cc: 10,
                sloc: 100,
                ..Default::default()
            }],
            state: AnalysisState::Complete,
            ..FileSlop::default()
        };
        let thresholds = SlopThresholds::default();
        let mut debt = Debt::default();
        debt.add(&first, &thresholds);
        debt.add(&second, &thresholds);

        assert_eq!(
            (
                debt.sloc,
                debt.comments,
                debt.escapes,
                debt.swallowed_errors
            ),
            (200, 6, 2, 3)
        );
        assert_eq!(debt.eroded_count, 1);
        assert_eq!((debt.eroded_mass, debt.total_mass), (22.0, 122.0));
        assert!(debt.partial);
        let score = debt.score(0, 0, &AnalysisState::Complete, false);
        assert!(score.partial);
        assert!(!score.dimensions[1].degraded);
    }

    #[test]
    fn project_and_file_scores_report_each_dimensions_points_and_scale() {
        let file = FileSlop {
            sloc: 200,
            slop_comment_count: 6,
            escape_count: 2,
            swallowed_error_count: 3,
            duplicated_lines: 20,
            clones: ["one", "two"]
                .map(|id| CloneGroup {
                    id: id.into(),
                    token_count: 100,
                    members: Vec::new(),
                })
                .to_vec(),
            functions: [(11, 4), (10, 100)]
                .map(|(cc, sloc)| FunctionMetrics {
                    cc,
                    sloc,
                    ..FunctionMetrics::default()
                })
                .to_vec(),
            state: AnalysisState::Complete,
            ..FileSlop::default()
        };
        let thresholds = SlopThresholds::default();
        let file_score = score_file(&file, &thresholds);
        let project_score = score_project(
            &ProjectSlop {
                production_duplicated_lines: file.duplicated_lines,
                production_clones: file.clones.clone(),
                duplication_state: AnalysisState::Complete,
                files: vec![file],
                ..ProjectSlop::default()
            },
            &thresholds,
        );

        for (score, index, expected) in [
            (
                project_score,
                35,
                [
                    (30.774_297_111_899_73, 13.848_433_700_354_88, 14),
                    (33.061_999_774_779_44, 8.265_499_943_694_86, 9),
                    (27.601_508_726_910_19, 4.140_226_309_036_528, 4),
                    (54.972_356_547_334_09, 8.245_853_482_100_113, 8),
                ],
            ),
            (
                file_score,
                46,
                [
                    (39.618_815_493_176_3, 17.828_466_971_929_334, 18),
                    (44.405_512_314_937_8, 11.101_378_078_734_45, 11),
                    (44.924_732_097_974_776, 6.738_709_814_696_216, 7),
                    (68.254_090_364_212_71, 10.238_113_554_631_907, 10),
                ],
            ),
        ] {
            assert_eq!(score.index, index);
            assert!(!score.partial);
            assert_eq!(score.dimensions.len(), expected.len());
            let labels = [
                (
                    "complexity-erosion",
                    "1 functions over the complexity limit",
                ),
                ("duplication", "20 duplicated lines in 2 clone groups"),
                ("ai-hygiene", "6 comment findings"),
                ("safety-escapes", "2 escape hatches and 3 swallowed errors"),
            ];
            for ((dimension, (normalized, exact_points, points)), (name, summary)) in
                score.dimensions.iter().zip(expected).zip(labels)
            {
                assert_eq!(dimension.dimension, name);
                assert_eq!(dimension.summary, summary);
                assert_eq!(dimension.points, points);
                assert!(!dimension.degraded);
                assert_close(dimension.normalized, normalized);
                assert_close(dimension.exact_points, exact_points);
            }
        }
    }

    #[test]
    fn projects_without_functions_have_zero_complexity_erosion() {
        let project = ProjectSlop {
            duplication_state: AnalysisState::Complete,
            ..ProjectSlop::default()
        };

        let score = score_project(&project, &SlopThresholds::default());

        assert_eq!(score.dimensions[0].normalized, 0.0);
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
            after.dimensions[1].summary,
            "Duplication analysis incomplete: budget"
        );
        assert_eq!(
            after.dimensions.iter().map(|d| d.points).sum::<u8>(),
            after.index
        );
    }
}
