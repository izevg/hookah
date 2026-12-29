use std::collections::{BTreeMap, BTreeSet};

use hookah_domain::slop::{CloneGroup, CloneMember};

use crate::clones::baker::Encoded;
use crate::clones::detect::{Verified, search_cost};
use crate::clones::{Budget, Input};
use crate::evidence::{CloneOccurrence, CloneTruncation, MatchClass};

const DISPLAY_GROUPS: usize = 128;

type ContentKey = (usize, MatchClass, u64);

pub(super) struct Group {
    pub(super) length: usize,
    pub(super) class: MatchClass,
    pub(super) members: BTreeSet<CloneOccurrence>,
}

pub(in crate::clones) fn exact_single_pair_display_bytes(
    left_path_len: usize,
    right_path_len: usize,
) -> Result<usize, CloneTruncation> {
    let by_content_node = Budget::tree_first_node_bytes::<ContentKey, Vec<Group>>()?;
    let member_first = Budget::tree_first_node_bytes::<CloneOccurrence, ()>()?;
    let member_second = Budget::tree_amortized_entry_bytes::<CloneOccurrence, ()>()?;
    let group_vecs = 3usize
        .checked_mul(size_of::<Group>())
        .ok_or(CloneTruncation::Arithmetic)?;
    let out_members = 2usize
        .checked_mul(size_of::<CloneMember>())
        .ok_or(CloneTruncation::Arithmetic)?;
    let paths = left_path_len
        .checked_add(right_path_len)
        .ok_or(CloneTruncation::Arithmetic)?;
    by_content_node
        .checked_add(member_first)
        .and_then(|n| n.checked_add(member_second))
        .and_then(|n| n.checked_add(group_vecs))
        .and_then(|n| n.checked_add(size_of::<CloneGroup>()))
        .and_then(|n| n.checked_add("clone-group-1".len()))
        .and_then(|n| n.checked_add(out_members))
        .and_then(|n| n.checked_add(paths))
        .ok_or(CloneTruncation::Arithmetic)
}

pub(in crate::clones) fn display(
    inputs: &[Input<'_>],
    encoded: &[Encoded<'_>],
    pairs: &[Verified],
    budget: &mut Budget<'_>,
) -> Result<Vec<CloneGroup>, CloneTruncation> {
    let by_content = group_by_content(encoded, pairs, budget)?;
    let retained = select_retained(by_content, budget)?;
    project_display_groups(inputs, &retained, budget)
}

fn group_by_content(
    encoded: &[Encoded<'_>],
    pairs: &[Verified],
    budget: &mut Budget<'_>,
) -> Result<BTreeMap<ContentKey, Vec<Group>>, CloneTruncation> {
    let mut by_content: BTreeMap<ContentKey, Vec<Group>> = BTreeMap::new();
    for item in pairs {
        let pair = item.pair;
        // Periodic matches remain in evidence and coverage, even when omitted from the legacy view.
        if pair.periodic {
            continue;
        }
        let key = (pair.token_count, pair.class, item.seed_hash);
        budget.work(search_cost(by_content.len()))?;
        if !by_content.contains_key(&key) {
            budget.tree_entry::<ContentKey, Vec<Group>>(by_content.len())?;
            by_content.insert(key, Vec::new());
        }
        let Some(candidates) = by_content.get_mut(&key) else {
            continue;
        };
        let matching = find_matching_group(candidates, encoded, pair.left, budget)?;
        let group = if let Some(index) = matching {
            &mut candidates[index]
        } else {
            budget.reserve_next(candidates)?;
            candidates.push(Group {
                length: pair.token_count,
                class: pair.class,
                members: BTreeSet::new(),
            });
            let last = candidates.len() - 1;
            &mut candidates[last]
        };
        budget.work_product(2, search_cost(group.members.len()))?;
        insert_member(&mut group.members, pair.left, budget)?;
        insert_member(&mut group.members, pair.right, budget)?;
    }
    Ok(by_content)
}

fn find_matching_group(
    candidates: &[Group],
    encoded: &[Encoded<'_>],
    left: CloneOccurrence,
    budget: &mut Budget<'_>,
) -> Result<Option<usize>, CloneTruncation> {
    for (index, group) in candidates.iter().enumerate() {
        if let Some(&sample) = group.members.first() {
            budget.work(group.length)?;
            if same_content(encoded, sample, left, group.length, group.class) {
                return Ok(Some(index));
            }
        }
    }
    Ok(None)
}

fn insert_member(
    members: &mut BTreeSet<CloneOccurrence>,
    member: CloneOccurrence,
    budget: &mut Budget<'_>,
) -> Result<(), CloneTruncation> {
    if !members.contains(&member) {
        budget.tree_entry::<CloneOccurrence, ()>(members.len())?;
        members.insert(member);
    }
    Ok(())
}

fn select_retained(
    by_content: BTreeMap<ContentKey, Vec<Group>>,
    budget: &mut Budget<'_>,
) -> Result<Vec<Group>, CloneTruncation> {
    let count: usize = by_content.values().map(Vec::len).sum();
    budget.sort(count)?;
    let mut candidates = budget.alloc_vec(count)?;
    for groups in by_content.into_values() {
        candidates.extend(groups);
    }
    candidates.sort_unstable_by(|a, b| {
        b.length
            .cmp(&a.length)
            .then_with(|| a.members.first().cmp(&b.members.first()))
            .then_with(|| a.class.cmp(&b.class))
    });
    let mut retained = budget.alloc_vec(candidates.len().min(DISPLAY_GROUPS))?;
    for candidate in candidates {
        if retained.len() == DISPLAY_GROUPS {
            break;
        }
        if !subsumed(&retained, &candidate, budget)? {
            retained.push(candidate);
        }
    }
    Ok(retained)
}

fn project_display_groups(
    inputs: &[Input<'_>],
    retained: &[Group],
    budget: &mut Budget<'_>,
) -> Result<Vec<CloneGroup>, CloneTruncation> {
    let mut out = budget.alloc_vec(retained.len())?;
    for (index, group) in retained.iter().enumerate() {
        let id = precharged_group_id(index + 1, budget)?;
        let mut members = budget.alloc_vec(group.members.len())?;
        for member in &group.members {
            let input = inputs[member.peer];
            budget.storage(input.path.as_os_str().as_encoded_bytes().len(), 1)?;
            budget.work_product(search_cost(input.source.code_lines.len()), 2)?;
            members.push(clone_member(input, member.start_token, group.length)?);
        }
        out.push(CloneGroup {
            id,
            token_count: group.length,
            members,
        });
    }
    Ok(out)
}

fn precharged_group_id(ordinal: usize, budget: &mut Budget<'_>) -> Result<String, CloneTruncation> {
    use std::fmt::Write;
    let digits = ordinal.checked_ilog10().map_or(1, |d| d as usize + 1);
    let len = "clone-group-"
        .len()
        .checked_add(digits)
        .ok_or(CloneTruncation::Arithmetic)?;
    budget.storage(len, 1)?;
    let mut id = String::new();
    id.try_reserve_exact(len)
        .map_err(|_| CloneTruncation::Memory)?;
    let _ = write!(id, "clone-group-{ordinal}");
    Ok(id)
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

pub(super) fn subsumed(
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
