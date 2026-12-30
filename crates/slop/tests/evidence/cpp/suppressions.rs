use std::path::Path;

use hookah_domain::slop::{AnalysisState, SlopConfig};
use hookah_slop::analyze_sources;
use hookah_slop::evidence::{Language, SuppressionBreadth, SuppressionScope};

use super::super::input;

#[test]
fn cpp_nolint_inline_and_whitespace_before_paren_match_clang_tidy_semantics() {
    let config = SlopConfig::default();
    let source = concat!(
        "int *p = 0; // NOLINT (misc-unused-parameters)\n",
        "int *q = 0; // reason: NOLINT(modernize-use-nullptr)\n",
        "int *r = 0; // NOLINT(misc-unused-parameters)\n",
    );
    let files = [input("src/nolint.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].escape_count, 3);
    let sites = &evidence.files[Path::new("src/nolint.cpp")]
        .suppressions
        .sites;
    assert_eq!(sites.len(), 3);
    assert_eq!(sites[0].line, 1);
    assert_eq!(sites[0].breadth, SuppressionBreadth::Blanket);
    assert_eq!(sites[1].line, 2);
    assert_eq!(
        sites[1].breadth,
        SuppressionBreadth::Named(vec!["modernize-use-nullptr".into()])
    );
    assert_eq!(sites[2].line, 3);
    assert_eq!(
        sites[2].breadth,
        SuppressionBreadth::Named(vec!["misc-unused-parameters".into()])
    );
}

#[test]
fn cpp_doc_comment_nolints_are_recorded_while_raw_strings_stay_ignored() {
    let config = SlopConfig::default();
    let source = concat!(
        "int *p = 0; /// NOLINT(modernize-use-nullptr)\n",
        "int *q = 0; /** NOLINT */\n",
        "int *r = 0; //! NOLINT\n",
        "const char *raw = R\"(/// NOLINT(modernize-use-nullptr) /** NOLINT */ //! NOLINT)\";\n",
    );
    let files = [input("src/doc_nolint.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    assert_eq!(project.files[0].escape_count, 3);
    let sites = &evidence.files[Path::new("src/doc_nolint.cpp")]
        .suppressions
        .sites;
    assert_eq!(sites.len(), 3);
    assert_eq!(sites[0].line, 1);
    assert_eq!(
        sites[0].breadth,
        SuppressionBreadth::Named(vec!["modernize-use-nullptr".into()])
    );
    assert_eq!(sites[1].line, 2);
    assert_eq!(sites[1].breadth, SuppressionBreadth::Blanket);
    assert_eq!(sites[2].line, 3);
    assert_eq!(sites[2].breadth, SuppressionBreadth::Blanket);
}

#[test]
fn cpp_multiline_doc_comment_nolintnextline_targets_directive_line_plus_one() {
    let config = SlopConfig::default();
    let two_line = concat!(
        "/** NOLINTNEXTLINE(modernize-use-nullptr)\n",
        " */ int *p = 0;\n",
        "int *q = 0;\n",
    );
    let three_line = concat!(
        "/**\n",
        " * NOLINTNEXTLINE(modernize-use-nullptr)\n",
        " */ int *p = 0;\n",
        "int *q = 0;\n",
    );
    let single_line = concat!(
        "/** NOLINTNEXTLINE(modernize-use-nullptr) */\n",
        "int *p = 0;\n",
    );
    let files = [
        input("src/two.cpp", Language::Cpp, two_line),
        input("src/three.cpp", Language::Cpp, three_line),
        input("src/single.cpp", Language::Cpp, single_line),
    ];

    let (_, evidence) = analyze_sources(&files, &config).unwrap();

    let two_sites = &evidence.files[Path::new("src/two.cpp")].suppressions.sites;
    assert_eq!(two_sites.len(), 1);
    assert_eq!(two_sites[0].line, 1);
    assert_eq!(two_sites[0].scope, SuppressionScope::Line(2));

    let three_sites = &evidence.files[Path::new("src/three.cpp")]
        .suppressions
        .sites;
    assert_eq!(three_sites.len(), 1);
    assert_eq!(three_sites[0].line, 2);
    assert_eq!(three_sites[0].scope, SuppressionScope::Line(3));

    let single_sites = &evidence.files[Path::new("src/single.cpp")]
        .suppressions
        .sites;
    assert_eq!(single_sites.len(), 1);
    assert_eq!(single_sites[0].line, 1);
    assert_eq!(single_sites[0].scope, SuppressionScope::Line(2));
}

#[test]
fn cpp_spliced_block_comment_nolintnextline_targets_directive_line_plus_one() {
    let source = concat!(
        "/** NOLINTNEXTLINE(modernize-use-nullptr) \\\n",
        " */ int *p = 0;\n",
        "int *q = 0;\n",
    );
    let files = [input("src/spliced_block.cpp", Language::Cpp, source)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let sites = &evidence.files[Path::new("src/spliced_block.cpp")]
        .suppressions
        .sites;
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].line, 1);
    assert_eq!(sites[0].scope, SuppressionScope::Line(2));
}

#[test]
fn cpp_spliced_line_comment_nolintnextline_targets_continuation_line_not_next_code() {
    let source = concat!(
        "// NOLINTNEXTLINE(modernize-use-nullptr) \\\n",
        " note\n",
        "int *q = 0;\n",
    );
    let files = [input("src/spliced_line.cpp", Language::Cpp, source)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let sites = &evidence.files[Path::new("src/spliced_line.cpp")]
        .suppressions
        .sites;
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].line, 1);
    assert_eq!(sites[0].scope, SuppressionScope::Line(2));
}

#[test]
fn cpp_form_feed_spliced_comment_nolint_matches_clang_tidy_line_scope() {
    let source = "int *a = 0; // NOLINT\\\x0c\nNEXTLINE(modernize-use-nullptr)\nint *p = 0;\n";
    let files = [input("src/spliced_ff.cpp", Language::Cpp, source)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let sites = &evidence.files[Path::new("src/spliced_ff.cpp")]
        .suppressions
        .sites;
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].line, 1);
    assert_eq!(sites[0].directive, "NOLINT");
    assert_eq!(sites[0].breadth, SuppressionBreadth::Blanket);
    assert_eq!(sites[0].scope, SuppressionScope::Line(1));
}

#[test]
fn cpp_split_nolintnextline_word_across_continuation_produces_no_suppression() {
    let source = "/** NOLINTNEXT\\\nLINE(modernize-use-nullptr) */ int *p = 0;\nint *q = 0;\n";
    let files = [input("src/split_word.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    assert_eq!(project.files[0].escape_count, 0);
    assert!(
        evidence.files[Path::new("src/split_word.cpp")]
            .suppressions
            .sites
            .is_empty()
    );
}

#[test]
fn cpp_split_no_lint_word_across_continuation_produces_no_suppression() {
    let source = "/** NO\\\nLINTNEXTLINE(modernize-use-nullptr) */ int *p = 0;\nint *q = 0;\n";
    let files = [input("src/split_no.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    assert_eq!(project.files[0].escape_count, 0);
    assert!(
        evidence.files[Path::new("src/split_no.cpp")]
            .suppressions
            .sites
            .is_empty()
    );
}
