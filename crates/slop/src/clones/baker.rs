use std::collections::{BTreeMap, btree_map::Entry};
use std::ops::Range;

use super::{Budget, Source};
use crate::evidence::CloneTruncation;

pub(super) const BASE: u64 = 0x9e37_79b1_85eb_ca87;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Symbol {
    Fixed(u32),
    Identifier(u32),
    // Retain spelling for exact matches while normalizing literal values in Baker tags.
    Literal(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tag {
    Fixed(u32),
    Distance(u32),
    Literal,
}

impl Tag {
    fn hash_code(self) -> u64 {
        // Fixed tags and allocated distance values occupy disjoint ranges.
        match self {
            Self::Fixed(id) => (1u64 << 32) + u64::from(id),
            Self::Distance(distance) => u64::from(distance),
            Self::Literal => u64::MAX,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Predecessor {
    Fixed(u32),
    FirstOffset(usize),
    Literal,
}

#[derive(Default)]
struct Links {
    previous: u32,
    next: u32,
}

pub(super) struct Encoded<'a> {
    pub symbols: &'a [Symbol],
    links: Vec<Links>,
}

impl<'a> Encoded<'a> {
    pub fn new(source: &'a Source, budget: &mut Budget<'_>) -> Result<Self, CloneTruncation> {
        let n = source.len();
        budget.sort(n)?;
        let mut links = budget.alloc_vec(n)?;
        links.resize_with(n, Links::default);
        budget.with_scratch(|budget| build_links(source, &mut links, budget))?;
        Ok(Self {
            symbols: &source.symbols,
            links,
        })
    }

    pub fn tag(&self, start: usize, offset: usize) -> Tag {
        let index = start + offset;
        match self.symbols[index] {
            Symbol::Fixed(id) => Tag::Fixed(id),
            Symbol::Literal(_) => Tag::Literal,
            Symbol::Identifier(_) => {
                let distance = self.links[index].previous;
                Tag::Distance(if distance as usize <= offset {
                    distance
                } else {
                    0
                })
            }
        }
    }

    pub fn predecessor(&self, start: usize, length: usize) -> Predecessor {
        match self.symbols[start - 1] {
            Symbol::Fixed(id) => Predecessor::Fixed(id),
            Symbol::Literal(_) => Predecessor::Literal,
            Symbol::Identifier(_) => {
                let first = self.links[start - 1].next as usize;
                Predecessor::FirstOffset(if first <= length { first } else { 0 })
            }
        }
    }

    pub fn equal(&self, start: usize, other: &Self, right: usize, width: usize) -> bool {
        (0..width).all(|offset| self.tag(start, offset) == other.tag(right, offset))
    }

    pub fn hash(&self, start: usize, width: usize, base: u64) -> u64 {
        (0..width).fold(0u64, |hash, offset| {
            hash.wrapping_mul(base)
                .wrapping_add(self.tag(start, offset).hash_code())
        })
    }

    pub fn slide(&self, hash: u64, start: usize, width: usize, powers: &[u64], base: u64) -> u64 {
        let out = self.tag(start, 0).hash_code();
        let incoming = self.tag(start + 1, width - 1).hash_code();
        let k = self.links[start].next as usize;
        let correction = if k != 0 && k < width {
            (k as u64).wrapping_mul(powers[width - k])
        } else {
            0
        };
        hash.wrapping_sub(out.wrapping_mul(powers[width - 1]))
            .wrapping_mul(base)
            .wrapping_add(incoming)
            .wrapping_sub(correction)
    }

    pub fn periodic(
        &self,
        span: Range<usize>,
        budget: &mut Budget<'_>,
    ) -> Result<bool, CloneTruncation> {
        for period in 1..=8.min(span.len() / 3) {
            let length = span.len() - period;
            budget.work(length)?;
            if self.equal(span.start, self, span.start + period, length) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn build_links(
    source: &Source,
    links: &mut [Links],
    budget: &mut Budget<'_>,
) -> Result<(), CloneTruncation> {
    let mut recent = BTreeMap::new();
    let mut cuts = source.cuts.iter().copied().peekable();
    let mut segment_start = 0;
    for (at, &symbol) in source.symbols.iter().enumerate() {
        if cuts.next_if_eq(&at).is_some() {
            segment_start = at;
        }
        let Symbol::Identifier(name) = symbol else {
            continue;
        };
        let recent_len = recent.len();
        match recent.entry(name) {
            Entry::Vacant(entry) => {
                budget.tree_entry::<u32, usize>(recent_len)?;
                entry.insert(at);
            }
            Entry::Occupied(mut entry) => {
                let prior = entry.insert(at);
                if prior >= segment_start {
                    let distance =
                        u32::try_from(at - prior).map_err(|_| CloneTruncation::Arithmetic)?;
                    links[at].previous = distance;
                    links[prior].next = distance;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn powers(
    width: usize,
    base: u64,
    budget: &mut Budget<'_>,
) -> Result<Vec<u64>, CloneTruncation> {
    budget.work(width)?;
    let mut powers = budget.alloc_vec(width)?;
    let mut power = 1u64;
    for _ in 0..width {
        powers.push(power);
        power = power.wrapping_mul(base);
    }
    Ok(powers)
}
