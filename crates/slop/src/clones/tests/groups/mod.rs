use super::{
    Group, Intervals, coverage, covered, display, exact_single_pair_display_bytes, sort_delta,
    subsumed, union_count,
};
use crate::clones::baker::{BASE, Encoded, Symbol};
use crate::clones::{Input, Resources, Source, detect};
use crate::evidence::{CloneOccurrence, CloneTruncation, MatchClass, PeerCloneCoverage};
use hookah_domain::slop::SlopThresholds;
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
    let matches = detect::matches(
        detect::Search {
            inputs: &files,
            encoded: &encoded,
            width: 2,
            min_lines: 2,
            base: BASE,
        },
        None,
        &mut setup,
    )
    .pairs;
    let mut resources = Resources::new(&Default::default());
    resources.bytes = exact_single_pair_display_bytes(1, 1).unwrap() - 1;
    let mut sufficient = Resources::new(&Default::default());

    let result = display(&files, &encoded, &matches, &mut resources.bucket());
    let admitted = display(&files, &encoded, &matches, &mut sufficient.bucket()).unwrap();

    assert_eq!(result.err(), Some(CloneTruncation::Memory));
    assert_eq!(admitted[0].id, "clone-group-1");
}

#[test]
fn incremental_sort_charge_crosses_a_logarithmic_boundary() {
    let work = sort_delta(3, 4);

    // Three entries cost six units and four entries cost twelve.
    assert_eq!(work, Ok(6));
}

#[test]
fn clone_union_does_not_measure_empty_or_fully_covered_intervals() {
    use std::cell::RefCell;

    let mut ranges = [(8, 8), (1, 4), (2, 4)];
    let measured = RefCell::new(Vec::new());

    let count = union_count(&mut ranges, |lo, hi| {
        measured.borrow_mut().push((lo, hi));
        hi - lo
    });

    assert_eq!(count, Ok(3));
    assert_eq!(measured.into_inner(), [(1, 4)]);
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

fn measure_coverage_growth_steps(steps: usize) -> Vec<(usize, usize)> {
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
    let mut setup_budget = setup.bucket();
    let encoded = [
        Encoded::new(&source, &mut setup_budget).unwrap(),
        Encoded::new(&source, &mut setup_budget).unwrap(),
    ];
    let pair = detect::matches(
        detect::Search {
            inputs: &files,
            encoded: &encoded,
            width: 2,
            min_lines: 2,
            base: BASE,
        },
        None,
        &mut setup_budget,
    )
    .pairs[0]
        .pair;
    let mut resources = Resources::new(&Default::default());
    let start_bytes = resources.bytes;
    let mut budget = resources.bucket();
    let mut builder = super::CoverageBuilder::new(&files, &mut budget).unwrap();
    let mut observations = Vec::with_capacity(steps);
    for _ in 0..steps {
        builder.record_pair(&files, pair, &mut budget).unwrap();
        let charged = start_bytes - budget.shared.bytes;
        let outer = builder.intervals.capacity() * size_of::<[Intervals; 3]>();
        let inner: usize = builder
            .intervals
            .iter()
            .flat_map(|triple| triple.iter())
            .map(|iv| (iv.tokens.capacity() + iv.lines.capacity()) * size_of::<(u64, u64)>())
            .sum();
        let output = files.len() * size_of::<PeerCloneCoverage>();
        observations.push((outer + inner + output, charged));
    }
    observations
}

#[test]
fn coverage_precharges_exact_vector_capacities_across_repeated_growth() {
    let observations = measure_coverage_growth_steps(8);

    assert_eq!(observations.len(), 8);
    assert!(
        observations.iter().all(|&(live, charged)| live <= charged),
        "{observations:?}"
    );
}

#[test]
fn coverage_rejects_one_byte_short_and_admits_exact_allowance() {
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
    let mut setup_budget = setup.bucket();
    let encoded = [
        Encoded::new(&source, &mut setup_budget).unwrap(),
        Encoded::new(&source, &mut setup_budget).unwrap(),
    ];
    let verified = detect::matches(
        detect::Search {
            inputs: &files,
            encoded: &encoded,
            width: 2,
            min_lines: 2,
            base: BASE,
        },
        None,
        &mut setup_budget,
    )
    .pairs;
    let single_pair_cost = super::exact_single_pair_coverage_bytes(2);
    let mut short = Resources::new(&Default::default());
    short.bytes = single_pair_cost - 1;
    let mut exact = Resources::new(&Default::default());
    exact.bytes = single_pair_cost;

    let rejected = coverage(&files, &verified, &mut short.bucket());
    let admitted = coverage(&files, &verified, &mut exact.bucket());

    assert_eq!(rejected.err(), Some(CloneTruncation::Memory));
    assert!(admitted.is_ok());
}
