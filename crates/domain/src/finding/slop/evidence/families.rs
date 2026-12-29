use super::{AnalysisState, FileSlop, NativeFileEvidence, SlopThresholds, excess};
use crate::slop::{CcDistribution, cc_distribution};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceStatus {
    Complete,
    #[default]
    Empty,
    Disabled,
    Unsupported,
    Incomplete,
    Unavailable,
}

impl EvidenceStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Empty => "empty",
            Self::Disabled => "disabled",
            Self::Unsupported => "unsupported",
            Self::Incomplete => "incomplete",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn is_partial(self) -> bool {
        matches!(self, Self::Incomplete | Self::Unavailable)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FamilyCoverage {
    pub status: EvidenceStatus,
    pub reasons: Vec<String>,
    observed: bool,
}

impl FamilyCoverage {
    fn observe(&mut self, state: &AnalysisState, unavailable: bool) {
        self.observed |= !unavailable;
        if let AnalysisState::Incomplete(reason) = state {
            self.issue(reason);
        }
    }

    fn issue(&mut self, reason: &str) {
        if !self.reasons.iter().any(|known| known == reason) {
            self.reasons.push(reason.into());
        }
    }

    pub(super) fn finish(&mut self, enabled: bool, selected: usize, supported: usize) {
        self.status = if !enabled {
            EvidenceStatus::Disabled
        } else if selected == 0 {
            EvidenceStatus::Empty
        } else if supported == 0 {
            EvidenceStatus::Unsupported
        } else if self.reasons.is_empty() {
            EvidenceStatus::Complete
        } else if self.observed {
            EvidenceStatus::Incomplete
        } else {
            EvidenceStatus::Unavailable
        };
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StructuralExcess {
    pub cc: u64,
    pub nesting: u64,
    pub arity: u64,
    pub function_sloc: u64,
    pub file_sloc: u64,
    pub over_limit_entities: u64,
}

impl StructuralExcess {
    pub fn total(self) -> u64 {
        [
            self.cc,
            self.nesting,
            self.arity,
            self.function_sloc,
            self.file_sloc,
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }

    pub(super) fn measure(file: &FileSlop, limits: &SlopThresholds) -> Self {
        let file_sloc = excess(file.sloc, limits.max_file_sloc);
        let mut result = Self {
            file_sloc: u64::from(file_sloc),
            over_limit_entities: u64::from(file_sloc > 0),
            ..Self::default()
        };
        for function in &file.functions {
            let cc = excess(function.cc, limits.max_cc);
            let nesting = excess(function.max_nesting, limits.max_nesting);
            let arity = excess(function.param_count, limits.max_params);
            let sloc = excess(function.sloc, limits.max_function_sloc);
            add(&mut result.cc, cc);
            add(&mut result.nesting, nesting);
            add(&mut result.arity, arity);
            add(&mut result.function_sloc, sloc);
            add(
                &mut result.over_limit_entities,
                u32::from(cc.max(nesting).max(arity).max(sloc) > 0),
            );
        }
        result
    }

    fn merge(&mut self, other: Self) {
        add(&mut self.cc, other.cc);
        add(&mut self.nesting, other.nesting);
        add(&mut self.arity, other.arity);
        add(&mut self.function_sloc, other.function_sloc);
        add(&mut self.file_sloc, other.file_sloc);
        add(&mut self.over_limit_entities, other.over_limit_entities);
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StructuralEvidence {
    pub coverage: FamilyCoverage,
    pub excess: StructuralExcess,
    pub decision_load: u64,
    pub functions: u64,
    pub files: u64,
    pub sloc: u64,
    pub distribution: Option<CcDistribution>,
}

impl StructuralEvidence {
    pub fn over_limit_fraction(&self) -> Option<f64> {
        ratio(
            self.excess.over_limit_entities,
            self.files.saturating_add(self.functions),
        )
    }

    pub fn excess_per_ksloc(&self) -> Option<f64> {
        ratio(self.excess.total(), self.sloc).map(|rate| rate * 1_000.0)
    }

    pub(super) fn measure(
        &mut self,
        file: &FileSlop,
        native: Option<&NativeFileEvidence>,
        thresholds: &SlopThresholds,
        ccs: &mut Vec<u32>,
    ) {
        let unavailable = native.is_some_and(|native| native.observations.source_unavailable);
        let state = native.map_or(&file.state, |native| &native.structure_state);
        self.coverage.observe(state, unavailable);
        if unavailable {
            return;
        }
        add(&mut self.files, 1_u32);
        add(&mut self.functions, file.functions.len() as u64);
        add(&mut self.sloc, file.sloc);
        self.excess
            .merge(StructuralExcess::measure(file, thresholds));
        ccs.extend(file.functions.iter().map(|function| function.cc));
        if let Some(native) = native {
            add(&mut self.decision_load, native.decision_load());
            if native.decision_incomplete() {
                self.coverage
                    .issue("Decision load has incomplete observations");
            }
        }
    }

    pub(super) fn set_distribution(&mut self, ccs: &[u32]) {
        self.distribution = cc_distribution(ccs);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DuplicationCounts {
    pub duplicated_lines: u64,
    pub duplicated_tokens: u64,
    pub exact_lines: u64,
    pub parameterized_lines: u64,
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
            add(
                &mut self.counts.parameterized_lines,
                clone.parameterized_lines,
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
pub struct ReviewEvidence {
    pub coverage: FamilyCoverage,
    pub counts: ReviewCounts,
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
        }
    }
}

fn add(total: &mut u64, amount: impl Into<u64>) {
    *total = total.saturating_add(amount.into());
}

fn ratio(numerator: u64, exposure: u64) -> Option<f64> {
    if exposure == 0 {
        return None;
    }
    Some(numerator as f64 / exposure as f64)
}
