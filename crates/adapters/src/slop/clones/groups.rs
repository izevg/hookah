use hookah_domain::slop::{AnalysisState, CloneGroup, CloneMember, SlopThresholds};

use super::{Clones, Exhausted, Group, Input, Member, spend};

pub(super) fn finalize(
    mut groups: Vec<Group>,
    inputs: &[Input<'_>],
    thresholds: &SlopThresholds,
    budget: &mut usize,
) -> Result<Clones, Exhausted> {
    for group in &mut groups {
        group.members.sort_unstable();
        group.members.dedup();
        let mut previous: Option<Member> = None;
        group.members.retain(|&member| {
            if previous.is_some_and(|prior| {
                prior.file == member.file && member.start - prior.start < group.length
            }) {
                return false;
            }
            previous = Some(member);
            true
        });
    }
    groups.sort_unstable_by(|a, b| {
        b.length
            .cmp(&a.length)
            .then_with(|| a.members.cmp(&b.members))
    });
    let mut maximal: Vec<Group> = Vec::new();
    for group in groups {
        if group.length < thresholds.min_clone_tokens || group.members.len() < 2 {
            continue;
        }
        let mut redundant = false;
        for parent in &maximal {
            spend(budget, 1)?;
            let mut all_contained = true;
            for &member in &group.members {
                spend(budget, 1)?;
                if !contained(parent, member, group.length) {
                    all_contained = false;
                    break;
                }
            }
            if all_contained {
                redundant = true;
                break;
            }
        }
        if !redundant {
            maximal.push(group);
        }
    }

    let mut ranges = vec![Vec::new(); inputs.len()];
    let groups = maximal
        .into_iter()
        .enumerate()
        .map(|(index, group)| CloneGroup {
            id: format!("clone-group-{}", index + 1),
            token_count: group.length,
            members: group
                .members
                .into_iter()
                .map(|member| {
                    let source = inputs[member.file].source;
                    let start_line = source.lines[member.start].0;
                    let end_line = source.lines[member.start + group.length - 1].1;
                    ranges[member.file].push((start_line, end_line));
                    CloneMember {
                        path: inputs[member.file].path.to_path_buf(),
                        start_line,
                        end_line,
                        token_count: group.length,
                        line_count: end_line - start_line + 1,
                    }
                })
                .collect(),
        })
        .collect();
    let duplicated_lines = ranges
        .iter_mut()
        .map(|ranges| unique_lines(ranges))
        .collect();
    Ok(Clones {
        groups,
        duplicated_lines,
        state: AnalysisState::Complete,
    })
}

fn contained(parent: &Group, member: Member, length: usize) -> bool {
    let after = parent.members.partition_point(|&other| other <= member);
    parent
        .members
        .get(after.saturating_sub(1))
        .is_some_and(|other| {
            other.file == member.file
                && other.start <= member.start
                && other.start + parent.length >= member.start + length
        })
}

fn unique_lines(ranges: &mut [(u32, u32)]) -> u32 {
    ranges.sort_unstable();
    let mut last = 0_u32;
    let mut total = 0;
    for &(start, end) in ranges.iter() {
        let start = start.max(last.saturating_add(1_u32));
        if end >= start {
            total += end - start + 1;
            last = end;
        }
    }
    total
}
