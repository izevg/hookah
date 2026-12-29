//! Aggregates verified observations and keeps exposure separate from debt.

mod families;
mod observations;
mod review;

#[cfg(test)]
mod tests;

pub use families::*;
pub use observations::*;
pub use review::*;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{AnalysisState, FileSlop, ProjectSlop, SlopConfig, SlopMode, SlopThresholds, excess};

pub const SCHEMA_VERSION: &str = "2.0.0-evidence";
pub const RULE_VERSION: &str = "2.0.0";
pub const ANALYZER_VERSION: &str = "0.9.0";

/// Compact per-role counters so consumers never confuse empty production exposure with
/// measured-clean production, or hide test-only findings behind a zero production counter.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RoleSlopSummary {
    pub files: u32,
    pub measured_files: u32,
    pub structural_excess: u32,
    pub over_limit_entities: u32,
    pub duplicated_lines: u32,
    pub review_sites: u32,
    pub findings_count: u32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SlopSummary {
    pub structural_excess: u32,
    pub over_limit_entities: u32,
    pub duplicated_lines: u32,
    pub review_sites: u32,
    pub findings_count: u32,
    pub total_findings: u32,
    pub measured_production_files: u32,
    pub measured_test_files: u32,
    pub production: RoleSlopSummary,
    pub test: RoleSlopSummary,
    pub partial: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NativeFileEvidence {
    pub language: Option<&'static str>,
    pub structure_state: AnalysisState,
    pub observations: SourceObservations,
    pub duplication: CloneMeasurement,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CloneMeasurement {
    pub state: AnalysisState,
    pub truncated: bool,
    pub eligible_lines: u64,
    pub eligible_tokens: u64,
    pub duplicated_lines: u64,
    pub duplicated_tokens: u64,
    pub exact_lines: u64,
    pub exact_tokens: u64,
    pub parameterized_lines: u64,
    pub parameterized_tokens: u64,
}

impl NativeFileEvidence {
    fn decision_load(&self) -> u64 {
        self.observations
            .decisions
            .iter()
            .filter(|d| d.complete)
            .filter_map(|d| d.load)
            .fold(0, u64::saturating_add)
    }

    fn decision_incomplete(&self) -> bool {
        self.observations.decisions.iter().any(|d| !d.complete)
    }

    fn review(&self) -> ReviewCounts {
        ReviewCounts {
            handlers: self.observations.handlers.len() as u64,
            placeholders: self.observations.placeholders.len() as u64,
            suppressions: self.observations.suppressions.sites.len() as u64,
            comment_spans: self.observations.comments.spans.len() as u64,
        }
    }

    fn advisory_comments(&self) -> u64 {
        let spans = self
            .observations
            .comments
            .spans
            .iter()
            .filter(|s| s.advisory_only)
            .count();
        let regions = self
            .observations
            .comments
            .regions
            .iter()
            .filter(|r| r.advisory_only)
            .count();
        spans.saturating_add(regions) as u64
    }
}

/// Native observations keyed by file plus per-(role, language) clone bucket reports.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NativeEvidence {
    pub files: BTreeMap<PathBuf, NativeFileEvidence>,
    pub buckets: Vec<CloneBucketEvidence>,
}

impl NativeEvidence {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, path: &Path) -> Option<&NativeFileEvidence> {
        self.files.get(path)
    }
}

impl<const N: usize> From<[(PathBuf, NativeFileEvidence); N]> for NativeEvidence {
    fn from(entries: [(PathBuf, NativeFileEvidence); N]) -> Self {
        Self {
            files: BTreeMap::from(entries),
            buckets: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEvidenceRow {
    pub path: PathBuf,
    pub is_test: bool,
    pub language: Option<&'static str>,
    pub status: &'static str,
    pub sloc: u32,
    pub max_cc: Option<u32>,
    pub decision_load: u64,
    pub structural_excess: u64,
    pub duplicated_lines: u64,
    pub review_sites: u64,
    pub findings: usize,
}

impl FileEvidenceRow {
    /// Lexicographic ordering by individual units (never a unitless sum):
    /// structural excess, duplicated lines, review sites, findings, then SLOC.
    pub fn metric_rank(&self) -> (u64, u64, u64, usize, u32) {
        (
            self.structural_excess,
            self.duplicated_lines,
            self.review_sites,
            self.findings,
            self.sloc,
        )
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct EvidenceVector {
    pub structural: StructuralEvidence,
    pub duplication: DuplicationEvidence,
    pub review: ReviewEvidence,
    pub buckets: Vec<CloneBucketEvidence>,
    production_files: u32,
    measured_production_files: u32,
    production_findings: u32,
    test_summary: RoleSlopSummary,
    test_issues: BTreeSet<String>,
}

impl EvidenceVector {
    pub fn from_project(
        project: &ProjectSlop,
        native: &NativeEvidence,
        config: &SlopConfig,
        selected: Option<&BTreeSet<PathBuf>>,
    ) -> Self {
        let mut result = Self::default();
        let mut samples = StructuralSamples::default();
        let mut production_findings = 0usize;
        let mut production_files = 0usize;
        let mut supported_files = 0usize;
        let mut test_acc = TestAccumulator::default();
        let enabled = config.mode != SlopMode::Off;
        for file in project
            .files
            .iter()
            .filter(|file| enabled && selected.is_none_or(|paths| paths.contains(&file.path)))
        {
            let observations = native.get(&file.path);
            if file.is_test {
                result.record_test_issues(file, observations);
                test_acc.record(file, observations, config);
                continue;
            }
            production_files += 1;
            production_findings += file.findings.len();
            if matches!(
                file.state,
                AnalysisState::Unsupported | AnalysisState::NotApplicable
            ) {
                continue;
            }
            supported_files += 1;
            result.measure_source(
                file,
                observations,
                config,
                &project.duplication_state,
                &mut samples,
            );
        }
        result.finish_families(
            FinishContext {
                enabled,
                config,
                production_files,
                supported_files,
                selected,
            },
            &samples,
            project,
        );
        result.buckets = filter_buckets(&native.buckets, selected);
        result.production_files = count(production_files);
        result.measured_production_files =
            narrow(result.structural.files.max(if !config.rules.complexity {
                supported_files as u64
            } else {
                0
            }));
        result.production_findings = count(production_findings);
        result.test_summary = test_acc.finish();
        result
    }

    fn finish_families(
        &mut self,
        ctx: FinishContext<'_>,
        samples: &StructuralSamples,
        project: &ProjectSlop,
    ) {
        for (coverage, family_enabled) in [
            (&mut self.structural.coverage, ctx.config.rules.complexity),
            (&mut self.duplication.coverage, ctx.config.rules.duplication),
            (
                &mut self.review.coverage,
                ctx.config.rules.comments || ctx.config.rules.escapes,
            ),
        ] {
            coverage.finish(
                ctx.enabled && family_enabled,
                ctx.production_files,
                ctx.supported_files,
            );
        }
        self.structural
            .set_distributions(samples, &ctx.config.thresholds);
        if ctx.enabled && ctx.config.rules.duplication {
            self.duplication.clone_groups = count(
                project
                    .production_clones
                    .iter()
                    .filter(|group| {
                        ctx.selected.is_none_or(|paths| {
                            group
                                .members
                                .iter()
                                .any(|member| paths.contains(&member.path))
                        })
                    })
                    .count(),
            );
        }
    }

    /// Updates exact uncapped role finding counts when a caller filters or projects findings.
    pub fn set_role_findings(&mut self, production: usize, test: usize) {
        self.production_findings = count(production);
        self.test_summary.findings_count = count(test);
    }

    fn record_test_issues(&mut self, file: &FileSlop, observations: Option<&NativeFileEvidence>) {
        for state in [
            &file.state,
            observations.map_or(&file.state, |facts| &facts.duplication.state),
        ] {
            if let AnalysisState::Incomplete(reason) = state {
                self.test_issues.insert(reason.clone());
            }
        }
    }

    fn measure_source(
        &mut self,
        file: &FileSlop,
        observations: Option<&NativeFileEvidence>,
        config: &SlopConfig,
        duplication_state: &AnalysisState,
        samples: &mut StructuralSamples,
    ) {
        if config.rules.complexity {
            self.structural
                .measure(file, observations, &config.thresholds, samples);
        }
        if config.rules.comments || config.rules.escapes {
            self.review.measure(file, observations);
        }
        if config.rules.duplication {
            self.duplication
                .measure(file, observations, duplication_state);
        }
    }

    pub fn partial(&self) -> bool {
        !self.test_issues.is_empty()
            || self
                .buckets
                .iter()
                .any(|bucket| bucket.clone_search_truncated || !bucket.unavailable_peers.is_empty())
            || self
                .coverages()
                .iter()
                .any(|coverage| coverage.status.is_partial())
    }

    pub fn reasons(&self) -> Vec<&str> {
        self.coverages()
            .iter()
            .flat_map(|coverage| &coverage.reasons)
            .chain(&self.test_issues)
            .chain(
                self.buckets
                    .iter()
                    .filter_map(|bucket| bucket.truncation_reason.as_ref()),
            )
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn summary(&self) -> SlopSummary {
        let production = RoleSlopSummary {
            files: self.production_files,
            measured_files: self.measured_production_files,
            structural_excess: narrow(self.structural.excess.total()),
            over_limit_entities: narrow(self.structural.excess.over_limit_entities),
            duplicated_lines: narrow(self.duplication.counts.duplicated_lines),
            review_sites: narrow(self.review.counts.sites()),
            findings_count: self.production_findings,
        };
        let test = self.test_summary;
        SlopSummary {
            structural_excess: production.structural_excess,
            over_limit_entities: production.over_limit_entities,
            duplicated_lines: production.duplicated_lines,
            review_sites: production.review_sites,
            findings_count: production.findings_count,
            total_findings: production
                .findings_count
                .saturating_add(test.findings_count),
            measured_production_files: production.measured_files,
            measured_test_files: test.measured_files,
            production,
            test,
            partial: self.partial(),
        }
    }

    fn coverages(&self) -> [&FamilyCoverage; 3] {
        [
            &self.structural.coverage,
            &self.duplication.coverage,
            &self.review.coverage,
        ]
    }
}

struct FinishContext<'a> {
    enabled: bool,
    config: &'a SlopConfig,
    production_files: usize,
    supported_files: usize,
    selected: Option<&'a BTreeSet<PathBuf>>,
}

impl FileEvidenceRow {
    pub fn measure(
        file: &FileSlop,
        native: Option<&NativeFileEvidence>,
        config: &SlopConfig,
    ) -> Self {
        let structural_excess = if config.rules.complexity {
            StructuralExcess::measure(file, &config.thresholds).total()
        } else {
            0
        };
        let status = if native.is_some_and(|facts| {
            matches!(facts.duplication.state, AnalysisState::Incomplete(_))
                || facts.decision_incomplete()
        }) {
            "incomplete"
        } else {
            file.state.name()
        };
        Self {
            path: file.path.clone(),
            is_test: file.is_test,
            language: native.and_then(|native| native.language),
            status,
            sloc: file.sloc,
            max_cc: file.functions.iter().map(|function| function.cc).max(),
            decision_load: native.map_or(0, NativeFileEvidence::decision_load),
            structural_excess,
            duplicated_lines: native.map_or(u64::from(file.duplicated_lines), |native| {
                native.duplication.duplicated_lines
            }),
            review_sites: native.map_or(0, |native| native.review().sites()),
            findings: file.findings.len(),
        }
    }
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn narrow(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
