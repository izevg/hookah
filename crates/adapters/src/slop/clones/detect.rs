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
    candidates.push(Group {
        length,
        members: vec![left, right],
    });
    Ok(())
}
