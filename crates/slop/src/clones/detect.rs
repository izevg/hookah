use std::collections::{BTreeMap, btree_map::Entry};

use super::baker::{Encoded, powers};
use super::groups::CoverageBuilder;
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

pub(super) struct Search<'a, 's> {
    pub inputs: &'a [Input<'s>],
    pub encoded: &'a [Encoded<'s>],
    pub width: usize,
    pub min_lines: u32,
    pub base: u64,
}

pub(super) struct MatchResult {
    pub pairs: Vec<Verified>,
    pub truncated: Option<CloneTruncation>,
}

pub(super) fn matches(
    search: Search<'_, '_>,
    coverage: Option<&mut CoverageBuilder>,
    budget: &mut Budget<'_>,
) -> MatchResult {
    let mut pairs = Vec::new();
    let truncated = collect_matches(search, coverage, &mut pairs, budget).err();
    MatchResult { pairs, truncated }
}

fn collect_matches(
    search: Search<'_, '_>,
    coverage: Option<&mut CoverageBuilder>,
    matches: &mut Vec<Verified>,
    budget: &mut Budget<'_>,
) -> Result<(), CloneTruncation> {
    if !search
        .inputs
        .iter()
        .any(|input| input.source.len() >= search.width)
    {
        return Ok(());
    }
    let powers = powers(search.width, search.base, budget)?;
    let mut index: BTreeMap<u64, Vec<Window>> = BTreeMap::new();
    let mut matcher = Matcher {
        inputs: search.inputs,
        encoded: search.encoded,
        width: search.width,
        min_lines: search.min_lines,
        ends: BTreeMap::new(),
    };
    let mut state = ScanState {
        inputs: search.inputs,
        base: search.base,
        powers: &powers,
        index: &mut index,
        matcher: &mut matcher,
        coverage,
        matches,
    };
    for (peer, file) in search.inputs.iter().enumerate() {
        let mut segment_start = 0;
        for segment_end in file.source.cuts.iter().copied().chain([file.source.len()]) {
            if segment_end - segment_start >= search.width {
                state.scan_segment(peer, segment_start, segment_end, budget)?;
            }
            segment_start = segment_end;
        }
    }
    Ok(())
}

struct ScanState<'a, 's> {
    inputs: &'a [Input<'s>],
    base: u64,
    powers: &'a [u64],
    index: &'a mut BTreeMap<u64, Vec<Window>>,
    matcher: &'a mut Matcher<'a, 's>,
    coverage: Option<&'a mut CoverageBuilder>,
    matches: &'a mut Vec<Verified>,
}

impl ScanState<'_, '_> {
    fn scan_segment(
        &mut self,
        peer: usize,
        segment_start: usize,
        segment_end: usize,
        budget: &mut Budget<'_>,
    ) -> Result<(), CloneTruncation> {
        let width = self.matcher.width;
        let encoding = &self.matcher.encoded[peer];
        budget.work(width)?;
        let mut hash = encoding.hash(segment_start, width, self.base);
        let last = segment_end - width;
        for start_token in segment_start..=last {
            let current = Window {
                occurrence: CloneOccurrence { peer, start_token },
                segment_start,
                segment_end,
            };
            self.index_window(hash, current, budget)?;
            if start_token < last {
                hash = encoding.slide(hash, start_token, width, self.powers, self.base);
            }
        }
        Ok(())
    }

    fn index_window(
        &mut self,
        hash: u64,
        current: Window,
        budget: &mut Budget<'_>,
    ) -> Result<(), CloneTruncation> {
        let peer = current.occurrence.peer;
        let start_token = current.occurrence.start_token;
        let width = self.matcher.width;
        budget.work(search_cost(self.index.len()))?;
        let index_len = self.index.len();
        let posting = match self.index.entry(hash) {
            Entry::Vacant(entry) => {
                budget.tree_entry::<u64, Vec<Window>>(index_len)?;
                entry.insert(Vec::new())
            }
            Entry::Occupied(entry) => entry.into_mut(),
        };
        if posting.len() >= MAX_POSTINGS {
            return Err(CloneTruncation::PostingList);
        }
        budget.work(search_cost(posting.len()))?;
        let eligible = posting.partition_point(|prior| {
            prior.occurrence.peer != peer || start_token - prior.occurrence.start_token >= width
        });
        for &prior in &posting[..eligible] {
            budget.pair()?;
            if let Some(pair) = self.matcher.maximal(prior, current, budget)? {
                budget.reserve_next(self.matches)?;
                if let Some(coverage) = self.coverage.as_deref_mut() {
                    coverage.record_pair(self.inputs, pair, budget)?;
                }
                self.matches.push(Verified {
                    pair,
                    seed_hash: hash,
                });
            }
        }
        budget.reserve_next(posting)?;
        posting.push(current);
        Ok(())
    }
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
        let verified = self
            .width
            .max(known_end.unwrap_or(0).saturating_sub(start))
            .min(cap);
        let mut length = verified;
        for offset in verified..cap {
            budget.extend()?;
            if x.tag(start, offset) != y.tag(other, offset) {
                break;
            }
            length = offset + 1;
        }
        self.cache_diagonal(diagonal, known_end, start + length, length, budget)?;
        if self.can_extend_left(left, right, length, delta) {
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

    fn can_extend_left(&self, left: Window, right: Window, length: usize, delta: usize) -> bool {
        let (a, b) = (left.occurrence, right.occurrence);
        let (start, other) = (a.start_token, b.start_token);
        let (x, y) = (&self.encoded[a.peer], &self.encoded[b.peer]);
        start > left.segment_start
            && other > right.segment_start
            && length < delta
            && x.predecessor(start, length) == y.predecessor(other, length)
    }

    fn cache_diagonal(
        &mut self,
        diagonal: Diagonal,
        known_end: Option<usize>,
        end: usize,
        length: usize,
        budget: &mut Budget<'_>,
    ) -> Result<(), CloneTruncation> {
        if known_end.is_some_and(|known| end > known) {
            budget.work(search_cost(self.ends.len()))?;
            self.ends.insert(diagonal, end);
        } else if known_end.is_none()
            && length > self.width
            && self.ends.len() < MAX_CACHED_DIAGONALS
        {
            let ends_len = self.ends.len();
            budget.work(search_cost(ends_len))?;
            budget.tree_entry::<Diagonal, usize>(ends_len)?;
            self.ends.insert(diagonal, end);
        }
        Ok(())
    }
}

pub(super) fn search_cost(size: usize) -> usize {
    size.checked_ilog2().map_or(1, |log| log as usize + 1)
}

pub(super) fn posting_first_entry_bytes() -> Result<usize, CloneTruncation> {
    let node = Budget::tree_first_node_bytes::<u64, Vec<Window>>()?;
    size_of::<u64>()
        .checked_add(node)
        .and_then(|n| n.checked_add(size_of::<Window>()))
        .ok_or(CloneTruncation::Arithmetic)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "tests/diagonal.rs"]
mod tests;
