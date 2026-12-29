use super::*;
use crate::lexer::{Language, lex};

#[test]
fn candidate_budget_aborts_before_expanding_the_next_pair_while_preserving_qualified_prefix() {
    use Symbol::Fixed as F;
    let a = source(&[F(0), F(0)]);
    let files = inputs(&a, &a);
    let thresholds = SlopThresholds {
        min_clone_tokens: 1,
        min_clone_lines: 1,
        ..Default::default()
    };
    let mut resources = Resources::new(&thresholds);
    resources.pairs = 1;

    let result = find(&files, &thresholds, &mut resources.bucket()).unwrap();

    assert_eq!(
        result.search_truncation,
        Some(CloneTruncation::CandidatePairs)
    );
    assert_eq!(result.pairs.len(), 1);
    assert!(result.groups.is_empty());
    assert!(result.coverage[0].union.tokens > 0);
}

#[test]
fn three_peer_candidate_pair_cap_preserves_qualified_first_pair_and_coverage() {
    use Symbol::Fixed as F;
    let s = Source {
        symbols: vec![F(0), F(1)],
        lines: vec![(1, 1), (2, 2)],
        code_lines: vec![1, 2],
        cuts: Vec::new(),
    };
    let two_peers = [
        Input {
            path: Path::new("a.ts"),
            source: &s,
        },
        Input {
            path: Path::new("b.ts"),
            source: &s,
        },
    ];
    let three_peers = [
        two_peers[0],
        two_peers[1],
        Input {
            path: Path::new("c.ts"),
            source: &s,
        },
    ];
    let thresholds = SlopThresholds {
        min_clone_tokens: 2,
        min_clone_lines: 2,
        ..Default::default()
    };
    let mut res2 = Resources::new(&thresholds);
    res2.pairs = 1;
    let mut res3 = Resources::new(&thresholds);
    res3.pairs = 1;

    let complete = find(&two_peers, &thresholds, &mut res2.bucket()).unwrap();
    let truncated = find(&three_peers, &thresholds, &mut res3.bucket()).unwrap();

    assert_eq!(complete.search_truncation, None);
    assert_eq!(complete.pairs.len(), 1);
    assert_eq!(
        truncated.search_truncation,
        Some(CloneTruncation::CandidatePairs)
    );
    assert_eq!(truncated.pairs, complete.pairs);
    assert_eq!(truncated.coverage[0].union.tokens, 2);
    assert_eq!(truncated.coverage[1].union.tokens, 2);
    assert_eq!(truncated.coverage[2].union.tokens, 0);
    assert!(truncated.groups.is_empty());
}

#[test]
fn a_bucket_cannot_use_the_byte_allowance_reserved_for_later_buckets() {
    let mut resources = Resources::new(&Default::default());
    let allowance = 384 * 1024 * 1024;

    let mut first = resources.bucket();
    let limit = first.storage(allowance, 1);
    let over = first.storage(1, 1);
    let next = resources.bucket().storage(allowance, 1);

    assert_eq!(limit, Ok(()));
    assert_eq!(over, Err(CloneTruncation::Memory));
    assert_eq!(next, Ok(()));
}

#[test]
fn clone_peer_metadata_is_charged_before_source_collection() {
    let mut resources = Resources::new(&Default::default());
    resources.bytes = 255;

    let result = resources.bucket().reserve_peers([6].into_iter());

    assert_eq!(result, Err(CloneTruncation::Memory));
}

#[test]
fn overlapping_suffixes_reuse_extension_work_without_losing_the_maximal_pair() {
    let symbols: Vec<_> = (0..500).map(Symbol::Fixed).collect();
    let a = source(&symbols);
    let files = inputs(&a, &a);
    let thresholds = SlopThresholds {
        min_clone_tokens: 3,
        ..Default::default()
    };
    let mut resources = Resources::new(&thresholds);
    resources.extensions = 497;

    let result = find(&files, &thresholds, &mut resources.bucket()).unwrap();

    assert_eq!(result.pairs.len(), 1);
    assert_eq!(result.pairs[0].token_count, 500);
    assert_eq!(result.pairs[0].class, MatchClass::Exact);
}

#[test]
fn ordering_work_is_charged_before_it_can_run() {
    let thresholds = SlopThresholds {
        max_match_work_budget: 11,
        ..Default::default()
    };
    let mut resources = Resources::new(&thresholds);

    let result = resources.bucket().sort(4);

    assert_eq!(result, Err(CloneTruncation::MatchWork));
}

#[test]
fn a_right_extension_cannot_exceed_its_shared_step_budget() {
    let a = source(&(0..6).map(Symbol::Fixed).collect::<Vec<_>>());
    let files = inputs(&a, &a);
    let thresholds = SlopThresholds {
        min_clone_tokens: 3,
        ..Default::default()
    };
    let mut resources = Resources::new(&thresholds);
    resources.extensions = 2;

    let result = find(&files, &thresholds, &mut resources.bucket()).unwrap();

    assert_eq!(
        result.search_truncation,
        Some(CloneTruncation::ExtensionSteps)
    );
    assert!(result.pairs.is_empty());
}

#[test]
fn posting_index_work_is_metered_even_without_any_candidate_pairs() {
    use Symbol::Fixed as F;
    let a = source(&[F(1), F(2), F(3), F(4)]);
    let files = &inputs(&a, &a)[..1];
    let mut setup = Resources::new(&Default::default());
    let encoded = [Encoded::new(&a, &mut setup.bucket()).unwrap()];
    let thresholds = SlopThresholds {
        max_match_work_budget: 11,
        ..Default::default()
    };
    let mut resources = Resources::new(&thresholds);

    let result = detect::matches(
        detect::Search {
            inputs: files,
            encoded: &encoded,
            width: 1,
            min_lines: 1,
            base: BASE,
        },
        None,
        &mut resources.bucket(),
    );

    assert_eq!(result.truncated, Some(CloneTruncation::MatchWork));
}

#[test]
fn posting_index_reserves_memory_before_allocating_its_first_entry() {
    let a = source(&[Symbol::Fixed(0)]);
    let files = &inputs(&a, &a)[..1];
    let mut setup = Resources::new(&Default::default());
    let encoded = [Encoded::new(&a, &mut setup.bucket()).unwrap()];
    let mut constrained = Resources::new(&Default::default());
    let mut sufficient = Resources::new(&Default::default());
    let window_bytes = size_of::<CloneOccurrence>() + 2 * size_of::<usize>();
    let allowance = size_of::<u64>() + 2 * size_of::<(u64, Vec<()>)>() + 48 + window_bytes;
    constrained.bytes = allowance - 1;
    sufficient.bytes = allowance;

    let limited = detect::matches(
        detect::Search {
            inputs: files,
            encoded: &encoded,
            width: 1,
            min_lines: 1,
            base: BASE,
        },
        None,
        &mut constrained.bucket(),
    );
    let complete = detect::matches(
        detect::Search {
            inputs: files,
            encoded: &encoded,
            width: 1,
            min_lines: 1,
            base: BASE,
        },
        None,
        &mut sufficient.bucket(),
    );

    assert_eq!(limited.truncated, Some(CloneTruncation::Memory));
    assert_eq!(complete.truncated, None);
    assert!(complete.pairs.is_empty());
}

#[test]
fn source_links_and_distinct_postings_fit_their_actual_byte_allowance() {
    let code = (0..2_048)
        .map(|number| format!("total += {number};\n"))
        .collect::<String>();
    let lexed = lex(&code, Language::Rust);
    let thresholds = SlopThresholds::default();
    let mut resources = Resources::new(&thresholds);
    resources.bytes = 2 * 1024 * 1024;
    let mut budget = resources.bucket();
    let mut interner = super::super::Interner::default();

    let source = Source::new(&lexed, Language::Rust, &mut interner, &mut budget).unwrap();
    let files = [Input {
        path: Path::new("a.rs"),
        source: &source,
    }];
    let result = find(&files, &thresholds, &mut budget).unwrap();

    assert!(result.display_truncation.is_none());
    assert_eq!(result.coverage[0].eligible.tokens, 8_192);
    assert_eq!(result.coverage[0].eligible.code_lines, 2_048);
}
