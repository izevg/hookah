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
                let found = detect::matches(
                    detect::Search {
                        inputs: &files,
                        encoded: &encoded,
                        width,
                        min_lines: 1,
                        base: BASE,
                    },
                    None,
                    &mut budget,
                );
                assert_eq!(found.truncated, None);
                let mut verified: Vec<_> = found
                    .pairs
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

#[test]
fn hash_matches_the_certified_fixed_and_mixed_vectors_at_base_31() {
    use Symbol::{Fixed as F, Identifier as I};
    let fixed = source(&[F(3)]);
    let mut word = [I(0), F(3), I(0), F(4), I(1), I(1)].repeat(4);
    word.push(I(0));
    let mixed = source(&word);
    let mut resources = Resources::new(&Default::default());
    let mut budget = resources.bucket();
    let fixed = Encoded::new(&fixed, &mut budget).unwrap();
    let mixed = Encoded::new(&mixed, &mut budget).unwrap();
    let base = 31;
    let width = 24;
    let powers = powers(width, base, &mut budget).unwrap();

    let fixed_hash = fixed.hash(0, 1, base);
    let first = mixed.hash(0, width, base);
    let next = mixed.hash(1, width, base);
    let rolled = mixed.slide(first, 0, width, &powers, base);

    assert_eq!(fixed_hash, 4_294_967_299);
    assert_eq!(first, 637_459_092_457_193_373);
    assert_eq!(next, 15_472_079_738_653_884_805);
    assert_eq!(rolled, next);
}

fn same_file_oracle(word: &[Symbol], width: usize) -> Vec<MatchSite> {
    let mut pairs = Vec::new();
    for x in 0..word.len() {
        for y in x + width..word.len() {
            let separation = y - x;
            let cap = separation.min(word.len() - y);
            let length = (width..=cap)
                .rev()
                .find(|&len| oracle(&word[x..x + len], &word[y..y + len]));
            if let Some(len) = length
                && (x == 0
                    || len == separation
                    || !oracle(&word[x - 1..x + len], &word[y - 1..y + len]))
            {
                pairs.push((x, y, len));
            }
        }
    }
    pairs
}

fn compare_same_file_search() -> Vec<(Vec<MatchSite>, Vec<MatchSite>)> {
    let mut comparisons = Vec::new();
    for word in words(7) {
        let files = [Input {
            path: Path::new("a"),
            source: &word,
        }];
        let mut resources = Resources::new(&Default::default());
        let mut budget = resources.bucket();
        let encoded = [Encoded::new(&word, &mut budget).unwrap()];
        for width in [1, 2, 3] {
            let found = detect::matches(
                detect::Search {
                    inputs: &files,
                    encoded: &encoded,
                    width,
                    min_lines: 1,
                    base: BASE,
                },
                None,
                &mut budget,
            );
            assert_eq!(found.truncated, None);
            let mut measured: Vec<_> = found
                .pairs
                .into_iter()
                .map(|item| {
                    (
                        item.pair.left.start_token,
                        item.pair.right.start_token,
                        item.pair.token_count,
                    )
                })
                .collect();
            measured.sort_unstable();
            comparisons.push((measured, same_file_oracle(&word.symbols, width)));
        }
    }
    comparisons
}

#[test]
fn same_file_search_matches_the_permutation_oracle_with_nonoverlap() {
    let comparisons = compare_same_file_search();

    assert!(
        comparisons
            .iter()
            .all(|(measured, expected)| measured == expected)
    );
}
