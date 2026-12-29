use super::*;
use crate::clones::baker::powers;

fn words(length: usize) -> Vec<Source> {
    let alphabet = [
        Symbol::Identifier(0),
        Symbol::Identifier(1),
        Symbol::Fixed(0),
    ];
    (0..3usize.pow(length as u32))
        .map(|mut n| {
            let symbols: Vec<_> = (0..length)
                .map(|_| {
                    let symbol = alphabet[n % 3];
                    n /= 3;
                    symbol
                })
                .collect();
            source(&symbols)
        })
        .collect()
}

fn oracle(a: &[Symbol], b: &[Symbol]) -> bool {
    [false, true].into_iter().any(|swap| {
        a.iter().zip(b).all(|(left, right)| {
            let renamed = match left {
                Symbol::Identifier(id) if swap => Symbol::Identifier(1 - id),
                _ => *left,
            };
            renamed == *right
        })
    })
}

type MatchSite = (usize, usize, usize);

fn cross_file_oracle(a: &[Symbol], b: &[Symbol], width: usize) -> Vec<MatchSite> {
    let mut pairs = Vec::new();
    for x in 0..a.len() {
        for y in 0..b.len() {
            let cap = (a.len() - x).min(b.len() - y);
            let len = (width..=cap)
                .rev()
                .find(|&len| oracle(&a[x..x + len], &b[y..y + len]));
            if let Some(len) = len
                && (x == 0 || y == 0 || !oracle(&a[x - 1..x + len], &b[y - 1..y + len]))
            {
                pairs.push((x, y, len));
            }
        }
    }
    pairs.sort_unstable();
    pairs
}

fn all_cross_file_pairs(length: usize) -> (Vec<MatchSite>, Vec<MatchSite>) {
    let list = words(length);
    let mut measured = Vec::new();
    let mut expected = Vec::new();
    let thresholds = SlopThresholds::default();
    for a in &list {
        for b in &list {
            let files = inputs(a, b);
            let mut resources = Resources::new(&thresholds);
            let mut budget = resources.bucket();
            let encoded = [
                Encoded::new(a, &mut budget).unwrap(),
                Encoded::new(b, &mut budget).unwrap(),
            ];
            for width in [1, 2, 3] {
                let mut verified: Vec<_> =
                    detect::matches(&files, &encoded, width, 1, &mut budget, BASE)
                        .unwrap()
                        .into_iter()
                        .filter(|item| item.pair.left.peer != item.pair.right.peer)
                        .map(|item| {
                            (
                                item.pair.left.start_token,
                                item.pair.right.start_token,
                                item.pair.token_count,
                            )
                        })
                        .collect();
                verified.sort_unstable();
                measured.extend(verified);
                expected.extend(cross_file_oracle(&a.symbols, &b.symbols, width));
            }
        }
    }
    (measured, expected)
}

#[test]
fn completes_the_same_maximal_search_as_the_permutation_oracle() {
    let (measured, expected) = all_cross_file_pairs(4);

    assert!(measured == expected);
}

fn compare_slides() -> Vec<(u64, u64)> {
    let options = SlopThresholds::default();
    let mut resources = Resources::new(&options);
    let mut budget = resources.bucket();
    let mut checks = Vec::new();
    for word in words(5) {
        let encoded = Encoded::new(&word, &mut budget).unwrap();
        for width in 1..5 {
            let powers = powers(width, BASE, &mut budget).unwrap();
            let mut hash = encoded.hash(0, width, BASE);
            for start in 0..5 - width {
                hash = encoded.slide(hash, start, width, &powers, BASE);
                checks.push((hash, encoded.hash(start + 1, width, BASE)));
            }
        }
    }
    checks
}

#[test]
fn rolling_hash_matches_direct_clamped_encoding_at_every_offset() {
    let checks = compare_slides();

    assert!(checks.iter().all(|(rolled, direct)| rolled == direct));
}

#[test]
fn fixed_symbols_and_identifier_distances_use_disjoint_seed_codes() {
    let fixed = source(&[Symbol::Fixed(0)]);
    let identifier = source(&[Symbol::Identifier(0)]);
    let mut resources = Resources::new(&Default::default());
    let mut budget = resources.bucket();

    let fixed = Encoded::new(&fixed, &mut budget).unwrap().hash(0, 1, BASE);
    let identifier = Encoded::new(&identifier, &mut budget)
        .unwrap()
        .hash(0, 1, BASE);

    assert_ne!(fixed, identifier);
}
