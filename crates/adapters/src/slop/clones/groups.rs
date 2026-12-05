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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::slop::clones::Source;
    use std::path::Path;

    #[test]
    fn containment_includes_endpoints_and_requires_the_same_file() {
        let parent = Group {
            length: 8,
            members: vec![Member { file: 1, start: 4 }, Member { file: 2, start: 10 }],
        };
        for (file, start, length, expected) in [
            (0, 4, 3, false),
            (1, 3, 3, false),
            (1, 4, 8, true),
            (1, 8, 4, true),
            (1, 8, 5, false),
            (1, 12, 2, false),
            (2, 10, 8, true),
        ] {
            assert_eq!(contained(&parent, Member { file, start }, length), expected);
        }
    }

    #[test]
    fn finalization_keeps_only_maximal_groups_above_the_member_and_length_minima() {
        let source = Source {
            codes: vec![1; 20],
            lines: (1..=20).map(|line| (line, line)).collect(),
            cuts: Vec::new(),
            declaration_starts: Vec::new(),
        };
        let inputs = ["a.ts", "b.ts", "c.ts"].map(|path| Input {
            path: Path::new(path),
            source: &source,
        });
        let group = |length, members: &[(usize, usize)]| Group {
            length,
            members: members
                .iter()
                .map(|&(file, start)| Member { file, start })
                .collect(),
        };
        let groups = vec![
            group(7, &[(0, 0), (0, 1), (0, 7), (1, 0)]),
            group(4, &[(0, 3), (1, 3)]),
            group(4, &[(0, 3), (2, 3)]),
            group(3, &[(0, 15), (1, 15)]),
            group(5, &[(2, 14), (2, 14)]),
        ];
        let thresholds = SlopThresholds {
            min_clone_tokens: 4,
            ..SlopThresholds::default()
        };

        let result = finalize(groups, &inputs, &thresholds, &mut 100).unwrap();

        assert_eq!(
            result
                .groups
                .iter()
                .map(|group| (group.id.as_str(), group.token_count))
                .collect::<Vec<_>>(),
            [("clone-group-1", 7), ("clone-group-2", 4)]
        );
        assert_eq!(result.duplicated_lines, [14, 7, 4]);
        assert_eq!(
            result.groups[0]
                .members
                .iter()
                .map(|member| {
                    (
                        member.path.as_path(),
                        member.start_line,
                        member.end_line,
                        member.line_count,
                    )
                })
                .collect::<Vec<_>>(),
            [
                (Path::new("a.ts"), 1, 7, 7),
                (Path::new("a.ts"), 8, 14, 7),
                (Path::new("b.ts"), 1, 7, 7)
            ]
        );
    }

    #[test]
    fn distinct_lines_counts_merged_ranges_and_single_line_extensions() {
        assert_eq!(unique_lines(&mut []), 0);
        assert_eq!(
            unique_lines(&mut [(6, 8), (2, 4), (3, 5), (3, 4), (9, 9), (12, 12)]),
            9
        );
    }
}
