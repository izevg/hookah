use std::collections::BTreeSet;
use std::path::PathBuf;

use super::{
    AnalysisState, CloneBucketEvidence, CommentRegion, CommentSpan, FamilyCoverage, FileSlop,
    HandlerSite, NativeFileEvidence, PlaceholderSite, RoleSlopSummary, SlopConfig,
    StructuralExcess, SuppressionSite, add, count, narrow, ratio,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DuplicationCounts {
    pub duplicated_lines: u64,
    pub duplicated_tokens: u64,
    pub exact_lines: u64,
    pub exact_tokens: u64,
    pub parameterized_lines: u64,
    pub parameterized_tokens: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DuplicationEvidence {
    pub coverage: FamilyCoverage,
    pub counts: DuplicationCounts,
    pub clone_groups: u32,
    pub eligible_lines: u64,
    pub eligible_tokens: u64,
    pub clone_search_truncated: bool,
}

impl DuplicationEvidence {
    pub fn duplicated_fraction(&self) -> Option<f64> {
        ratio(self.counts.duplicated_lines, self.eligible_lines)
    }

    pub(super) fn measure(
        &mut self,
        file: &FileSlop,
        native: Option<&NativeFileEvidence>,
        fallback: &AnalysisState,
    ) {
        if let Some(native) = native {
            let clone = &native.duplication;
            self.coverage
                .observe(&clone.state, native.observations.source_unavailable);
            self.clone_search_truncated |= clone.truncated;
            if native.observations.source_unavailable {
                return;
            }
            add(&mut self.eligible_lines, clone.eligible_lines);
            add(&mut self.eligible_tokens, clone.eligible_tokens);
            add(&mut self.counts.duplicated_lines, clone.duplicated_lines);
            add(&mut self.counts.duplicated_tokens, clone.duplicated_tokens);
            add(&mut self.counts.exact_lines, clone.exact_lines);
            add(&mut self.counts.exact_tokens, clone.exact_tokens);
            add(
                &mut self.counts.parameterized_lines,
                clone.parameterized_lines,
            );
            add(
                &mut self.counts.parameterized_tokens,
                clone.parameterized_tokens,
            );
        } else {
            self.coverage.observe(fallback, false);
            add(&mut self.counts.duplicated_lines, file.duplicated_lines);
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReviewCounts {
    pub handlers: u64,
    pub placeholders: u64,
    pub suppressions: u64,
    pub comment_spans: u64,
}

impl ReviewCounts {
    pub fn sites(self) -> u64 {
        self.handlers
            .saturating_add(self.placeholders)
            .saturating_add(self.suppressions)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReviewSiteEvidence {
    pub handlers: Vec<(PathBuf, HandlerSite)>,
    pub placeholders: Vec<(PathBuf, PlaceholderSite)>,
    pub suppressions: Vec<(PathBuf, SuppressionSite)>,
    pub comment_spans: Vec<(PathBuf, CommentSpan)>,
    pub comment_regions: Vec<(PathBuf, CommentRegion)>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReviewEvidence {
    pub coverage: FamilyCoverage,
    pub counts: ReviewCounts,
    pub suppression_affected_lines: u64,
    pub sites: ReviewSiteEvidence,
    pub sloc: u64,
    pub advisory_comments: u64,
}

impl ReviewEvidence {
    pub fn sites_per_ksloc(&self) -> Option<f64> {
        ratio(self.counts.sites(), self.sloc).map(|rate| rate * 1_000.0)
    }

    pub(super) fn measure(&mut self, file: &FileSlop, native: Option<&NativeFileEvidence>) {
        let unavailable = native.is_some_and(|native| native.observations.source_unavailable);
        let state = native.map_or(&file.state, |native| &native.structure_state);
        self.coverage.observe(state, unavailable);
        if unavailable {
            return;
        }
        add(&mut self.sloc, file.sloc);
        if let Some(native) = native {
            let review = native.review();
            add(&mut self.counts.handlers, review.handlers);
            add(&mut self.counts.placeholders, review.placeholders);
            add(&mut self.counts.suppressions, review.suppressions);
            add(&mut self.counts.comment_spans, review.comment_spans);
            add(&mut self.advisory_comments, native.advisory_comments());
            add(
                &mut self.suppression_affected_lines,
                native.observations.suppressions.affected_code_lines.len() as u64,
            );
            self.collect_sites(&file.path, native);
        }
    }

    fn collect_sites(&mut self, path: &std::path::Path, native: &NativeFileEvidence) {
        self.sites.handlers.extend(
            native
                .observations
                .handlers
                .iter()
                .copied()
                .map(|site| (path.to_path_buf(), site)),
        );
        self.sites.placeholders.extend(
            native
                .observations
                .placeholders
                .iter()
                .copied()
                .map(|site| (path.to_path_buf(), site)),
        );
        self.sites.suppressions.extend(
            native
                .observations
                .suppressions
                .sites
                .iter()
                .cloned()
                .map(|site| (path.to_path_buf(), site)),
        );
        self.sites.comment_spans.extend(
            native
                .observations
                .comments
                .spans
                .iter()
                .cloned()
                .map(|span| (path.to_path_buf(), span)),
        );
        self.sites.comment_regions.extend(
            native
                .observations
                .comments
                .regions
                .iter()
                .copied()
                .map(|region| (path.to_path_buf(), region)),
        );
    }
}

#[derive(Default)]
pub(super) struct TestAccumulator {
    files: usize,
    measured_files: usize,
    structural_excess: u64,
    over_limit_entities: u64,
    duplicated_lines: u64,
    review_sites: u64,
    findings: usize,
}

impl TestAccumulator {
    pub(super) fn record(
        &mut self,
        file: &FileSlop,
        observations: Option<&NativeFileEvidence>,
        config: &SlopConfig,
    ) {
        self.files += 1;
        self.findings += file.findings.len();
        let unavailable = observations.is_some_and(|obs| obs.observations.source_unavailable);
        if unavailable
            || matches!(
                file.state,
                AnalysisState::Unsupported | AnalysisState::NotApplicable
            )
            || !file_measured_by_rules(file, config)
        {
            return;
        }
        self.measured_files += 1;
        if config.rules.complexity {
            let excess = StructuralExcess::measure(file, &config.thresholds);
            self.structural_excess = self.structural_excess.saturating_add(excess.total());
            self.over_limit_entities = self
                .over_limit_entities
                .saturating_add(excess.over_limit_entities);
        }
        if config.rules.duplication {
            let dup = observations.map_or(u64::from(file.duplicated_lines), |obs| {
                obs.duplication.duplicated_lines
            });
            self.duplicated_lines = self.duplicated_lines.saturating_add(dup);
        }
        if config.rules.comments || config.rules.escapes {
            let sites = observations.map_or(0, |obs| obs.review().sites());
            self.review_sites = self.review_sites.saturating_add(sites);
        }
    }

    pub(super) fn finish(self) -> RoleSlopSummary {
        RoleSlopSummary {
            files: count(self.files),
            measured_files: count(self.measured_files),
            structural_excess: narrow(self.structural_excess),
            over_limit_entities: narrow(self.over_limit_entities),
            duplicated_lines: narrow(self.duplicated_lines),
            review_sites: narrow(self.review_sites),
            findings_count: count(self.findings),
        }
    }
}

pub(super) fn file_measured_by_rules(file: &FileSlop, config: &SlopConfig) -> bool {
    if config.mode == super::SlopMode::Off {
        return false;
    }
    if config.rules.complexity
        || config.rules.duplication
        || config.rules.comments
        || config.rules.escapes
    {
        return true;
    }
    config.rules.ui_a11y
        && file
            .path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext, "tsx" | "jsx"))
}

pub(super) fn filter_buckets(
    buckets: &[CloneBucketEvidence],
    selected: Option<&BTreeSet<PathBuf>>,
    selected_scopes: &BTreeSet<(bool, &'static str)>,
) -> Vec<CloneBucketEvidence> {
    match selected {
        None => buckets.to_vec(),
        Some(paths) => buckets
            .iter()
            .filter(|bucket| {
                if bucket.peers.is_empty() {
                    selected_scopes.contains(&(bucket.is_test, bucket.language))
                } else {
                    bucket.peers.iter().any(|peer| paths.contains(peer))
                }
            })
            .cloned()
            .collect(),
    }
}

impl super::FileEvidenceRow {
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
