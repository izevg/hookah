#![allow(clippy::unwrap_used)]

mod budget;
mod oracle;

use std::path::Path;

use super::baker::{BASE, Encoded, Symbol};
use super::{Input, Resources, Source, detect, find, groups};
use crate::evidence::{CloneCoverage, CloneOccurrence, CloneTruncation, MatchClass};
use hookah_domain::slop::SlopThresholds;

fn source(symbols: &[Symbol]) -> Source {
    let code_lines: Vec<_> = (1..=symbols.len() as u32).map(|line| line * 3).collect();
    Source {
        symbols: symbols.into(),
        lines: code_lines.iter().map(|&line| (line, line)).collect(),
        code_lines,
        cuts: Vec::new(),
    }
}

fn inputs<'a>(a: &'a Source, b: &'a Source) -> [Input<'a>; 2] {
    [
        Input {
            path: Path::new("a.ts"),
            source: a,
        },
        Input {
            path: Path::new("b.ts"),
            source: b,
        },
    ]
}

#[test]
fn hash_collision_does_not_create_a_pair_or_merge_two_groups() {
    use Symbol::{Fixed as F, Identifier as I};
    let left = source(&[F(1), I(0)]);
    let right = source(&[F(2), I(0)]);
    let files = [
        Input {
            path: Path::new("a"),
            source: &left,
        },
        Input {
            path: Path::new("b"),
            source: &left,
        },
        Input {
            path: Path::new("c"),
            source: &right,
        },
        Input {
            path: Path::new("d"),
            source: &right,
        },
    ];
    let mut resources = Resources::new(&Default::default());
    let mut budget = resources.bucket();
    let encoded: Vec<_> = files
        .iter()
        .map(|input| Encoded::new(input.source, &mut budget).unwrap())
        .collect();

    let mut coverage = groups::CoverageBuilder::new(&files, &mut budget).unwrap();
    let found = detect::matches(
        detect::Search {
            inputs: &files,
            encoded: &encoded,
            width: 2,
            min_lines: 1,
            base: 0,
        },
        Some(&mut coverage),
        &mut budget,
    );
    assert_eq!(found.truncated, None);
    let result = groups::finalize(
        &files,
        &encoded,
        coverage,
        found.pairs,
        found.truncated,
        &mut budget,
    )
    .unwrap();

    assert_eq!(
        result
            .pairs
            .iter()
            .map(|p| (p.left.peer, p.right.peer))
            .collect::<Vec<_>>(),
        [(0, 1), (2, 3)]
    );
    assert_eq!(
        result
            .groups
            .iter()
            .map(|group| group.members.len())
            .collect::<Vec<_>>(),
        [2, 2]
    );
}

#[test]
fn left_extension_checks_identifier_first_occurrence_in_the_full_window() {
    use Symbol::Identifier as I;
    let a = source(&[I(0), I(1), I(0)]);
    let b = source(&[I(0), I(1), I(2)]);
    let files = inputs(&a, &b);
    let thresholds = SlopThresholds {
        min_clone_tokens: 1,
        min_clone_lines: 2,
        ..Default::default()
    };

    let result = find(
        &files,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();

    assert!(result.pairs.iter().any(|pair| {
        pair.left
            == (CloneOccurrence {
                peer: 0,
                start_token: 1,
            })
            && pair.right
                == (CloneOccurrence {
                    peer: 1,
                    start_token: 1,
                })
            && pair.token_count == 2
            && pair.class == MatchClass::Parameterized
    }));
}

#[test]
fn maximal_pairs_respect_cuts_and_same_file_separation() {
    use Symbol::Fixed as F;
    let mut a = source(&[F(0), F(1), F(0), F(1), F(0), F(1)]);
    a.cuts = vec![4];
    let b = source(&[F(0), F(1), F(0), F(1), F(0), F(1)]);
    let files = inputs(&a, &b);
    let thresholds = SlopThresholds {
        min_clone_tokens: 2,
        min_clone_lines: 2,
        ..Default::default()
    };

    let result = find(
        &files,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();

    assert!(result.pairs.iter().any(|pair| pair.left.peer == 0
        && pair.right.peer == 0
        && pair.left.start_token == 0
        && pair.right.start_token == 2
        && pair.token_count == 2));
    assert!(result.pairs.iter().all(|pair| {
        let stays_in_segment = |occurrence: CloneOccurrence| {
            occurrence.peer != 0
                || occurrence.start_token >= 4
                || occurrence.start_token + pair.token_count <= 4
        };
        stays_in_segment(pair.left)
            && stays_in_segment(pair.right)
            && (pair.left.peer != pair.right.peer
                || pair.left.start_token + pair.token_count <= pair.right.start_token)
    }));
}

#[test]
fn periodic_pairs_cover_code_lines_before_display_pruning() {
    use Symbol::Fixed as F;
    let a = source(&[F(1), F(2), F(1), F(2), F(1), F(2)]);
    let files = inputs(&a, &a);
    let thresholds = SlopThresholds {
        min_clone_tokens: 6,
        min_clone_lines: 6,
        ..Default::default()
    };

    let result = find(
        &files,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();

    assert_eq!(result.pairs.len(), 1);
    assert!(result.pairs[0].periodic);
    assert!(result.groups.is_empty());
    assert_eq!(
        result
            .coverage
            .iter()
            .map(|peer| peer.union)
            .collect::<Vec<_>>(),
        [CloneCoverage {
            tokens: 6,
            code_lines: 6
        }; 2]
    );
}

#[test]
fn an_interior_same_file_pair_cannot_extend_past_its_start_separation() {
    use Symbol::Fixed as F;
    let a = source(&[F(9), F(0), F(1), F(0), F(1), F(0), F(1), F(0), F(1)]);
    let files = &inputs(&a, &a)[..1];
    let thresholds = SlopThresholds {
        min_clone_tokens: 2,
        min_clone_lines: 2,
        ..Default::default()
    };

    let output = find(
        files,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();
    let ends: Vec<_> = output
        .pairs
        .iter()
        .map(|pair| {
            (
                pair.left.start_token,
                pair.right.start_token,
                pair.token_count,
            )
        })
        .collect();

    assert!(ends.contains(&(1, 3, 2)));
    assert!(ends.contains(&(3, 5, 2)));
    assert!(
        ends.iter()
            .all(|&(left, right, length)| left + length <= right)
    );
}

#[test]
fn both_members_must_independently_cover_enough_eligible_code_lines() {
    use Symbol::Fixed as F;
    let a = Source {
        lines: vec![(1, 1), (100, 100), (100, 100)],
        code_lines: vec![1, 100],
        ..source(&[F(9), F(1), F(2)])
    };
    let b = source(&[F(1), F(2)]);
    let files = inputs(&a, &b);
    let thresholds = SlopThresholds {
        min_clone_tokens: 2,
        min_clone_lines: 2,
        ..Default::default()
    };

    let output = find(
        &files,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();

    assert!(output.pairs.is_empty());
    assert!(
        output
            .coverage
            .iter()
            .all(|entry| entry.union.code_lines == 0)
    );
}

#[test]
fn half_open_union_ignores_empty_and_nested_ranges_and_counts_the_maximum_line_once() {
    let max = u64::from(u32::MAX);
    let mut intervals = [
        (max, max + 1),
        (2, 6),
        (4, 5),
        (6, 8),
        (2, 2),
        (max - 1, max + 1),
    ];
    let lines = [2, 4, 7, 8, max];

    let count = groups::union_count(&mut intervals, |lo, hi| {
        lines
            .iter()
            .filter(|&&line| lo <= line && line < hi)
            .count() as u64
    })
    .unwrap();

    assert_eq!(count, 4);
}

#[test]
fn evidence_at_the_highest_line_id_keeps_exposure_and_coverage_bounded() {
    use Symbol::Fixed as F;
    let a = Source {
        lines: vec![(u32::MAX - 2, u32::MAX - 2), (u32::MAX, u32::MAX)],
        code_lines: vec![u32::MAX - 2, u32::MAX],
        ..source(&[F(0), F(1)])
    };
    let files = inputs(&a, &a);
    let thresholds = SlopThresholds {
        min_clone_tokens: 2,
        min_clone_lines: 2,
        ..Default::default()
    };

    let result = find(
        &files,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();

    assert_eq!(
        result.coverage[0].eligible,
        CloneCoverage {
            tokens: 2,
            code_lines: 2
        }
    );
    assert_eq!(result.coverage[0].union, result.coverage[0].eligible);
    assert_eq!(result.groups[0].members[0].end_line, u32::MAX);
    assert_eq!(result.groups[0].members[0].line_count, 2);
}

#[test]
fn display_memory_exhaustion_retains_already_verified_pairs_and_coverage() {
    use Symbol::Fixed as F;
    let a = source(&[F(0), F(1)]);
    let files = inputs(&a, &a);
    let mut setup = Resources::new(&Default::default());
    let mut budget = setup.bucket();
    let encoded = [
        Encoded::new(&a, &mut budget).unwrap(),
        Encoded::new(&a, &mut budget).unwrap(),
    ];
    let mut coverage = groups::CoverageBuilder::new(&files, &mut budget).unwrap();
    let found = detect::matches(
        detect::Search {
            inputs: &files,
            encoded: &encoded,
            width: 2,
            min_lines: 1,
            base: BASE,
        },
        Some(&mut coverage),
        &mut budget,
    );
    assert_eq!(found.truncated, None);
    let mut constrained = Resources::new(&Default::default());
    constrained.bytes = 200;

    let result = groups::finalize(
        &files,
        &encoded,
        coverage,
        found.pairs,
        found.truncated,
        &mut constrained.bucket(),
    )
    .unwrap();

    assert_eq!(result.display_truncation, Some(CloneTruncation::Memory));
    assert!(result.groups.is_empty());
    assert_eq!(result.pairs.len(), 1);
    assert_eq!(
        result.coverage[0].union,
        CloneCoverage {
            tokens: 2,
            code_lines: 2
        }
    );
}

#[test]
fn display_group_limits_do_not_reduce_pair_or_coverage_totals() {
    let files: Vec<_> = (0..258)
        .map(|index| {
            (
                format!("{index:03}.ts"),
                source(&[Symbol::Fixed(index / 2)]),
            )
        })
        .collect();
    let inputs: Vec<_> = files
        .iter()
        .map(|(path, source)| Input {
            path: Path::new(path),
            source,
        })
        .collect();
    let thresholds = SlopThresholds {
        min_clone_tokens: 1,
        min_clone_lines: 1,
        ..Default::default()
    };

    let result = find(
        &inputs,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();

    assert_eq!(result.groups.len(), 128);
    assert_eq!(result.pairs.len(), 129);
    assert_eq!(
        result
            .coverage
            .iter()
            .map(|peer| peer.union.code_lines)
            .sum::<u64>(),
        258
    );
}

#[test]
fn exact_parents_do_not_subsume_parameterized_members_in_the_same_files() {
    use Symbol::{Fixed as F, Identifier as I};
    let a = source(&[F(0), I(0), I(1), F(1), I(2), I(3), F(2)]);
    let files = inputs(&a, &a);
    let thresholds = SlopThresholds {
        min_clone_tokens: 2,
        min_clone_lines: 2,
        ..Default::default()
    };

    let result = find(
        &files,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();

    assert_eq!(
        result
            .groups
            .iter()
            .map(|group| group.token_count)
            .collect::<Vec<_>>(),
        [7, 2]
    );
    assert_eq!(
        result.coverage[0].exact,
        CloneCoverage {
            tokens: 7,
            code_lines: 7
        }
    );
    assert_eq!(
        result.coverage[0].parameterized,
        CloneCoverage {
            tokens: 4,
            code_lines: 4
        }
    );
    assert_eq!(result.coverage[0].union, result.coverage[0].eligible);
}

#[test]
fn a_single_same_class_parent_subsumes_all_nested_occurrences_in_its_files() {
    use Symbol::Fixed as F;
    let a = source(&[F(0), F(1), F(2), F(3), F(1), F(2), F(4)]);
    let files = inputs(&a, &a);
    let thresholds = SlopThresholds {
        min_clone_tokens: 2,
        min_clone_lines: 2,
        ..Default::default()
    };

    let result = find(
        &files,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();

    assert_eq!(result.pairs.len(), 5);
    assert_eq!(result.groups.len(), 1);
    assert_eq!(result.groups[0].token_count, 7);
    assert_eq!(result.coverage[0].union, result.coverage[0].eligible);
}

#[test]
fn subsumption_requires_one_parent_to_cover_every_member() {
    use Symbol::Fixed as F;
    let a = source(&[F(0), F(1), F(2), F(3), F(4)]);
    let b = source(&[F(0), F(1), F(2), F(3), F(5)]);
    let c = source(&[F(6), F(1), F(2), F(3), F(4)]);
    let files = [
        Input {
            path: Path::new("a"),
            source: &a,
        },
        Input {
            path: Path::new("b"),
            source: &b,
        },
        Input {
            path: Path::new("c"),
            source: &c,
        },
    ];
    let thresholds = SlopThresholds {
        min_clone_tokens: 3,
        min_clone_lines: 3,
        ..Default::default()
    };

    let output = find(
        &files,
        &thresholds,
        &mut Resources::new(&thresholds).bucket(),
    )
    .unwrap();

    assert_eq!(
        output
            .groups
            .iter()
            .map(|group| group.token_count)
            .collect::<Vec<_>>(),
        [4, 4, 3]
    );
    assert_eq!(
        output.groups[2]
            .members
            .iter()
            .map(|member| (member.path.as_path(), member.line_count))
            .collect::<Vec<_>>(),
        [(Path::new("b"), 3), (Path::new("c"), 3)]
    );
}
