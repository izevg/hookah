use super::{Language, SlopConfig, analyze_sources, input};
use hookah_slop::evidence::MatchClass;

fn matches_for(right: &str) -> Vec<(usize, MatchClass)> {
    let mut config = SlopConfig::default();
    config.thresholds.min_clone_tokens = 14;
    config.thresholds.min_clone_lines = 1;
    let files = [
        input(
            "A.swift",
            Language::Swift,
            "func add(_ x: Int) { return x + x + 1 }",
        ),
        input("B.swift", Language::Swift, right),
    ];
    let (_, evidence) = analyze_sources(&files, &config).unwrap();
    evidence.clone_buckets[0]
        .pairs
        .iter()
        .map(|p| (p.token_count, p.class))
        .collect()
}

#[test]
fn baker_preserves_consistent_renaming_and_literal_substitution() {
    let same = matches_for("func add(_ x: Int) { return x + x + 1 }");
    let renamed = matches_for("func sum(_ y: Int) { return y + y + 2 }");
    let literal = matches_for("func add(_ x: Int) { return x + x + 3 }");

    assert_eq!(same, [(16, MatchClass::Exact)]);
    assert_eq!(renamed, [(16, MatchClass::Parameterized)]);
    assert_eq!(literal, [(16, MatchClass::Parameterized)]);
}

#[test]
fn changing_a_keyword_or_reuse_pattern_breaks_the_clone() {
    let different = matches_for("func sum(_ y: Int) { throw y + y + 2 }");
    let reuse = matches_for("func sum(_ y: Int) { return y + z + 2 }");
    let labeled = matches_for("func sum(from y: Int) { return y + y + 2 }");

    assert!(different.is_empty());
    assert!(reuse.is_empty());
    assert!(labeled.is_empty());
}
