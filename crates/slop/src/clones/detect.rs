use std::collections::{BTreeMap, btree_map::Entry};

use super::baker::{Encoded, powers};
use super::{Budget, Input};
use crate::evidence::{CloneOccurrence, ClonePair, CloneTruncation, MatchClass};

const MAX_POSTINGS: usize = 2_048;
const MAX_CACHED_DIAGONALS: usize = 16_384;

#[derive(Clone, Copy)]
struct Window {
    occurrence: CloneOccurrence,
    segment_start: usize,
    segment_end: usize,
}

pub(super) struct Verified {
    pub pair: ClonePair,
    pub seed_hash: u64,
}

pub(super) fn matches(
    inputs: &[Input<'_>],
    encoded: &[Encoded<'_>],
    width: usize,
    min_lines: u32,
    budget: &mut Budget<'_>,
    base: u64,
) -> Result<Vec<Verified>, CloneTruncation> {
    if !inputs.iter().any(|input| input.source.len() >= width) {
        return Ok(Vec::new());
    }
    let powers = powers(width, base, budget)?;
    let mut index: BTreeMap<u64, Vec<Window>> = BTreeMap::new();
    let mut matches = Vec::new();
    let mut matcher = Matcher {
        inputs,
        encoded,
        width,
        min_lines,
        ends: BTreeMap::new(),
    };
    for (peer, file) in inputs.iter().enumerate() {
        let source = file.source;
        let encoding = &encoded[peer];
        let mut segment_start = 0;
        for segment_end in source.cuts.iter().copied().chain([source.len()]) {
            if segment_end - segment_start >= width {
                budget.work(width)?;
                let mut hash = encoding.hash(segment_start, width, base);
                let last = segment_end - width;
                for start_token in segment_start..=last {
                    let occurrence = CloneOccurrence { peer, start_token };
                    let current = Window {
                        occurrence,
                        segment_start,
                        segment_end,
                    };
                    budget.work(
                        index
                            .len()
                            .checked_ilog2()
                            .map_or(1, |log| log as usize + 1),
                    )?;
                    let posting = match index.entry(hash) {
                        Entry::Vacant(entry) => {
                            budget.tree_entry::<u64, Vec<Window>>()?;
                            entry.insert(Vec::new())
                        }
                        Entry::Occupied(entry) => entry.into_mut(),
                    };
                    if posting.len() >= MAX_POSTINGS {
                        return Err(CloneTruncation::PostingList);
                    }
                    budget.work(search_cost(posting.len()))?;
                    let eligible = posting.partition_point(|prior| {
                        prior.occurrence.peer != peer
                            || start_token - prior.occurrence.start_token >= width
                    });
                    for &prior in &posting[..eligible] {
                        budget.pair()?;
                        if let Some(pair) = matcher.maximal(prior, current, budget)? {
                            budget.reserve_next(&mut matches)?;
                            matches.push(Verified {
                                pair,
                                seed_hash: hash,
                            });
                        }
                    }
                    budget.reserve_next(posting)?;
                    posting.push(current);
                    if start_token < last {
                        hash = encoding.slide(hash, start_token, width, &powers, base);
                    }
                }
            }
            segment_start = segment_end;
        }
    }
    Ok(matches)
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Diagonal {
    peers: [usize; 2],
    segments: [usize; 2],
    right_starts_earlier: bool,
    distance: usize,
}

impl Diagonal {
    fn new(left: Window, right: Window) -> Self {
        let a = left.occurrence;
        let b = right.occurrence;
        Self {
            peers: [a.peer, b.peer],
            segments: [left.segment_start, right.segment_start],
            right_starts_earlier: b.start_token < a.start_token,
            distance: a.start_token.abs_diff(b.start_token),
        }
    }
}

struct Matcher<'a, 's> {
    inputs: &'a [Input<'s>],
    encoded: &'a [Encoded<'s>],
    width: usize,
    min_lines: u32,
    ends: BTreeMap<Diagonal, usize>,
}

impl Matcher<'_, '_> {
    fn maximal(
        &mut self,
        left: Window,
        right: Window,
        budget: &mut Budget<'_>,
    ) -> Result<Option<ClonePair>, CloneTruncation> {
        let (a, b) = (left.occurrence, right.occurrence);
        let (start, other) = (a.start_token, b.start_token);
        let delta = if a.peer == b.peer {
            other - start
        } else {
            usize::MAX
        };
        if delta < self.width {
            return Ok(None);
        }
        let (x, y) = (&self.encoded[a.peer], &self.encoded[b.peer]);
        budget.work(self.width)?;
        if !x.equal(start, y, other, self.width) {
            return Ok(None);
        }
        let cap = delta
            .min(left.segment_end - start)
            .min(right.segment_end - other);
        let diagonal = Diagonal::new(left, right);
        budget.work(search_cost(self.ends.len()))?;
        let known_end = self.ends.get(&diagonal).copied();
        // An overlapping suffix of a verified match still matches under its renaming.
        // Verify the seed and test left extension at every start even when reusing the suffix.
        let mut length = self
            .width
            .max(known_end.unwrap_or(0).saturating_sub(start))
            .min(cap);
        while length < cap {
            budget.extend()?;
            if x.tag(start, length) != y.tag(other, length) {
                break;
            }
            length += 1;
        }
        let end = start + length;
        if known_end.is_some_and(|known| end > known) {
            budget.work(search_cost(self.ends.len()))?;
            self.ends.insert(diagonal, end);
        } else if known_end.is_none()
            && length > self.width
            && self.ends.len() < MAX_CACHED_DIAGONALS
        {
            budget.work(search_cost(self.ends.len()))?;
            budget.storage(1, 2 * (size_of::<Diagonal>() + size_of::<usize>()) + 48)?;
            self.ends.insert(diagonal, end);
        }
        if start > left.segment_start
            && other > right.segment_start
            && length < delta
            && x.predecessor(start, length) == y.predecessor(other, length)
        {
            return Ok(None);
        }
        for occurrence in [a, b] {
            let source = self.inputs[occurrence.peer].source;
            budget.work_product(search_cost(source.code_lines.len()), 2)?;
            let first = source.lines[occurrence.start_token].0;
            let last = source.lines[occurrence.start_token + length - 1].1;
            let start_line = source.code_lines.partition_point(|&line| line < first);
            let end_line = source.code_lines.partition_point(|&line| line <= last);
            if end_line - start_line < self.min_lines as usize {
                return Ok(None);
            }
        }
        budget.work(length)?;
        let class = if x.symbols[start..start + length] == y.symbols[other..other + length] {
            MatchClass::Exact
        } else {
            MatchClass::Parameterized
        };
        let periodic = x.periodic(start..start + length, budget)?;
        Ok(Some(ClonePair {
            left: a,
            right: b,
            token_count: length,
            class,
            periodic,
        }))
    }
}

pub(super) fn search_cost(size: usize) -> usize {
    size.checked_ilog2().map_or(1, |log| log as usize + 1)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "tests/diagonal.rs"]
mod tests;
