use std::collections::BTreeMap;
use std::ops::Range;

use super::{Budget, Source};
use crate::evidence::CloneTruncation;

pub(super) const BASE: u64 = 0x9e37_79b1_85eb_ca87;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Symbol {
    Fixed(u32),
    Identifier(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tag {
    Fixed(u32),
    Distance(usize),
}

impl Tag {
    fn hash_code(self) -> u64 {
        // Fixed tags and allocated distance values occupy disjoint ranges.
        match self {
            Self::Fixed(id) => (1 << 63) | u64::from(id),
            Self::Distance(distance) => distance as u64,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Predecessor {
    Fixed(u32),
    FirstOffset(usize),
}

#[derive(Default)]
struct Links {
    previous: usize,
    next: usize,
}

pub(super) struct Encoded<'a> {
    pub symbols: &'a [Symbol],
    links: Vec<Links>,
}

impl<'a> Encoded<'a> {
    pub fn new(source: &'a Source, budget: &mut Budget<'_>) -> Result<Self, CloneTruncation> {
        let n = source.len();
        budget.storage(n, size_of::<Links>() + 64)?;
        budget.sort(n)?;
        let mut links: Vec<_> = (0..n).map(|_| Links::default()).collect();
        let mut recent = BTreeMap::new();
        let mut cuts = source.cuts.iter().copied().peekable();
        for (at, &symbol) in source.symbols.iter().enumerate() {
            if cuts.next_if_eq(&at).is_some() {
                recent.clear();
            }
            if let Symbol::Identifier(name) = symbol
                && let Some(prior) = recent.insert(name, at)
            {
                links[at].previous = at - prior;
                links[prior].next = at - prior;
            }
        }
        Ok(Self {
            symbols: &source.symbols,
            links,
        })
    }

    pub fn tag(&self, start: usize, offset: usize) -> Tag {
        let index = start + offset;
        match self.symbols[index] {
            Symbol::Fixed(id) => Tag::Fixed(id),
            Symbol::Identifier(_) => {
                let distance = self.links[index].previous;
                Tag::Distance(if distance <= offset { distance } else { 0 })
            }
        }
    }

    pub fn predecessor(&self, start: usize, length: usize) -> Predecessor {
        match self.symbols[start - 1] {
            Symbol::Fixed(id) => Predecessor::Fixed(id),
            Symbol::Identifier(_) => {
                let first = self.links[start - 1].next;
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
        let k = self.links[start].next;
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

pub(super) fn powers(
    width: usize,
    base: u64,
    budget: &mut Budget<'_>,
) -> Result<Vec<u64>, CloneTruncation> {
    budget.storage(width, size_of::<u64>())?;
    budget.work(width)?;
    let mut powers = Vec::with_capacity(width);
    let mut power = 1u64;
    for _ in 0..width {
        powers.push(power);
        power = power.wrapping_mul(base);
    }
    Ok(powers)
}
