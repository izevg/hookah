//! Aggregates verified observations and keeps exposure separate from debt.

mod families;
mod observations;

#[cfg(test)]
mod tests;

pub use families::*;
pub use observations::*;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use super::{AnalysisState, FileSlop, ProjectSlop, SlopConfig, SlopMode, SlopThresholds, excess};

pub const SCHEMA_VERSION: &str = "2.0.0-evidence";
pub const RULE_VERSION: &str = "2.0.0";
pub const ANALYZER_VERSION: &str = "0.9.0";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SlopSummary {
    pub structural_excess: u32,
    pub over_limit_entities: u32,
    pub duplicated_lines: u32,
    pub review_sites: u32,
    pub findings_count: u32,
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
    pub parameterized_lines: u64,
}

impl NativeFileEvidence {
    fn decision_load(&self) -> u64 {
        self.observations
            .decisions
            .iter()
            .filter(|decision| decision.complete)
            .filter_map(|decision| decision.load)
            .fold(0, u64::saturating_add)
    }

    fn decision_incomplete(&self) -> bool {
        self.observations
            .decisions
            .iter()
            .any(|decision| !decision.complete)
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
            .filter(|span| span.advisory_only)
            .count();
        let regions = self
            .observations
            .comments
            .regions
            .iter()
            .filter(|region| region.advisory_only)
            .count();
        spans.saturating_add(regions) as u64
    }
}

/// Native observations keyed by file. Clone coverage uses the analyzed peer universe.
pub type NativeEvidence = BTreeMap<PathBuf, NativeFileEvidence>;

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
    pub fn debt(&self) -> u64 {
        self.structural_excess
            .saturating_add(self.duplicated_lines)
            .saturating_add(self.review_sites)
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct EvidenceVector {
    pub structural: StructuralEvidence,
    pub duplication: DuplicationEvidence,
    pub review: ReviewEvidence,
    findings_count: u32,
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
        let mut ccs = Vec::new();
        let mut findings = 0;
        let mut production_files = 0;
        let mut supported_files = 0;
        let enabled = config.mode != SlopMode::Off;
        for file in project
            .files
            .iter()
            .filter(|file| enabled && selected.is_none_or(|paths| paths.contains(&file.path)))
        {
            let observations = native.get(&file.path);
            if file.is_test {
                result.record_test_issues(file, observations);
                continue;
            }
            production_files += 1;
            findings += file.findings.len();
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
                &mut ccs,
            );
        }
        for (coverage, family_enabled) in [
            (&mut result.structural.coverage, config.rules.complexity),
            (&mut result.duplication.coverage, config.rules.duplication),
            (
                &mut result.review.coverage,
                config.rules.comments || config.rules.escapes,
            ),
        ] {
            coverage.finish(enabled && family_enabled, production_files, supported_files);
        }
        result.structural.set_distribution(&ccs);
        if enabled && config.rules.duplication {
            result.duplication.clone_groups = count(
                project
                    .production_clones
                    .iter()
                    .filter(|group| {
                        selected.is_none_or(|paths| {
                            group
                                .members
                                .iter()
                                .any(|member| paths.contains(&member.path))
                        })
                    })
                    .count(),
            );
        }
        result.findings_count = count(findings);
        result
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
        ccs: &mut Vec<u32>,
    ) {
        if config.rules.complexity {
            self.structural
                .measure(file, observations, &config.thresholds, ccs);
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
                .coverages()
                .iter()
                .any(|coverage| coverage.status.is_partial())
    }

    pub fn reasons(&self) -> Vec<&str> {
        self.coverages()
            .iter()
            .flat_map(|coverage| &coverage.reasons)
            .chain(&self.test_issues)
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn summary(&self) -> SlopSummary {
        SlopSummary {
            structural_excess: narrow(self.structural.excess.total()),
            over_limit_entities: narrow(self.structural.excess.over_limit_entities),
            duplicated_lines: narrow(self.duplication.counts.duplicated_lines),
            review_sites: narrow(self.review.counts.sites()),
            findings_count: self.findings_count,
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
