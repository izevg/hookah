use std::collections::{BTreeMap, HashMap};

use hookah_domain::slop::SlopThresholds;

use super::{Exhausted, Group, Input, Member, spend};

const BASE: u64 = 31;

struct Fingerprints {
    powers: Vec<u64>,
    prefixes: Vec<Vec<u64>>,
}

impl Fingerprints {
    fn new(inputs: &[Input<'_>]) -> Self {
        let longest = inputs
            .iter()
            .map(|input| input.source.len())
            .max()
            .unwrap_or(0);
        let mut powers = Vec::with_capacity(longest + 1);
        let mut power = 1_u64;
        for _ in 0..=longest {
            powers.push(power);
            power = power.wrapping_mul(BASE);
        }
        let prefixes = inputs
            .iter()
            .map(|input| {
                let mut prefix = Vec::with_capacity(input.source.len() + 1);
                prefix.push(0);
                let mut hash = 0_u64;
                for code in &input.source.codes {
                    hash = hash.wrapping_mul(BASE).wrapping_add(u64::from(*code));
                    prefix.push(hash);
                }
                prefix
            })
            .collect();
        Self { powers, prefixes }
    }

    fn hash(&self, member: Member, length: usize) -> u64 {
        let prefix = &self.prefixes[member.file];
        prefix[member.start + length]
            .wrapping_sub(prefix[member.start].wrapping_mul(self.powers[length]))
    }
}

enum Windows {
    Single(u32, Member),
    Multiple(BTreeMap<u32, Vec<Member>>),
}

impl Windows {
    fn insert(&mut self, before: u32, member: Member) {
        match self {
            Self::Single(old_before, old_member) => {
                let mut by_predecessor = BTreeMap::new();
                by_predecessor.insert(*old_before, vec![*old_member]);
                by_predecessor.entry(before).or_default().push(member);
                *self = Self::Multiple(by_predecessor);
            }
            Self::Multiple(by_predecessor) => {
                by_predecessor.entry(before).or_default().push(member)
            }
        }
    }

    fn leftmost(
        &self,
        before: u32,
        mut visit: impl FnMut(Member) -> Result<(), Exhausted>,
    ) -> Result<(), Exhausted> {
        match self {
            Self::Single(previous, member) if before == 0 || *previous != before => visit(*member),
            Self::Multiple(by_predecessor) => {
                for (&previous, windows) in by_predecessor {
                    if before == 0 || previous != before {
                        for &member in windows {
                            visit(member)?;
                        }
                    }
                }
                Ok(())
            }
            Self::Single(..) => Ok(()),
        }
    }
}

pub(super) fn matches(
    inputs: &[Input<'_>],
    thresholds: &SlopThresholds,
    budget: &mut usize,
) -> Result<Vec<Group>, Exhausted> {
    let window = thresholds.min_clone_tokens.max(1);
    if inputs.iter().all(|input| input.source.len() < window) {
        return Ok(Vec::new());
    }
    spend(budget, inputs.iter().map(|input| input.source.len()).sum())?;
    let hashes = Fingerprints::new(inputs);
    let mut windows: HashMap<u64, Windows> = HashMap::new();
    let mut content: HashMap<(usize, u64), Vec<Group>> = HashMap::new();

    for (file, input) in inputs.iter().enumerate() {
        let mut segment_start = 0;
        for segment_end in input
            .source
            .cuts
            .iter()
            .copied()
            .chain(std::iter::once(input.source.len()))
        {
            let starts = segment_start..segment_end.saturating_sub(window - 1);
            for start in starts {
                let current = Member { file, start };
                let before = if start > segment_start {
                    input.source.codes[start - 1]
                } else {
                    0
                };
                let hash = hashes.hash(current, window);
                use std::collections::hash_map::Entry;
                match windows.entry(hash) {
                    Entry::Vacant(entry) => {
                        entry.insert(Windows::Single(before, current));
                    }
                    Entry::Occupied(mut entry) => {
                        entry.get().leftmost(before, |prior| {
                            if let Some(length) = extend(inputs, prior, current, window, budget)? {
                                let line_span = |m: Member| {
                                    let lines = &inputs[m.file].source.lines;
                                    lines[m.start + length - 1].1 - lines[m.start].0 + 1
                                };
                                if line_span(prior) >= thresholds.min_clone_lines
                                    && line_span(current) >= thresholds.min_clone_lines
                                {
                                    let candidates = content
                                        .entry((length, hashes.hash(current, length)))
                                        .or_default();
                                    insert_group(
                                        inputs, candidates, prior, current, length, budget,
                                    )?;
                                }
                            }
                            Ok(())
                        })?;
                        entry.get_mut().insert(before, current);
                    }
                }
            }
            segment_start = segment_end;
        }
    }

    Ok(content.into_values().flatten().collect())
}

fn codes<'a>(inputs: &[Input<'a>], member: Member) -> &'a [u32] {
    let source = inputs[member.file].source;
    let next_cut = source.cuts.partition_point(|&cut| cut <= member.start);
    let end = source.cuts.get(next_cut).copied().unwrap_or(source.len());
    &source.codes[member.start..end]
}

fn extend(
    inputs: &[Input<'_>],
    left: Member,
    right: Member,
    window: usize,
    budget: &mut usize,
) -> Result<Option<usize>, Exhausted> {
    let separation = if left.file == right.file {
        right.start - left.start
    } else {
        usize::MAX
    };
    if separation < window {
        spend(budget, 1)?;
        return Ok(None);
    }
    let left = codes(inputs, left);
    // Keep a same-file repeat eligible when a maximal overlapping extension
    // would otherwise hide both independent occurrences.
    let left = &left[..left.len().min(separation)];
    let right = codes(inputs, right);
    spend(budget, window)?;
    if left[..window] != right[..window] {
        return Ok(None);
    }
    // Equal predecessors are skipped during lookup. Their common window is visited
    // from its leftmost occurrence, so only the right extension remains.
    let mut length = window;
    for (&a, &b) in left[window..].iter().zip(&right[window..]) {
        spend(budget, 1)?;
        if a != b {
            break;
        }
        length += 1;
    }
    Ok(Some(length))
}

fn is_boilerplate(slice: &[u32]) -> bool {
    (1..=8).any(|period| {
        if slice.len() < period * 3 {
            return false;
        }
        let repeated = &slice[period..];
        let matches = repeated.iter().zip(slice).filter(|(a, b)| a == b).count();
        matches * 10 >= repeated.len() * 9
    })
}

fn insert_group(
    inputs: &[Input<'_>],
    candidates: &mut Vec<Group>,
    left: Member,
    right: Member,
    length: usize,
    budget: &mut usize,
) -> Result<(), Exhausted> {
    for candidate in candidates.iter_mut() {
        let sample = candidate.members[0];
        let equal = if sample == left || sample == right {
            true
        } else {
            spend(budget, length)?;
            codes(inputs, sample)[..length] == codes(inputs, right)[..length]
        };
        if equal {
            candidate.members.extend([left, right]);
            return Ok(());
        }
    }
    let source = inputs[right.file].source;
    let start = right.start;
    let end = start + length;
    // Preserve executable declarations that happen to repeat the same token pattern.
    let next_declaration = source
        .declaration_starts
        .partition_point(|&index| index < start);
    let includes_declaration = source
        .declaration_starts
        .get(next_declaration)
        .is_some_and(|&index| index < end);
    if includes_declaration || !is_boilerplate(&source.codes[start..end]) {
        candidates.push(Group {
            length,
            members: vec![left, right],
        });
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::slop::clones::Source;
    use std::path::Path;

    fn source(codes: &[u32]) -> Source {
        Source {
            codes: codes.into(),
            lines: (1..=codes.len() as u32).map(|line| (line, line)).collect(),
            cuts: Vec::new(),
            declaration_starts: Vec::new(),
        }
    }

    #[test]
    fn periodicity_requires_three_repeats_and_at_least_ninety_percent_matches() {
        assert!(!is_boilerplate(&[1, 2, 1, 2, 1]));
        assert!(is_boilerplate(&[1, 2, 1, 2, 1, 2]));
        assert!(!is_boilerplate(&[1, 2, 3, 4, 5, 6, 7, 8, 9].repeat(3)));
        assert!(is_boilerplate(&[1, 2, 3, 4, 5, 6, 7, 8].repeat(3)));
        assert!(is_boilerplate(&[1, 1, 1]));
        let mut at_threshold = [1; 11];
        at_threshold[0] = 2;
        assert!(is_boilerplate(&at_threshold));
        at_threshold[10] = 3;
        assert!(!is_boilerplate(&at_threshold));
    }

    #[test]
    fn declarations_outside_a_periodic_span_do_not_protect_it() {
        let plain = source(&[8, 1, 1, 1, 1, 9]);
        let wrapped = Source {
            declaration_starts: vec![0, 5],
            ..source(&[8, 1, 1, 1, 1, 9])
        };
        let inputs = [
            Input {
                path: Path::new("plain.ts"),
                source: &plain,
            },
            Input {
                path: Path::new("wrapped.ts"),
                source: &wrapped,
            },
        ];
        let mut candidates = Vec::new();
        insert_group(
            &inputs,
            &mut candidates,
            Member { file: 0, start: 1 },
            Member { file: 1, start: 1 },
            4,
            &mut 100,
        )
        .unwrap();
        assert!(candidates.is_empty());
    }

    #[test]
    fn fingerprints_are_independent_of_the_preceding_tokens() {
        let left = source(&[2, 3, 4]);
        let right = source(&[8, 9, 2, 3, 4, 5]);
        let inputs = [
            Input {
                path: Path::new("a.ts"),
                source: &left,
            },
            Input {
                path: Path::new("b.ts"),
                source: &right,
            },
        ];
        let hashes = Fingerprints::new(&inputs);

        let first = hashes.hash(Member { file: 0, start: 0 }, 3);
        let preceded = hashes.hash(Member { file: 1, start: 2 }, 3);
        let different = hashes.hash(Member { file: 1, start: 3 }, 3);

        assert_eq!(first, preceded);
        assert_ne!(first, different);
    }

    #[test]
    fn visits_prior_windows_with_distinct_or_absent_predecessors() {
        let first = Member { file: 0, start: 1 };
        let second = Member { file: 1, start: 1 };
        let third = Member { file: 2, start: 0 };
        let mut windows = Windows::Single(5, first);
        let visit = |windows: &Windows, predecessor| {
            let mut visited = Vec::new();
            windows
                .leftmost(predecessor, |member| {
                    visited.push(member);
                    Ok(())
                })
                .unwrap();
            visited
        };

        assert_eq!(visit(&windows, 5), []);
        assert_eq!(visit(&windows, 6), [first]);
        assert_eq!(visit(&windows, 0), [first]);
        windows.insert(5, second);
        windows.insert(0, third);
        assert_eq!(visit(&windows, 5), [third]);
        assert_eq!(visit(&windows, 0), [third, first, second]);
        assert_eq!(visit(&Windows::Single(0, third), 0), [third]);
    }

    #[test]
    fn requires_both_occurrences_to_meet_the_line_and_token_minimum() {
        let long = source(&[9, 1, 2]);
        let short = Source {
            lines: vec![(1, 1); 2],
            ..source(&[1, 2])
        };
        let exact = source(&[1, 2]);
        let input = |file, source| Input {
            path: Path::new(file),
            source,
        };
        let thresholds = SlopThresholds {
            min_clone_tokens: 2,
            min_clone_lines: 2,
            ..SlopThresholds::default()
        };

        let (a, b, c) = (
            input("a.ts", &long),
            input("b.ts", &short),
            input("c.ts", &exact),
        );
        assert!(matches(&[a, b], &thresholds, &mut 100).unwrap().is_empty());
        assert!(matches(&[b, a], &thresholds, &mut 100).unwrap().is_empty());
        let identical = matches(&[c, c], &thresholds, &mut 100).unwrap();
        assert_eq!(identical.len(), 1);
        assert_eq!(identical[0].length, 2);
        let trailing = matches(&[a, c], &thresholds, &mut 100).unwrap();
        assert_eq!(trailing.len(), 1);
        assert_eq!(
            trailing[0].members,
            [Member { file: 0, start: 1 }, Member { file: 1, start: 0 }]
        );
    }

    #[test]
    fn detects_interior_windows_only_when_their_predecessors_differ() {
        let first = source(&[9, 1, 2]);
        let other = source(&[8, 1, 2]);
        let options = SlopThresholds {
            min_clone_tokens: 2,
            min_clone_lines: 2,
            ..SlopThresholds::default()
        };
        let a = Input {
            path: Path::new("a.ts"),
            source: &first,
        };
        for (source, start, length) in [(&first, 0, 3), (&other, 1, 2)] {
            let b = Input {
                path: Path::new("b.ts"),
                source,
            };
            let groups = matches(&[a, b], &options, &mut 100).unwrap();

            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].length, length);
            assert_eq!(
                groups[0].members,
                [Member { file: 0, start }, Member { file: 1, start }]
            );
        }
    }

    #[test]
    fn short_files_do_not_consume_work_budget() {
        let short = source(&[1, 2]);
        let options = SlopThresholds {
            min_clone_tokens: 3,
            ..SlopThresholds::default()
        };
        let input = Input {
            path: Path::new("short.ts"),
            source: &short,
        };

        let groups = matches(&[input], &options, &mut 0).unwrap();

        assert!(groups.is_empty());
    }

    #[test]
    fn extension_stops_at_cuts_overlaps_and_token_mismatches() {
        let segmented = Source {
            cuts: vec![3],
            ..source(&[1, 2, 1, 1, 2, 3])
        };
        let other = source(&[1, 2, 1, 1, 2, 4]);
        let inputs = [
            Input {
                path: Path::new("a.ts"),
                source: &segmented,
            },
            Input {
                path: Path::new("b.ts"),
                source: &other,
            },
        ];
        let first = Member { file: 0, start: 0 };
        let cut = Member { file: 0, start: 3 };
        let other_start = Member { file: 1, start: 0 };
        let mut budget = 100;

        assert_eq!(codes(&inputs, first), [1, 2, 1]);
        assert_eq!(codes(&inputs, cut), [1, 2, 3]);
        assert_eq!(
            extend(&inputs, first, other_start, 2, &mut budget).unwrap(),
            Some(3)
        );
        assert_eq!(
            extend(&inputs, first, cut, 2, &mut budget).unwrap(),
            Some(2)
        );
        assert_eq!(
            extend(&inputs, first, Member { file: 0, start: 1 }, 2, &mut budget).unwrap(),
            None
        );
        assert_eq!(
            extend(&inputs, first, Member { file: 1, start: 1 }, 2, &mut budget).unwrap(),
            None
        );
        let adjacent = source(&[1, 2, 1, 2, 3]);
        let inputs = [Input {
            path: Path::new("a.ts"),
            source: &adjacent,
        }];
        assert_eq!(
            extend(&inputs, first, Member { file: 0, start: 2 }, 2, &mut budget).unwrap(),
            Some(2)
        );
    }

    #[test]
    fn rejects_overlapping_windows_that_both_start_inside_a_file() {
        let repeated = source(&[9, 1, 1, 1, 1]);
        let input = Input {
            path: Path::new("a.ts"),
            source: &repeated,
        };
        let left = Member { file: 0, start: 1 };
        let right = Member { file: 0, start: 2 };

        let result = extend(&[input], left, right, 2, &mut 100).unwrap();

        assert_eq!(result, None);
    }

    #[test]
    fn groups_equal_content_even_when_hashes_collide() {
        let first = source(&[1, 32]);
        let collision = source(&[2, 1]);
        let inputs = [
            Input {
                path: Path::new("a.ts"),
                source: &first,
            },
            Input {
                path: Path::new("b.ts"),
                source: &first,
            },
            Input {
                path: Path::new("c.ts"),
                source: &collision,
            },
            Input {
                path: Path::new("d.ts"),
                source: &collision,
            },
        ];
        let [a, b, c, d] = [0, 1, 2, 3].map(|file| Member { file, start: 0 });
        let mut candidates = Vec::new();
        let mut budget = 10;

        insert_group(&inputs, &mut candidates, a, b, 2, &mut budget).unwrap();
        insert_group(&inputs, &mut candidates, a, b, 2, &mut budget).unwrap();
        insert_group(&inputs, &mut candidates, b, a, 2, &mut budget).unwrap();
        assert_eq!(budget, 10);
        insert_group(&inputs, &mut candidates, c, d, 2, &mut budget).unwrap();
        insert_group(&inputs, &mut candidates, b, b, 2, &mut budget).unwrap();

        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].members, [a, b, a, b, b, a, b, b]);
        assert_eq!(candidates[1].members, [c, d]);
        assert_eq!(budget, 6);
    }
}
