use std::collections::BTreeMap;

use super::{AnalysisState, DecisionKind, FileSlop, NativeFileEvidence, SlopThresholds, excess};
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
    pub(super) fn observe(&mut self, state: &AnalysisState, unavailable: bool) {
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

/// Independent per-metric population and distribution.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MetricPopulation {
    pub excess: u64,
    pub over_limit: u64,
    pub n: u64,
    pub p50: Option<u32>,
    pub p90: Option<u32>,
    pub max: Option<u32>,
}

impl MetricPopulation {
    fn from_samples(values: &[u32], limit: u32, excess_sum: u64) -> Self {
        let dist = cc_distribution(values);
        let over_limit = values.iter().filter(|&&v| v > limit).count() as u64;
        Self {
            excess: excess_sum,
            over_limit,
            n: values.len() as u64,
            p50: dist.map(|d| d.p50),
            p90: dist.map(|d| d.p90),
            max: dist.map(|d| d.max),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StructuralMetrics {
    pub cc: MetricPopulation,
    pub nesting: MetricPopulation,
    pub arity: MetricPopulation,
    pub function_sloc: MetricPopulation,
    pub file_sloc: MetricPopulation,
}

#[derive(Default)]
pub(super) struct StructuralSamples {
    pub cc: Vec<u32>,
    pub nesting: Vec<u32>,
    pub arity: Vec<u32>,
    pub function_sloc: Vec<u32>,
    pub file_sloc: Vec<u32>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StructuralEvidence {
    pub coverage: FamilyCoverage,
    pub excess: StructuralExcess,
    pub metrics: StructuralMetrics,
    pub decision_load: u64,
    pub decision_events: u64,
    pub decision_histogram: BTreeMap<(u32, DecisionKind), u64>,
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
        samples: &mut StructuralSamples,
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
        samples.file_sloc.push(file.sloc);
        for function in &file.functions {
            samples.cc.push(function.cc);
            samples.nesting.push(function.max_nesting);
            samples.arity.push(function.param_count);
            samples.function_sloc.push(function.sloc);
        }
        if let Some(native) = native {
            add(&mut self.decision_load, native.decision_load());
            for decision in &native.observations.decisions {
                add(&mut self.decision_events, decision.event_count);
                for (&key, &count) in &decision.histogram {
                    let slot = self.decision_histogram.entry(key).or_insert(0);
                    add(slot, count);
                }
            }
            if native.decision_incomplete() {
                self.coverage
                    .issue("Decision load has incomplete observations");
            }
        }
    }

    pub(super) fn set_distributions(
        &mut self,
        samples: &StructuralSamples,
        limits: &SlopThresholds,
    ) {
        self.distribution = cc_distribution(&samples.cc);
        self.metrics = StructuralMetrics {
            cc: MetricPopulation::from_samples(&samples.cc, limits.max_cc, self.excess.cc),
            nesting: MetricPopulation::from_samples(
                &samples.nesting,
                limits.max_nesting,
                self.excess.nesting,
            ),
            arity: MetricPopulation::from_samples(
                &samples.arity,
                limits.max_params,
                self.excess.arity,
            ),
            function_sloc: MetricPopulation::from_samples(
                &samples.function_sloc,
                limits.max_function_sloc,
                self.excess.function_sloc,
            ),
            file_sloc: MetricPopulation::from_samples(
                &samples.file_sloc,
                limits.max_file_sloc,
                self.excess.file_sloc,
            ),
        };
    }
}

pub(super) fn add(total: &mut u64, amount: impl Into<u64>) {
    *total = total.saturating_add(amount.into());
}

pub(super) fn ratio(numerator: u64, exposure: u64) -> Option<f64> {
    if exposure == 0 {
        return None;
    }
    Some(numerator as f64 / exposure as f64)
}
