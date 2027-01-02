//! Evidence contracts exercised through the native analyzer.

#![allow(clippy::unwrap_used)]

use std::fmt::Write as _;
use std::path::Path;

use hookah_domain::session::FileRole::{Source, Test};
use hookah_domain::slop::{AnalysisState, SlopConfig, SlopThresholds};
use hookah_slop::evidence::{CloneBucketStatus, CloneTruncation, Language};

mod cpp;
mod csharp;
mod placeholders;
mod review;
mod suppressions;
mod swift;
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
