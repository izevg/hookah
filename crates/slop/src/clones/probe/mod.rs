//! Internal test probe for real counting-allocator regression tests.

use std::path::Path;

use hookah_domain::slop::SlopThresholds;

use super::baker::{BASE, Encoded, Symbol};
use super::groups::CoverageBuilder;
use super::{Input, Resources, Source, detect, groups};
use crate::evidence::{CloneOccurrence, ClonePair, CloneTruncation, MatchClass};

pub fn exact_single_pair_coverage_allowance() -> usize {
    groups::exact_single_pair_coverage_bytes(2)
}

pub fn exact_posting_first_entry_allowance() -> usize {
    detect::posting_first_entry_bytes().unwrap_or(0)
}

pub struct CoverageFixture {
    source: Source,
    pair: ClonePair,
}

impl CoverageFixture {
    pub fn new() -> Self {
        let source = Source {
            symbols: vec![Symbol::Fixed(0), Symbol::Fixed(1)],
            lines: vec![(1, 1), (2, 2)],
            code_lines: vec![1, 2],
            cuts: Vec::new(),
        };
        let pair = ClonePair {
            left: CloneOccurrence {
                peer: 0,
                start_token: 0,
            },
            right: CloneOccurrence {
                peer: 1,
                start_token: 0,
            },
            token_count: 2,
            class: MatchClass::Exact,
            periodic: false,
        };
        Self { source, pair }
    }

    pub fn run(
        &self,
        allowance: usize,
        repetitions: usize,
    ) -> (Result<(), CloneTruncation>, usize) {
        let files = [
            Input {
                path: Path::new("a"),
                source: &self.source,
            },
            Input {
                path: Path::new("b"),
                source: &self.source,
            },
        ];
        let mut resources = Resources::new(&SlopThresholds::default());
        resources.bytes = allowance;
        let result = (|| {
            let mut budget = resources.bucket();
            let mut builder = CoverageBuilder::new(&files, &mut budget)?;
            for _ in 0..repetitions {
                builder.record_pair(&files, self.pair, &mut budget)?;
            }
            builder.finish(&files).map(|_| ())
        })();
        let charged = allowance.saturating_sub(resources.bytes);
        (result, charged)
    }
}

impl Default for CoverageFixture {
    fn default() -> Self {
        Self::new()
    }
}

pub struct PostingFixture {
    source: Source,
}

impl PostingFixture {
    pub fn new(token_count: usize) -> Self {
        let symbols = (0..token_count).map(|i| Symbol::Fixed(i as u32)).collect();
        let lines = (1..=token_count as u32).map(|line| (line, line)).collect();
        let code_lines = (1..=token_count as u32).collect();
        let source = Source {
            symbols,
            lines,
            code_lines,
            cuts: Vec::new(),
        };
        Self { source }
    }

    /// Prepares `Encoded` before invoking `measure`, so callers can reset allocator counters
    /// strictly around `detect::matches`.
    pub fn run_measured<R>(
        &self,
        allowance: usize,
        measure: impl FnOnce(&dyn Fn() -> (Option<CloneTruncation>, usize)) -> R,
    ) -> R {
        let files = [Input {
            path: Path::new("a"),
            source: &self.source,
        }];
        let mut setup = Resources::new(&SlopThresholds::default());
        let encoded = match Encoded::new(&self.source, &mut setup.bucket()) {
            Ok(encoded) => [encoded],
            Err(reason) => return measure(&|| (Some(reason), 0)),
        };
        let work = || {
            let mut resources = Resources::new(&SlopThresholds::default());
            resources.bytes = allowance;
            let result = detect::matches(
                detect::Search {
                    inputs: &files,
                    encoded: &encoded,
                    width: 1,
                    min_lines: 1,
                    base: BASE,
                },
                None,
                &mut resources.bucket(),
            );
            let charged = allowance.saturating_sub(resources.bytes);
            (result.truncated, charged)
        };
        measure(&work)
    }
}
