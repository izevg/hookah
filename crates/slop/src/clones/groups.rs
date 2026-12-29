use std::collections::{BTreeMap, BTreeSet};

use hookah_domain::slop::{CloneGroup, CloneMember};

use super::baker::Encoded;
use super::detect::{Verified, search_cost};
use super::{Budget, Clones, Input};
use crate::evidence::{
    CloneCoverage, CloneOccurrence, CloneTruncation, MatchClass, PeerCloneCoverage,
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

pub(super) fn finalize(
    inputs: &[Input<'_>],
    encoded: &[Encoded<'_>],
    pairs: Vec<Verified>,
    budget: &mut Budget<'_>,
) -> Result<Clones, CloneTruncation> {
    let coverage = coverage(inputs, &pairs, budget)?;
    budget.storage(pairs.len(), size_of::<crate::evidence::ClonePair>())?;
    let (groups, display_truncation) = match display(inputs, encoded, &pairs, budget) {
        Ok(groups) => (groups, None),
        Err(reason) => (Vec::new(), Some(reason)),
    };
    Ok(Clones {
        groups,
        coverage,
        pairs: pairs.into_iter().map(|item| item.pair).collect(),
        display_truncation,
    })
}

fn coverage(
    inputs: &[Input<'_>],
    pairs: &[Verified],
    budget: &mut Budget<'_>,
) -> Result<Vec<PeerCloneCoverage>, CloneTruncation> {
    budget.storage(
        inputs.len(),
        size_of::<[Intervals; 3]>() + size_of::<PeerCloneCoverage>(),
    )?;
    let mut intervals = (0..inputs.len())
        .map(|_| std::array::from_fn::<_, 3, _>(|_| Intervals::default()))
        .collect::<Vec<_>>();
    for item in pairs {
        let pair = item.pair;
        let class = match pair.class {
            MatchClass::Exact => 0,
            MatchClass::Parameterized => 1,
        };
        for member in [pair.left, pair.right] {
            let source = inputs[member.peer].source;
            let start = member.start_token;
            let end = start
                .checked_add(pair.token_count)
                .ok_or(CloneTruncation::Arithmetic)?;
            let line_start = u64::from(source.lines[start].0);
            let line_end = u64::from(source.lines[end - 1].1)
                .checked_add(1)
                .ok_or(CloneTruncation::Arithmetic)?;
            budget.storage(8, size_of::<(u64, u64)>())?;
            budget.work(2)?;
            for kind in [class, 2] {
                intervals[member.peer][kind]
                    .tokens
                    .push((start as u64, end as u64));
                intervals[member.peer][kind]
                    .lines
                    .push((line_start, line_end));
            }
        }
    }
    inputs
        .iter()
        .zip(intervals)
        .map(|(input, [exact, parameterized, union])| {
            let lines = &input.source.code_lines;
            Ok(PeerCloneCoverage {
                eligible: CloneCoverage {
                    tokens: input.source.len() as u64,
                    code_lines: lines.len() as u64,
                },
                exact: covered(exact, lines, budget)?,
                parameterized: covered(parameterized, lines, budget)?,
                union: covered(union, lines, budget)?,
            })
        })
        .collect()
}

fn covered(
    mut intervals: Intervals,
    lines: &[u32],
    budget: &mut Budget<'_>,
) -> Result<CloneCoverage, CloneTruncation> {
    budget.sort(intervals.tokens.len())?;
    budget.sort(intervals.lines.len())?;
    budget.work_product(intervals.lines.len(), 2 * search_cost(lines.len()))?;
    Ok(CloneCoverage {
        tokens: union_count(&mut intervals.tokens, |lo, hi| hi - lo)?,
        code_lines: union_count(&mut intervals.lines, |lo, hi| {
            let first = lines.partition_point(|&line| u64::from(line) < lo);
            let after = lines.partition_point(|&line| u64::from(line) < hi);
            (after - first) as u64
        })?,
    })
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
