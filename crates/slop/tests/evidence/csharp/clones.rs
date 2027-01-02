use super::{Language, SlopConfig, analyze_sources, input};
use hookah_slop::evidence::MatchClass;

fn matches_for(left: &str, right: &str) -> Vec<(usize, MatchClass)> {
    let mut config = SlopConfig::default();
    config.thresholds.min_clone_tokens = 12;
    config.thresholds.min_clone_lines = 1;
    let files = [
        input("a.cs", Language::CSharp, left),
        input("b.cs", Language::CSharp, right),
    ];
    let (_, evidence) = analyze_sources(&files, &config).unwrap();
    evidence.clone_buckets[0]
        .pairs
        .iter()
        .map(|p| (p.token_count, p.class))
        .collect()
}

#[test]
fn baker_preserves_identifier_reuse_and_keyword_identity() {
    let first = "int Add(int x) { return x + x + 1; }";
    let renamed = "int Sum(int y) { return y + y + 2; }";
    let changed = "int Sum(int y) { return y + z + 2; }";
    let keyword = "int Sum(int y) { throw y + y + 2; }";

    let same = matches_for(first, first);
    let equivalent = matches_for(first, renamed);
    let reuse = matches_for(first, changed);
    let different = matches_for(first, keyword);

    assert_eq!(same, [(15, MatchClass::Exact)]);
    assert_eq!(equivalent, [(15, MatchClass::Parameterized)]);
    assert!(reuse.is_empty());
    assert!(different.is_empty());
}

#[test]
fn normalized_literal_predecessors_prevent_redundant_suffix_matches() {
    let first = "const int A = 1; int Add(int x) { return x + x + 1; }";
    let second = "long B = 2; int Sum(int y) { return y + y + 2; }";

    let pairs = matches_for(first, second);

    assert_eq!(pairs, [(19, MatchClass::Parameterized)]);
}

#[test]
fn literal_only_edits_preserve_the_entire_parameterized_span() {
    let first = r#"void Log() { Print("old", 1, true, null); }"#;
    let second = r#"void Log() { Print(@"new", 2, false, null); }"#;

    let pairs = matches_for(first, second);

    assert_eq!(pairs, [(17, MatchClass::Parameterized)]);
}
