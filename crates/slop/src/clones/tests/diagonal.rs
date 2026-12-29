use super::{Diagonal, MAX_CACHED_DIAGONALS, Matcher, Window, search_cost};
use crate::clones::baker::{Encoded, Symbol};
use crate::clones::{Input, Resources, Source};
use crate::evidence::{CloneOccurrence, CloneTruncation};
use std::path::Path;

fn input(symbols: &[Symbol]) -> Source {
    let code_lines: Vec<_> = (1..=symbols.len() as u32).collect();
    Source {
        symbols: symbols.to_vec(),
        lines: code_lines.iter().map(|&line| (line, line)).collect(),
        code_lines,
        cuts: Vec::new(),
    }
}

fn window(peer: usize, start_token: usize, segment_end: usize) -> Window {
    Window {
        occurrence: CloneOccurrence { peer, start_token },
        segment_start: 0,
        segment_end,
    }
}

fn matcher<'a, 's>(inputs: &'a [Input<'s>], encoded: &'a [Encoded<'s>]) -> Matcher<'a, 's> {
    Matcher {
        inputs,
        encoded,
        width: 1,
        min_lines: 1,
        ends: Default::default(),
    }
}

#[test]
fn a_verified_later_start_can_extend_a_previously_cached_diagonal() {
    use Symbol::{Fixed as F, Identifier as I};
    let a = input(&[I(0), I(1), I(0), F(0), F(1), F(2)]);
    let b = input(&[I(2), I(3), I(4), F(0), F(1), F(2)]);
    let files = [
        Input {
            path: Path::new("a"),
            source: &a,
        },
        Input {
            path: Path::new("b"),
            source: &b,
        },
    ];
    let mut resources = Resources::new(&Default::default());
    resources.extensions = 6;
    let mut budget = resources.bucket();
    let encoded = [
        Encoded::new(&a, &mut budget).unwrap(),
        Encoded::new(&b, &mut budget).unwrap(),
    ];
    let mut search = matcher(&files, &encoded);

    let first = search
        .maximal(window(0, 0, 6), window(1, 0, 6), &mut budget)
        .unwrap();
    let extended = search
        .maximal(window(0, 1, 6), window(1, 1, 6), &mut budget)
        .unwrap();
    let suffix = search
        .maximal(window(0, 2, 6), window(1, 2, 6), &mut budget)
        .unwrap();

    assert_eq!(first.unwrap().token_count, 2);
    assert_eq!(extended.unwrap().token_count, 5);
    assert!(suffix.is_none());
}

#[test]
fn a_seed_without_an_extension_needs_no_diagonal_storage() {
    let a = input(&[Symbol::Fixed(0)]);
    let files = [
        Input {
            path: Path::new("a"),
            source: &a,
        },
        Input {
            path: Path::new("b"),
            source: &a,
        },
    ];
    let mut setup = Resources::new(&Default::default());
    let mut setup = setup.bucket();
    let encoded = [
        Encoded::new(&a, &mut setup).unwrap(),
        Encoded::new(&a, &mut setup).unwrap(),
    ];
    let mut resources = Resources::new(&Default::default());
    resources.bytes = 0;
    let mut search = matcher(&files, &encoded);

    let result = search
        .maximal(window(0, 0, 1), window(1, 0, 1), &mut resources.bucket())
        .unwrap();

    assert_eq!(result.unwrap().token_count, 1);
}

#[test]
fn a_full_diagonal_cache_leaves_later_matching_pairs_eligible() {
    let a = input(&[Symbol::Fixed(0), Symbol::Fixed(1)]);
    let files = [
        Input {
            path: Path::new("a"),
            source: &a,
        },
        Input {
            path: Path::new("b"),
            source: &a,
        },
    ];
    let mut setup = Resources::new(&Default::default());
    let mut setup = setup.bucket();
    let encoded = [
        Encoded::new(&a, &mut setup).unwrap(),
        Encoded::new(&a, &mut setup).unwrap(),
    ];
    let mut resources = Resources::new(&Default::default());
    resources.bytes = 0;
    let mut search = matcher(&files, &encoded);
    search
        .ends
        .extend((0..MAX_CACHED_DIAGONALS).map(|distance| {
            (
                Diagonal {
                    peers: [2, 3],
                    segments: [0, 0],
                    right_starts_earlier: true,
                    distance,
                },
                2,
            )
        }));

    let result = search
        .maximal(window(0, 0, 2), window(1, 0, 2), &mut resources.bucket())
        .unwrap();

    assert_eq!(result.unwrap().token_count, 2);
}

#[test]
fn diagonal_storage_is_charged_before_a_cached_extension_is_admitted() {
    let a = input(&[Symbol::Fixed(0), Symbol::Fixed(1)]);
    let files = [
        Input {
            path: Path::new("a"),
            source: &a,
        },
        Input {
            path: Path::new("b"),
            source: &a,
        },
    ];
    let mut setup = Resources::new(&Default::default());
    let mut setup = setup.bucket();
    let encoded = [
        Encoded::new(&a, &mut setup).unwrap(),
        Encoded::new(&a, &mut setup).unwrap(),
    ];
    let mut resources = Resources::new(&Default::default());
    let mut limited = Resources::new(&Default::default());
    let allowance = super::super::Budget::tree_first_node_bytes::<Diagonal, usize>().unwrap();
    resources.bytes = allowance;
    limited.bytes = allowance - 1;

    let complete = matcher(&files, &encoded).maximal(
        window(0, 0, 2),
        window(1, 0, 2),
        &mut resources.bucket(),
    );
    let truncated =
        matcher(&files, &encoded).maximal(window(0, 0, 2), window(1, 0, 2), &mut limited.bucket());

    assert_eq!(complete.unwrap().unwrap().token_count, 2);
    assert_eq!(truncated.err(), Some(CloneTruncation::Memory));
}

#[test]
fn index_search_charges_a_step_for_every_binary_order_bit() {
    let sizes = [0, 1, 2, 3, 4, 7, 8];

    let costs = sizes.map(search_cost);

    assert_eq!(costs, [1, 1, 2, 2, 3, 3, 4]);
}

#[test]
fn a_suffix_with_the_same_end_needs_no_cache_update() {
    use Symbol::Fixed as F;
    let a = input(&[F(0), F(1), F(2)]);
    let files = [
        Input {
            path: Path::new("a"),
            source: &a,
        },
        Input {
            path: Path::new("b"),
            source: &a,
        },
    ];
    let mut setup = Resources::new(&Default::default());
    let mut setup = setup.bucket();
    let encoded = [
        Encoded::new(&a, &mut setup).unwrap(),
        Encoded::new(&a, &mut setup).unwrap(),
    ];
    let mut search = matcher(&files, &encoded);
    search
        .maximal(window(0, 0, 3), window(1, 0, 3), &mut setup)
        .unwrap();
    let thresholds = hookah_domain::slop::SlopThresholds {
        max_match_work_budget: 2,
        ..Default::default()
    };
    let mut resources = Resources::new(&thresholds);

    let suffix = search
        .maximal(window(0, 1, 3), window(1, 1, 3), &mut resources.bucket())
        .unwrap();

    assert!(suffix.is_none());
}
