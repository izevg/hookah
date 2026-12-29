use std::collections::{BTreeMap, BTreeSet};

use hookah_domain::slop::{CloneGroup, CloneMember};

use super::baker::Encoded;
use super::detect::{Verified, search_cost};
use super::{Budget, Clones, Input, sort_work};
use crate::evidence::{
    CloneCoverage, CloneOccurrence, ClonePair, CloneTruncation, MatchClass, PeerCloneCoverage,
};

const DISPLAY_GROUPS: usize = 128;

#[derive(Default)]
struct Intervals {
    tokens: Vec<(u64, u64)>,
    lines: Vec<(u64, u64)>,
}

struct Group {
    length: usize,
    class: MatchClass,
    members: BTreeSet<CloneOccurrence>,
}

/// Precharged incremental interval builder so qualified prefix coverage can always be finalized
/// even after a later budget cap terminates search mid-bucket.
pub(super) struct CoverageBuilder {
    intervals: Vec<[Intervals; 3]>,
}

impl CoverageBuilder {
    pub(super) fn new(
        inputs: &[Input<'_>],
        budget: &mut Budget<'_>,
    ) -> Result<Self, CloneTruncation> {
        let mut intervals = budget.alloc_vec(inputs.len())?;
        // Precharge the output vector up front so finish() never fails on memory.
        budget.storage(inputs.len(), size_of::<PeerCloneCoverage>())?;
        intervals.resize_with(inputs.len(), || {
            std::array::from_fn::<_, 3, _>(|_| Intervals::default())
        });
        Ok(Self { intervals })
    }

    pub(super) fn record_pair(
        &mut self,
        inputs: &[Input<'_>],
        pair: ClonePair,
        budget: &mut Budget<'_>,
    ) -> Result<(), CloneTruncation> {
        let class = match pair.class {
            MatchClass::Exact => 0,
            MatchClass::Parameterized => 1,
        };
        let specs = [
            member_interval(inputs, pair.left, pair.token_count)?,
            member_interval(inputs, pair.right, pair.token_count)?,
        ];
        let (work, bytes) = self.pair_cost(inputs, &specs, class)?;
        budget.charge_work_and_storage(work, bytes)?;
        for spec in specs {
            for kind in [class, 2] {
                let target = &mut self.intervals[spec.peer][kind];
                grow_precharged(&mut target.tokens)?;
                target.tokens.push(spec.tokens);
                grow_precharged(&mut target.lines)?;
                target.lines.push(spec.lines);
            }
        }
        Ok(())
    }

    fn pair_cost(
        &self,
        inputs: &[Input<'_>],
        specs: &[MemberInterval; 2],
        class: usize,
    ) -> Result<(usize, usize), CloneTruncation> {
        let mut work = 0usize;
        let mut bytes = size_of::<ClonePair>();
        let mut pending = [((0usize, 0usize), 0usize, 0usize); 4];
        let mut pending_len = 0usize;
        for spec in specs {
            let line_search = 2usize
                .checked_mul(search_cost(inputs[spec.peer].source.code_lines.len()))
                .ok_or(CloneTruncation::Arithmetic)?;
            work = work
                .checked_add(2)
                .and_then(|w| w.checked_add(line_search.checked_mul(2)?))
                .ok_or(CloneTruncation::Arithmetic)?;
            for kind in [class, 2] {
                let key = (spec.peer, kind);
                let index = match pending[..pending_len].iter().position(|e| e.0 == key) {
                    Some(pos) => pos,
                    None => {
                        let slot = &self.intervals[spec.peer][kind];
                        pending[pending_len] = (key, slot.tokens.len(), slot.tokens.capacity());
                        pending_len += 1;
                        pending_len - 1
                    }
                };
                let (len, cap) = (pending[index].1, pending[index].2);
                let (next_len, next_cap, elem_charge) = simulate_push(len, cap)?;
                work = work
                    .checked_add(
                        sort_delta(len, next_len)?
                            .checked_mul(2)
                            .ok_or(CloneTruncation::Arithmetic)?,
                    )
                    .ok_or(CloneTruncation::Arithmetic)?;
                bytes = bytes
                    .checked_add(
                        elem_charge
                            .checked_mul(2 * size_of::<(u64, u64)>())
                            .ok_or(CloneTruncation::Arithmetic)?,
                    )
                    .ok_or(CloneTruncation::Arithmetic)?;
                pending[index] = (key, next_len, next_cap);
            }
        }
        Ok((work, bytes))
    }

    pub(super) fn finish(
        self,
        inputs: &[Input<'_>],
    ) -> Result<Vec<PeerCloneCoverage>, CloneTruncation> {
        let mut out = Vec::new();
        out.try_reserve_exact(inputs.len())
            .map_err(|_| CloneTruncation::Memory)?;
        for (input, [exact, parameterized, union]) in inputs.iter().zip(self.intervals) {
            let lines = &input.source.code_lines;
            out.push(PeerCloneCoverage {
                eligible: CloneCoverage {
                    tokens: input.source.len() as u64,
                    code_lines: lines.len() as u64,
                },
                exact: covered_precharged(exact, lines)?,
                parameterized: covered_precharged(parameterized, lines)?,
                union: covered_precharged(union, lines)?,
            });
        }
        Ok(out)
    }
}

#[derive(Clone, Copy)]
struct MemberInterval {
    peer: usize,
    tokens: (u64, u64),
    lines: (u64, u64),
}

fn member_interval(
    inputs: &[Input<'_>],
    member: CloneOccurrence,
    token_count: usize,
) -> Result<MemberInterval, CloneTruncation> {
    let source = inputs[member.peer].source;
    let start = member.start_token;
    let end = start
        .checked_add(token_count)
        .ok_or(CloneTruncation::Arithmetic)?;
    let line_start = u64::from(source.lines[start].0);
    let line_end = u64::from(source.lines[end - 1].1)
        .checked_add(1)
        .ok_or(CloneTruncation::Arithmetic)?;
    Ok(MemberInterval {
        peer: member.peer,
        tokens: (start as u64, end as u64),
        lines: (line_start, line_end),
    })
}

fn simulate_push(len: usize, cap: usize) -> Result<(usize, usize, usize), CloneTruncation> {
    let next_len = len.checked_add(1).ok_or(CloneTruncation::Arithmetic)?;
    if len == cap {
        let growth = cap.max(1);
        let next_cap = cap.checked_add(growth).ok_or(CloneTruncation::Arithmetic)?;
        let charge = if cap == 0 { 1 } else { next_cap };
        Ok((next_len, next_cap, charge))
    } else {
        Ok((next_len, cap, 0))
    }
}

fn grow_precharged<T>(entries: &mut Vec<T>) -> Result<(), CloneTruncation> {
    let capacity = entries.capacity();
    if entries.len() == capacity {
        entries
            .try_reserve_exact(capacity.max(1))
            .map_err(|_| CloneTruncation::Memory)?;
    }
    Ok(())
}

fn sort_delta(before: usize, after: usize) -> Result<usize, CloneTruncation> {
    Ok(sort_work(after)?.saturating_sub(sort_work(before)?))
}

pub(super) fn finalize(
    inputs: &[Input<'_>],
    encoded: &[Encoded<'_>],
    coverage: CoverageBuilder,
    pairs: Vec<Verified>,
    search_truncation: Option<CloneTruncation>,
    budget: &mut Budget<'_>,
) -> Result<Clones, CloneTruncation> {
    let coverage = coverage.finish(inputs)?;
    let (groups, display_truncation) = if search_truncation.is_some() {
        (Vec::new(), None)
    } else {
        match display(inputs, encoded, &pairs, budget) {
            Ok(groups) => (groups, None),
            Err(reason) => (Vec::new(), Some(reason)),
        }
    };
    let mut out_pairs = Vec::new();
    out_pairs
        .try_reserve_exact(pairs.len())
        .map_err(|_| CloneTruncation::Memory)?;
    out_pairs.extend(pairs.into_iter().map(|item| item.pair));
    Ok(Clones {
        groups,
        coverage,
        pairs: out_pairs,
        search_truncation,
        display_truncation,
    })
}

pub(super) fn exact_single_pair_coverage_bytes(peers: usize) -> usize {
    peers * (size_of::<[Intervals; 3]>() + size_of::<PeerCloneCoverage>())
        + 8 * size_of::<(u64, u64)>()
        + size_of::<ClonePair>()
}

#[cfg(test)]
fn coverage(
    inputs: &[Input<'_>],
    pairs: &[Verified],
    budget: &mut Budget<'_>,
) -> Result<Vec<PeerCloneCoverage>, CloneTruncation> {
    let mut builder = CoverageBuilder::new(inputs, budget)?;
    for item in pairs {
        builder.record_pair(inputs, item.pair, budget)?;
    }
    builder.finish(inputs)
}

fn covered_precharged(
    mut intervals: Intervals,
    lines: &[u32],
) -> Result<CloneCoverage, CloneTruncation> {
    Ok(CloneCoverage {
        tokens: union_count(&mut intervals.tokens, |lo, hi| hi - lo)?,
        code_lines: union_count(&mut intervals.lines, |lo, hi| {
            let first = lines.partition_point(|&line| u64::from(line) < lo);
            let after = lines.partition_point(|&line| u64::from(line) < hi);
            (after - first) as u64
        })?,
    })
}

#[cfg(test)]
fn covered(
    intervals: Intervals,
    lines: &[u32],
    budget: &mut Budget<'_>,
) -> Result<CloneCoverage, CloneTruncation> {
    budget.sort(intervals.tokens.len())?;
    budget.sort(intervals.lines.len())?;
    budget.work_product(intervals.lines.len(), 2 * search_cost(lines.len()))?;
    covered_precharged(intervals, lines)
}

pub(super) fn union_count(
    ranges: &mut [(u64, u64)],
    measure: impl Fn(u64, u64) -> u64,
) -> Result<u64, CloneTruncation> {
    ranges.sort_unstable();
    let mut after = 0;
    let mut covered = 0u64;
    for &(lo, hi) in ranges.iter() {
        let lo = lo.max(after);
        if lo < hi {
            covered = covered
                .checked_add(measure(lo, hi))
                .ok_or(CloneTruncation::Arithmetic)?;
            after = hi;
        }
    }
    Ok(covered)
}

fn display(
    inputs: &[Input<'_>],
    encoded: &[Encoded<'_>],
    pairs: &[Verified],
    budget: &mut Budget<'_>,
) -> Result<Vec<CloneGroup>, CloneTruncation> {
    let mut by_content: BTreeMap<_, Vec<Group>> = BTreeMap::new();
    for item in pairs {
        let pair = item.pair;
        // Periodic matches remain in evidence and coverage, even when omitted from the legacy view.
        if pair.periodic {
            continue;
        }
        let key = (pair.token_count, pair.class, item.seed_hash);
        budget.work(search_cost(by_content.len()))?;
        budget.storage(1, 224)?;
        let candidates = by_content.entry(key).or_default();
        let mut matching = None;
        for (index, group) in candidates.iter().enumerate() {
            if let Some(&sample) = group.members.first() {
                budget.work(group.length)?;
                if same_content(encoded, sample, pair.left, group.length, group.class) {
                    matching = Some(index);
                    break;
                }
            }
        }
        let group = if let Some(index) = matching {
            &mut candidates[index]
        } else {
            candidates.push(Group {
                length: pair.token_count,
                class: pair.class,
                members: BTreeSet::new(),
            });
            let last = candidates.len() - 1;
            &mut candidates[last]
        };
        budget.work_product(2, search_cost(group.members.len()))?;
        group.members.extend([pair.left, pair.right]);
    }

    let count = by_content.values().map(Vec::len).sum();
    budget.sort(count)?;
    budget.storage(count, size_of::<Group>())?;
    let mut candidates: Vec<_> = by_content.into_values().flatten().collect();
    candidates.sort_unstable_by(|a, b| {
        b.length
            .cmp(&a.length)
            .then_with(|| a.members.first().cmp(&b.members.first()))
            .then_with(|| a.class.cmp(&b.class))
    });
    let mut retained = Vec::new();
    for candidate in candidates {
        if retained.len() == DISPLAY_GROUPS {
            break;
        }
        if !subsumed(&retained, &candidate, budget)? {
            retained.push(candidate);
        }
    }
    retained
        .iter()
        .enumerate()
        .map(|(index, group)| {
            budget.storage(group.members.len(), size_of::<CloneMember>() * 6)?;
            let members = group
                .members
                .iter()
                .map(|member| {
                    let input = inputs[member.peer];
                    budget.storage(input.path.as_os_str().len(), 6)?;
                    budget.work_product(search_cost(input.source.code_lines.len()), 2)?;
                    clone_member(input, member.start_token, group.length)
                })
                .collect::<Result<_, _>>()?;
            Ok(CloneGroup {
                id: format!("clone-group-{}", index + 1),
                token_count: group.length,
                members,
            })
        })
        .collect()
}

fn same_content(
    encoded: &[Encoded<'_>],
    a: CloneOccurrence,
    b: CloneOccurrence,
    length: usize,
    class: MatchClass,
) -> bool {
    let (x, y) = (&encoded[a.peer], &encoded[b.peer]);
    let (start, other) = (a.start_token, b.start_token);
    match class {
        MatchClass::Exact => x.symbols[start..start + length] == y.symbols[other..other + length],
        MatchClass::Parameterized => x.equal(start, y, other, length),
    }
}

fn subsumed(
    prior: &[Group],
    candidate: &Group,
    budget: &mut Budget<'_>,
) -> Result<bool, CloneTruncation> {
    for parent in prior {
        budget.work(1)?;
        if parent.class != candidate.class {
            continue;
        }
        let mut covers_all = true;
        for member in &candidate.members {
            budget.work(search_cost(parent.members.len()))?;
            if !parent
                .members
                .range(..=member)
                .next_back()
                .is_some_and(|outer| {
                    outer.peer == member.peer
                        && member.start_token - outer.start_token
                            <= parent.length - candidate.length
                })
            {
                covers_all = false;
                break;
            }
        }
        if covers_all {
            return Ok(true);
        }
    }
    Ok(false)
}

fn clone_member(
    input: Input<'_>,
    start: usize,
    length: usize,
) -> Result<CloneMember, CloneTruncation> {
    let source = input.source;
    let start_line = source.lines[start].0;
    let end_line = source.lines[start + length - 1].1;
    let first = source.code_lines.partition_point(|&line| line < start_line);
    let after = source.code_lines.partition_point(|&line| line <= end_line);
    Ok(CloneMember {
        path: input.path.into(),
        start_line,
        end_line,
        token_count: length,
        line_count: u32::try_from(after - first).map_err(|_| CloneTruncation::Arithmetic)?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "tests/groups/mod.rs"]
mod tests;
