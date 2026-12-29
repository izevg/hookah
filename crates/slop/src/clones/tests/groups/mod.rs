use super::{Group, Intervals, coverage, covered, display, subsumed};
use crate::clones::baker::{BASE, Encoded, Symbol};
use crate::clones::{Input, Resources, Source, detect};
use crate::evidence::{CloneOccurrence, CloneTruncation, MatchClass, PeerCloneCoverage};
use hookah_domain::slop::{CloneMember, SlopThresholds};
use std::path::Path;

fn source() -> Source {
    Source {
        symbols: vec![Symbol::Fixed(0), Symbol::Fixed(1)],
        lines: vec![(1, 1), (2, 2)],
        code_lines: vec![1, 2],
        cuts: Vec::new(),
    }
}

#[test]
fn coverage_reserves_both_interval_and_result_storage() {
    let source = source();
    let inputs = [Input {
        path: Path::new("a"),
        source: &source,
    }];
    let mut resources = Resources::new(&Default::default());
    resources.bytes = size_of::<[Intervals; 3]>() + size_of::<PeerCloneCoverage>() - 1;

    let result = coverage(&inputs, &[], &mut resources.bucket());

    assert_eq!(result.err(), Some(CloneTruncation::Memory));
}

#[test]
fn coverage_charges_both_code_line_boundary_searches() {
    let intervals = Intervals {
        lines: vec![(1, 8)],
        ..Intervals::default()
    };
    let thresholds = SlopThresholds {
        max_match_work_budget: 6,
        ..Default::default()
    };
    let mut resources = Resources::new(&thresholds);

    let result = covered(intervals, &[1, 3, 5, 7], &mut resources.bucket());

    assert_eq!(result.err(), Some(CloneTruncation::MatchWork));
}

#[test]
fn display_reserves_the_members_and_their_projected_copies() {
    let source = source();
    let files = [
        Input {
            path: Path::new("a"),
            source: &source,
        },
        Input {
            path: Path::new("b"),
            source: &source,
        },
    ];
    let mut setup = Resources::new(&Default::default());
    let mut setup = setup.bucket();
    let encoded = [
        Encoded::new(&source, &mut setup).unwrap(),
        Encoded::new(&source, &mut setup).unwrap(),
    ];
    let matches = detect::matches(&files, &encoded, 2, 2, &mut setup, BASE).unwrap();
    let mut resources = Resources::new(&Default::default());
    resources.bytes = 224 + size_of::<Group>() + 2 * size_of::<CloneMember>() * 6 + 12 - 1;

    let result = display(&files, &encoded, &matches, &mut resources.bucket());

    assert_eq!(result.err(), Some(CloneTruncation::Memory));
}

fn group(length: usize, start_token: usize) -> Group {
    Group {
        length,
        class: MatchClass::Exact,
        members: [0, 1]
            .map(|peer| CloneOccurrence { peer, start_token })
            .into_iter()
            .collect(),
    }
}

#[test]
fn containment_uses_the_relative_start_and_requires_the_entire_span() {
    let parents = [group(6, 3)];
    let contained = group(4, 5);
    let beyond = group(4, 6);
    let mut resources = Resources::new(&Default::default());
    let mut budget = resources.bucket();

    let covered = subsumed(&parents, &contained, &mut budget).unwrap();
    let outside = subsumed(&parents, &beyond, &mut budget).unwrap();

    assert!(covered);
    assert!(!outside);
}
