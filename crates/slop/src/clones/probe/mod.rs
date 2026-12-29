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

pub fn exact_single_pair_display_allowance() -> usize {
    groups::exact_single_pair_display_bytes(1, 1).unwrap_or(0)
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

pub struct DisplayFixture {
    source: Source,
}

impl DisplayFixture {
    /// Builds two peers with `pair_count` distinct non-periodic exact width-2 clone pairs,
    /// separated by clone cuts so each pair forms its own content group.
    pub fn new(pair_count: usize) -> Self {
        let mut symbols = Vec::with_capacity(pair_count * 2);
        let mut lines = Vec::with_capacity(pair_count * 2);
        let mut code_lines = Vec::with_capacity(pair_count * 2);
        let mut cuts = Vec::with_capacity(pair_count.saturating_sub(1));
        for index in 0..pair_count {
            if index > 0 {
                cuts.push(index * 2);
            }
            let base = (index * 2) as u32;
            symbols.push(Symbol::Fixed(base));
            symbols.push(Symbol::Fixed(base + 1));
            lines.push((base + 1, base + 1));
            lines.push((base + 2, base + 2));
            code_lines.push(base + 1);
            code_lines.push(base + 2);
        }
        Self {
            source: Source {
                symbols,
                lines,
                code_lines,
                cuts,
            },
        }
    }

    /// Runs encoding and match verification outside `measure`, then runs `groups::display`
    /// and drops its output strictly inside `measure`.
    pub fn run_measured<R>(
        &self,
        allowance: usize,
        measure: impl FnOnce(&dyn Fn() -> (Result<usize, CloneTruncation>, usize)) -> R,
    ) -> R {
        let files = [
            Input {
                path: Path::new("0"),
                source: &self.source,
            },
            Input {
                path: Path::new("1"),
                source: &self.source,
            },
        ];
        let mut setup = Resources::new(&SlopThresholds::default());
        let mut setup_budget = setup.bucket();
        let encoded = match (
            Encoded::new(&self.source, &mut setup_budget),
            Encoded::new(&self.source, &mut setup_budget),
        ) {
            (Ok(left), Ok(right)) => [left, right],
            (Err(reason), _) | (_, Err(reason)) => return measure(&|| (Err(reason), 0)),
        };
        let verified = detect::matches(
            detect::Search {
                inputs: &files,
                encoded: &encoded,
                width: 2,
                min_lines: 2,
                base: BASE,
            },
            None,
            &mut setup_budget,
        )
        .pairs;
        let work = || {
            let mut resources = Resources::new(&SlopThresholds::default());
            resources.bytes = allowance;
            let result = groups::display(&files, &encoded, &verified, &mut resources.bucket())
                .map(|groups| groups.len());
            let charged = allowance.saturating_sub(resources.bytes);
            (result, charged)
        };
        measure(&work)
    }
}
