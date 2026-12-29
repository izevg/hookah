//! Evidence contracts exercised through the native analyzer.

#![allow(clippy::unwrap_used)]

use std::fmt::Write as _;
use std::path::Path;

use hookah_domain::session::FileRole::{Source, Test};
use hookah_domain::slop::{AnalysisState, SlopConfig, SlopThresholds};
use hookah_slop::evidence::{
    BodyShape, CloneBucketStatus, CloneTruncation, HandlerBreadth, Language, SuppressionBreadth,
};

mod placeholders;
mod review;
mod suppressions;
use hookah_slop::{SourceInput, analyze_sources};

fn input<'a>(path: &'a str, language: Language, text: &'a str) -> SourceInput<'a> {
    SourceInput {
        path: Path::new(path),
        role: Source,
        language,
        text,
    }
}

#[test]
fn posting_limit_truncates_a_repeated_seed_without_charging_overlapping_pairs() {
    let mut config = SlopConfig::default();
    config.thresholds.min_clone_tokens = 2_049;
    let at_limit = "value ".repeat(4_096);
    let over_limit = "value ".repeat(4_097);
    let exact = [input("index.rs", Language::Rust, &at_limit)];
    let excess = [input("index.rs", Language::Rust, &over_limit)];

    let (_, completed) = analyze_sources(&exact, &config).unwrap();
    let (_, truncated) = analyze_sources(&excess, &config).unwrap();

    let completed = &completed.clone_buckets[0];
    let truncated = &truncated.clone_buckets[0];
    assert_eq!(completed.status, CloneBucketStatus::Complete);
    assert!(completed.pairs.is_empty());
    assert_eq!(
        truncated.status,
        CloneBucketStatus::Truncated(CloneTruncation::PostingList)
    );
    assert!(truncated.clone_search_truncated);
    assert!(truncated.pairs.is_empty());
    assert_eq!(
        truncated.coverage.as_ref().unwrap()[0]
            .as_ref()
            .unwrap()
            .union
            .tokens,
        0
    );
}

#[test]
fn verified_pairs_refer_to_original_peers_when_an_earlier_peer_is_unavailable() {
    let mut config = SlopConfig::default();
    config.thresholds.min_clone_tokens = 10;
    config.thresholds.min_clone_lines = 2;
    let source = "fn calculate(value: i32) -> i32 {\n    value * 2 + 5\n}\n";
    let files = [
        input("c.rs", Language::Rust, source),
        input("a.rs", Language::Rust, "/* unterminated"),
        input("b.rs", Language::Rust, source),
    ];

    let (_, evidence) = analyze_sources(&files, &config).unwrap();

    let bucket = &evidence.clone_buckets[0];
    assert_eq!(bucket.status, CloneBucketStatus::IncompletePeer);
    assert_eq!(bucket.unavailable_peers, [0]);
    assert_eq!(bucket.pairs.len(), 1);
    assert_eq!(
        (bucket.pairs[0].left.peer, bucket.pairs[0].right.peer),
        (1, 2)
    );
    assert_eq!(bucket.peers[1], Path::new("b.rs"));
    assert_eq!(bucket.peers[2], Path::new("c.rs"));
}

fn large_rust_source() -> String {
    let mut source = String::from("fn total() {\n");
    for number in 0..50_000 {
        writeln!(source, "    total += {number};").unwrap();
    }
    source.push_str("}\n");
    source
}

#[test]
fn default_clone_limits_cover_a_large_bucket_with_distinct_postings() {
    let text = large_rust_source();
    let files = [input("total.rs", Language::Rust, &text)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let bucket = &evidence.clone_buckets[0];
    assert_eq!(bucket.status, CloneBucketStatus::Complete);
    assert!(!bucket.clone_search_truncated);
    let coverage = bucket.coverage.as_ref().unwrap()[0].as_ref().unwrap();
    assert_eq!(coverage.eligible.tokens, 200_006);
}

#[test]
fn budget_failure_is_local_and_independent_of_discovery_order() {
    let config = SlopConfig {
        thresholds: SlopThresholds {
            max_tokens_budget: 80,
            min_clone_tokens: 8,
            ..Default::default()
        },
        ..Default::default()
    };
    let dense = "process(1, 2, 3);\n".repeat(30);
    let unneeded_peer = "let x = 0;\n".repeat(14);
    let files = [
        input("z.rs", Language::Rust, "fn z() {}"),
        input("./src/./slow.ts", Language::Node, &dense),
        input("z.ts", Language::Node, &unneeded_peer),
        input("a.py", Language::Python, "def a():\n    return 1"),
        SourceInput {
            role: Test,
            ..input("z.test.ts", Language::Node, "check(1);")
        },
    ];
    let paths = ["a.py", "src/slow.ts", "z.rs", "z.test.ts", "z.ts"];

    let (legacy, evidence) = analyze_sources(&files, &config).unwrap();
    let (other_legacy, other_evidence) =
        analyze_sources(&files.into_iter().rev().collect::<Vec<_>>(), &config).unwrap();

    assert_eq!(evidence, other_evidence);
    assert_eq!(legacy, other_legacy);
    assert_eq!(
        legacy
            .files
            .iter()
            .map(|file| file.path.to_str().unwrap().replace('\\', "/"))
            .collect::<Vec<_>>(),
        paths
    );
    assert_eq!(legacy.files[0].state, AnalysisState::Complete);
    assert!(matches!(
        legacy.files[1].state,
        AnalysisState::Incomplete(_)
    ));
    assert_eq!(legacy.files[2].state, AnalysisState::Complete);
    assert_eq!(legacy.files[3].state, AnalysisState::Complete);
    assert!(matches!(
        legacy.files[4].state,
        AnalysisState::Incomplete(_)
    ));
    assert_eq!(
        evidence
            .clone_buckets
            .iter()
            .map(|bucket| (
                bucket.role,
                bucket.language,
                bucket.status,
                bucket.clone_search_truncated
            ))
            .collect::<Vec<_>>(),
        [
            (Source, Language::Rust, CloneBucketStatus::Complete, false),
            (
                Source,
                Language::Node,
                CloneBucketStatus::Truncated(CloneTruncation::Tokens),
                true
            ),
            (Source, Language::Python, CloneBucketStatus::Complete, false),
            (Test, Language::Node, CloneBucketStatus::Complete, false),
        ]
    );
}

#[test]
fn incomplete_peer_does_not_hide_valid_clones_from_another_language() {
    let config = SlopConfig {
        thresholds: SlopThresholds {
            min_clone_tokens: 8,
            min_clone_lines: 2,
            ..Default::default()
        },
        ..Default::default()
    };
    let rust = "fn run() {\n    consume(1);\n}\n";
    let files = [
        input("a.rs", Language::Rust, rust),
        input("b.rs", Language::Rust, rust),
        input("a.ts", Language::Node, "/* unfinished"),
        input("b.ts", Language::Node, "call(1);"),
    ];

    let (legacy, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(legacy.production_duplicated_lines, 6);
    assert_eq!(legacy.files[0].state, AnalysisState::Complete);
    assert_eq!(legacy.files[2].state, AnalysisState::Complete);
    assert_eq!(
        evidence.clone_buckets[0].status,
        CloneBucketStatus::Complete
    );
    assert_eq!(
        evidence.clone_buckets[1].status,
        CloneBucketStatus::IncompletePeer
    );
    assert_eq!(evidence.clone_buckets[1].unavailable_peers, [0]);
    assert!(evidence.clone_buckets[1].coverage.as_ref().unwrap()[0].is_none());
}

#[test]
fn clone_matches_do_not_cross_php_regions_with_unlexed_markup() {
    let config = SlopConfig {
        thresholds: SlopThresholds {
            min_clone_tokens: 8,
            min_clone_lines: 2,
            ..Default::default()
        },
        ..Default::default()
    };
    let source = "<?php run(); ?> <p>opaque markup</p>\n<?php close(); ?>";
    let files = [
        input("a.php", Language::Php, source),
        input("b.php", Language::Php, source),
    ];

    let (_, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(
        evidence.clone_buckets[0].status,
        CloneBucketStatus::Complete
    );
    assert!(evidence.clone_buckets[0].pairs.is_empty());
    assert_eq!(
        evidence.clone_buckets[0].coverage.as_ref().unwrap()[0]
            .as_ref()
            .unwrap()
            .eligible
            .tokens,
        8
    );
}

#[test]
fn static_import_prologues_are_excluded_from_clone_coverage() {
    let config = SlopConfig {
        thresholds: SlopThresholds {
            min_clone_tokens: 8,
            min_clone_lines: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let source = "import data from './x' with { type: 'json' };\nrun();";
    let files = [
        input("a.ts", Language::Node, source),
        input("b.ts", Language::Node, source),
    ];

    let (_, evidence) = analyze_sources(&files, &config).unwrap();

    let bucket = &evidence.clone_buckets[0];
    assert_eq!(bucket.status, CloneBucketStatus::Complete);
    assert!(bucket.pairs.is_empty());
    let coverage = bucket.coverage.as_ref().unwrap()[0].as_ref().unwrap();
    assert_eq!(coverage.eligible.tokens, 4);
    assert_eq!(coverage.eligible.code_lines, 1);
}

#[test]
fn disabled_clone_scans_leave_files_complete_even_without_clone_resources() {
    let mut config = SlopConfig::default();
    config.rules.duplication = false;
    config.thresholds.max_tokens_budget = 0;
    config.thresholds.max_match_work_budget = 0;
    let files = [input("a.ts", Language::Node, "let a = 1;")];

    let (legacy, evidence) = analyze_sources(&files, &config).unwrap();

    let bucket = &evidence.clone_buckets[0];
    assert_eq!(legacy.files[0].state, AnalysisState::Complete);
    assert_eq!(bucket.status, CloneBucketStatus::Disabled);
    assert!(!bucket.clone_search_truncated);
    assert!(bucket.coverage.is_none());
    assert!(bucket.unavailable_peers.is_empty());
}

#[test]
fn php_compound_include_and_require_once_keywords_stay_fixed_in_clone_detection() {
    let config = SlopConfig {
        thresholds: SlopThresholds {
            min_clone_tokens: 3,
            min_clone_lines: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let distinct = [
        input("a.php", Language::Php, "<?php include_once 'a.php';"),
        input("b.php", Language::Php, "<?php require_once 'a.php';"),
    ];
    let matching = [
        input("a.php", Language::Php, "<?php include_once 'a.php';"),
        input("b.php", Language::Php, "<?php include_once 'a.php';"),
    ];

    let (distinct_report, distinct_ev) = analyze_sources(&distinct, &config).unwrap();
    let (matching_report, matching_ev) = analyze_sources(&matching, &config).unwrap();

    assert_eq!(distinct_report.production_duplicated_lines, 0);
    assert!(distinct_ev.clone_buckets[0].pairs.is_empty());
    assert_eq!(
        distinct_ev.clone_buckets[0].coverage.as_ref().unwrap()[0]
            .as_ref()
            .unwrap()
            .union
            .tokens,
        0
    );
    assert!(matching_report.production_duplicated_lines > 0);
    assert_eq!(matching_ev.clone_buckets[0].pairs.len(), 1);
}

#[test]
fn cpp_evidence_vector_v2_covers_structure_and_parameterized_clones() {
    use hookah_slop::evidence::{DecisionKind, MatchClass};

    let config = SlopConfig {
        thresholds: SlopThresholds {
            min_clone_tokens: 14,
            min_clone_lines: 3,
            ..Default::default()
        },
        ..Default::default()
    };
    let a = concat!(
        "#define SKIP_ME(x) if (x) { return 1; }\n",
        "class Box {\n",
        "    int value;\n",
        "    int extra;\n",
        "public:\n",
        "    Box(int v) : value(v), extra{0} {}\n",
        "    Box(const Box&) = default;\n",
        "    [[deprecated(\"old\")]] int get(void) const noexcept(true) {\n",
        "        return value;\n",
        "    }\n",
        "};\n",
        "EXPORT_API(core) auto score(int a, int b) -> int {\n",
        "    if constexpr (sizeof(int) >= 4) {\n",
        "        if (a > 0 && b > 0) {\n",
        "            return a * 2 + b * 3 + 7;\n",
        "        }\n",
        "    }\n",
        "    return a - b;\n",
        "}\n",
    );
    let b = concat!(
        "auto other_score(int x, int y) -> int {\n",
        "    if constexpr (sizeof(int) >= 4) {\n",
        "        if (x > 0 && y > 0) {\n",
        "            return x * 2 + y * 3 + 7;\n",
        "        }\n",
        "    }\n",
        "    return x - y;\n",
        "}\n",
    );
    let files = [
        input("src/a.cpp", Language::Cpp, a),
        input("src/b.cpp", Language::Cpp, b),
    ];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert!(
        project
            .files
            .iter()
            .all(|f| f.state == AnalysisState::Complete)
    );
    assert_eq!(evidence.clone_buckets.len(), 1);
    let bucket = &evidence.clone_buckets[0];
    assert_eq!(bucket.language, Language::Cpp);
    assert_eq!(bucket.status, CloneBucketStatus::Complete);
    assert!(!bucket.pairs.is_empty());
    assert!(
        bucket
            .pairs
            .iter()
            .any(|pair| pair.class == MatchClass::Parameterized)
    );
    let cov = bucket.coverage.as_ref().unwrap()[0].as_ref().unwrap();
    assert!(cov.parameterized.tokens > 0);
    assert!(cov.union.code_lines > 0);

    let a_file = project
        .files
        .iter()
        .find(|f| f.path == Path::new("src/a.cpp"))
        .unwrap();
    let names: Vec<_> = a_file.functions.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["Box", "get", "score"]);
    assert_eq!(a_file.functions[0].param_count, 1);
    assert_eq!(a_file.functions[1].param_count, 0);
    assert_eq!(a_file.functions[2].param_count, 2);
    assert_eq!(a_file.functions[2].cc, 4);
    assert_eq!(a_file.functions[2].max_nesting, 2);

    let score_profile = &evidence.files[Path::new("src/a.cpp")].decisions[2];
    assert!(score_profile.complete);
    assert_eq!(
        score_profile.histogram.get(&(0, DecisionKind::Conditional)),
        Some(&1)
    );
    assert_eq!(
        score_profile.histogram.get(&(1, DecisionKind::Conditional)),
        Some(&1)
    );
    assert_eq!(
        score_profile.histogram.get(&(1, DecisionKind::Logical)),
        Some(&1)
    );
}

#[test]
fn js_object_shorthand_methods_and_java_delete_retain_release_grammar() {
    let config = SlopConfig::default();
    let js = concat!(
        "const api = {\n",
        "  read() { return 0; },\n",
        "  write(x) {\n",
        "    if (x == 0) return 0;\n",
        "    if (x == 1) return 1;\n",
        "    if (x == 2) return 2;\n",
        "    return x;\n",
        "  }\n",
        "};\n",
    );
    let java = concat!(
        "class Cache {\n",
        "  int delete(int x) {\n",
        "    if (x == 0) return 0;\n",
        "    if (x == 1) return 1;\n",
        "    return x;\n",
        "  }\n",
        "}\n",
    );
    let files = [
        input("src/api.js", Language::Node, js),
        input("src/Cache.java", Language::Java, java),
    ];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    let js_file = project
        .files
        .iter()
        .find(|f| f.path == Path::new("src/api.js"))
        .unwrap();
    let js_summary: Vec<_> = js_file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc))
        .collect();
    assert_eq!(js_summary, [("read", 1), ("write", 4)]);

    let java_file = project
        .files
        .iter()
        .find(|f| f.path == Path::new("src/Cache.java"))
        .unwrap();
    let java_summary: Vec<_> = java_file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc))
        .collect();
    assert_eq!(java_summary, [("delete", 3)]);
}

#[test]
fn cpp_requires_expression_clause_selects_real_function_body() {
    let config = SlopConfig::default();
    let source = concat!(
        "template<class T>\n",
        "int score(T v) requires requires(T t) { t.get(); } {\n",
        "  int x = v.get();\n",
        "  if (x == 0) return 0;\n",
        "  if (x == 1) return 1;\n",
        "  if (x == 2) return 2;\n",
        "  return x;\n",
        "}\n",
        "template<class T>\n",
        "int decl_only(T v) requires requires(T t) { t.get(); };\n",
    );
    let files = [input("src/constrained.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    let summary: Vec<_> = project.files[0]
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc, f.param_count))
        .collect();
    assert_eq!(summary, [("score", 4, 1)]);
    assert!(evidence.files[Path::new("src/constrained.cpp")].decisions[0].complete);
}

#[test]
fn cpp_function_try_block_records_swallowed_handler_and_catch_decisions() {
    let config = SlopConfig::default();
    let source = concat!(
        "void f() try { throw 42; } catch (...) {}\n",
        "int score(int x) try {\n",
        "  throw x;\n",
        "} catch (int e) {\n",
        "  if (e == 0) return 0;\n",
        "  if (e == 1) return 1;\n",
        "  return e;\n",
        "}\n",
    );
    let files = [input("src/try_fn.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    let summary: Vec<_> = project.files[0]
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc))
        .collect();
    assert_eq!(summary, [("f", 2), ("score", 4)]);
    assert_eq!(project.files[0].swallowed_error_count, 1);
    let handlers = &evidence.files[Path::new("src/try_fn.cpp")].handlers;
    assert_eq!(handlers.len(), 2);
    assert_eq!(handlers[0].breadth, HandlerBreadth::Broad);
    assert_eq!(handlers[0].body, BodyShape::Empty);
    assert_eq!(handlers[1].breadth, HandlerBreadth::Specific);
    assert_eq!(handlers[1].body, BodyShape::Other);
}

#[test]
fn cpp_preprocessor_directives_never_count_as_decisions_or_phantom_functions() {
    let config = SlopConfig::default();
    let source = concat!(
        "#define WRAP(x) \\\n",
        "  int phantom(int a) { if (a) return x; return 0; }\n",
        "int score(int x) {\n",
        "#if defined(X) && defined(Y)\n",
        "#elif defined(Z) || defined(W)\n",
        "#endif\n",
        "  return x;\n",
        "}\n",
    );
    let files = [input("src/pp.cpp", Language::Cpp, source)];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    let summary: Vec<_> = project.files[0]
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc))
        .collect();
    assert_eq!(summary, [("score", 1)]);
}

#[test]
fn cpp_parenthesized_constructor_member_initializer_counts_as_one_function() {
    let config = SlopConfig::default();
    let source = "class Box { int value; public: Box(int v) : value(v) { if (v) value++; } };\n";
    let files = [input("src/box.cpp", Language::Cpp, source)];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    let summary: Vec<_> = project.files[0]
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc, f.param_count))
        .collect();
    assert_eq!(summary, [("Box", 2, 1)]);
}

#[test]
fn cpp_if_consteval_and_negated_consteval_track_nesting_and_decision_load() {
    let config = SlopConfig::default();
    let source = concat!(
        "constexpr int pos(int a) {\n",
        "  if consteval { if (a) return 1; }\n",
        "  return 0;\n",
        "}\n",
        "constexpr int neg(int a) {\n",
        "  if !consteval { if (a) return 1; }\n",
        "  return 0;\n",
        "}\n",
    );
    let files = [input("src/consteval.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].functions[0].cc, 3);
    assert_eq!(project.files[0].functions[0].max_nesting, 2);
    assert_eq!(project.files[0].functions[1].cc, 3);
    assert_eq!(project.files[0].functions[1].max_nesting, 2);
    let decisions = &evidence.files[Path::new("src/consteval.cpp")].decisions;
    assert_eq!(decisions[0].load, Some(3));
    assert_eq!(decisions[1].load, Some(3));
}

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
fn cpp_line_spliced_keywords_and_continued_pragmas_retain_semantics() {
    let config = SlopConfig::default();
    let source = concat!(
        "#pragma clang diagnostic \\\n",
        "  ignored \"-Wunused-variable\"\n",
        "void f() {\n",
        "  tr\\\n",
        "y {\n",
        "    throw 42;\n",
        "  } ca\\\n",
        "tch (...) {}\n",
        "}\n",
    );
    let files = [input("src/spliced.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    assert_eq!(project.files[0].functions.len(), 1);
    assert_eq!(project.files[0].functions[0].name, "f");
    assert_eq!(project.files[0].swallowed_error_count, 1);
    assert_eq!(project.files[0].escape_count, 1);
    let file_ev = &evidence.files[Path::new("src/spliced.cpp")];
    assert_eq!(file_ev.handlers.len(), 1);
    assert_eq!(file_ev.handlers[0].breadth, HandlerBreadth::Broad);
    assert_eq!(file_ev.handlers[0].body, BodyShape::Empty);
    assert_eq!(file_ev.suppressions.sites.len(), 1);
    assert_eq!(
        file_ev.suppressions.sites[0].breadth,
        SuppressionBreadth::Named(vec!["-Wunused-variable".into()])
    );
}

#[test]
fn cpp_list_initialized_placeholder_throw_is_recorded() {
    let config = SlopConfig::default();
    let source = concat!(
        "struct UnsupportedOperationException {};\n",
        "void f() { throw UnsupportedOperationException(); }\n",
        "void g() { throw UnsupportedOperationException{}; }\n",
    );
    let files = [input("src/placeholder.cpp", Language::Cpp, source)];

    let (_, evidence) = analyze_sources(&files, &config).unwrap();

    let placeholders = &evidence.files[Path::new("src/placeholder.cpp")].placeholders;
    assert_eq!(placeholders.len(), 2);
    assert_eq!(placeholders[0].line, 2);
    assert_eq!(placeholders[1].line, 3);
}

#[test]
fn cpp_builtin_catch_types_named_and_unnamed_are_specific() {
    let config = SlopConfig::default();
    let source = concat!(
        "void f() {\n",
        "  try { throw 1; }\n",
        "  catch (const std::exception& e) { throw; }\n",
        "  catch (int e) { throw; }\n",
        "  catch (const unsigned long&) { throw; }\n",
        "  catch (...) { throw; }\n",
        "}\n",
    );
    let files = [input("src/builtin_catch.cpp", Language::Cpp, source)];

    let (_, evidence) = analyze_sources(&files, &config).unwrap();

    let breadths: Vec<_> = evidence.files[Path::new("src/builtin_catch.cpp")]
        .handlers
        .iter()
        .map(|h| h.breadth)
        .collect();
    assert_eq!(
        breadths,
        [
            HandlerBreadth::Broad,
            HandlerBreadth::Specific,
            HandlerBreadth::Specific,
            HandlerBreadth::Broad,
        ]
    );
}

#[test]
fn cpp_directives_between_try_catch_and_signature_preserve_functions_and_handlers() {
    let config = SlopConfig::default();
    let decisions: String = (0..16)
        .map(|i| format!("  if (e == {i}) return {i};\n"))
        .collect();
    let fn_try_src = format!(
        "int score(int x) try {{ throw x; }}\n#if 1\ncatch(int e) {{\n{decisions}  return 0;\n}}\n#endif\n"
    );
    let guarded_catch_src = concat!(
        "void f() {\n",
        "  try { throw 1; }\n",
        "#if 1\n",
        "  catch (...) {}\n",
        "#endif\n",
        "}\n",
    );
    let split_sig_decisions: String = (0..16)
        .map(|i| format!("  if (x == {i}) return {i};\n"))
        .collect();
    let split_sig_src =
        format!("int score\n#if 1\n(int x)\n#endif\n{{\n{split_sig_decisions}  return x;\n}}\n");
    let files = [
        input("src/fn_try.cpp", Language::Cpp, &fn_try_src),
        input("src/guarded_catch.cpp", Language::Cpp, guarded_catch_src),
        input("src/split_sig.cpp", Language::Cpp, &split_sig_src),
    ];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    let fn_try = project
        .files
        .iter()
        .find(|f| f.path == Path::new("src/fn_try.cpp"))
        .unwrap();
    assert_eq!(fn_try.state, AnalysisState::Complete);
    assert_eq!(fn_try.functions.len(), 1);
    assert_eq!(fn_try.functions[0].name, "score");
    assert_eq!(fn_try.functions[0].cc, 18);
    assert_eq!(
        evidence.files[Path::new("src/fn_try.cpp")].handlers.len(),
        1
    );

    let guarded = project
        .files
        .iter()
        .find(|f| f.path == Path::new("src/guarded_catch.cpp"))
        .unwrap();
    assert_eq!(guarded.state, AnalysisState::Complete);
    assert_eq!(guarded.swallowed_error_count, 1);
    let g_handlers = &evidence.files[Path::new("src/guarded_catch.cpp")].handlers;
    assert_eq!(g_handlers.len(), 1);
    assert_eq!(g_handlers[0].breadth, HandlerBreadth::Broad);
    assert_eq!(g_handlers[0].body, BodyShape::Empty);

    let split_sig = project
        .files
        .iter()
        .find(|f| f.path == Path::new("src/split_sig.cpp"))
        .unwrap();
    assert_eq!(split_sig.state, AnalysisState::Complete);
    assert_eq!(split_sig.functions.len(), 1);
    assert_eq!(split_sig.functions[0].name, "score");
    assert_eq!(split_sig.functions[0].cc, 17);
}

#[test]
fn cpp_digraph_directives_and_continued_macros_never_count_as_decisions() {
    let config = SlopConfig::default();
    let pairs: String = (0..16)
        .map(|i| format!("%:if defined(P{i})\n%:endif\n"))
        .collect();
    let source = format!(
        "%:define WRAP(x) \\\n  int phantom(int a) {{ if (a) return x; return 0; }}\n%\\\n:if defined(SPLICED)\n%\\\r\n:endif\nint score(int x) {{\n{pairs}  return 0;\n}}\n"
    );
    let files = [input("src/digraph.cpp", Language::Cpp, &source)];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    let summary: Vec<_> = project.files[0]
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc))
        .collect();
    assert_eq!(summary, [("score", 1)]);
}

#[test]
fn cpp_line_spliced_logical_operators_preserve_decisions_for_lf_and_crlf() {
    let config = SlopConfig::default();
    let lf_expr = format!("x{}", " &\\\n& x".repeat(16));
    let crlf_expr = format!("x{}", " &\\\r\n& x".repeat(16));
    let or_expr = format!("x{}", " |\\\n| x".repeat(4));
    let lf_src = format!("int score(int x) {{ return {lf_expr}; }}\n");
    let crlf_src = format!("int score(int x) {{ return {crlf_expr}; }}\r\n");
    let or_src = format!("int score_or(int x) {{ return {or_expr}; }}\n");
    let files = [
        input("src/lf.cpp", Language::Cpp, &lf_src),
        input("src/crlf.cpp", Language::Cpp, &crlf_src),
        input("src/or.cpp", Language::Cpp, &or_src),
    ];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    let cc_of = |name: &str| {
        let f = project
            .files
            .iter()
            .find(|f| f.path == Path::new(name))
            .unwrap();
        assert_eq!(f.state, AnalysisState::Complete, "{name}");
        f.functions[0].cc
    };
    assert_eq!(cc_of("src/lf.cpp"), 17);
    assert_eq!(cc_of("src/crlf.cpp"), 17);
    assert_eq!(cc_of("src/or.cpp"), 5);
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
