//! Corpus checks through the public native analyzer port.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hookah_application::ports::SlopAnalyzer;
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::slop::{AnalysisState, FileSlop, ProjectSlop, SlopConfig, score_project};
use hookah_slop::NativeSlopAnalyzer;
use hookah_slop::evidence::CommentTag;

fn project(name: &str) -> Project {
    Project {
        root: Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/slop/corpus")
            .join(name),
        ecosystem: Ecosystem::Node,
        manifests: Vec::new(),
    }
}

fn source<'a>(report: &'a ProjectSlop, path: &str) -> &'a FileSlop {
    report
        .files
        .iter()
        .find(|file| file.path == Path::new(path))
        .unwrap()
}

fn assert_rule(file: &FileSlop, category: &str, line: u32) {
    let rule = format!("slop/{category}");
    assert!(
        file.findings
            .iter()
            .any(|finding| finding.rule.as_deref() == Some(&rule)
                && finding.location.line == Some(line)),
        "Missing {rule} at {}:{line}; findings: {:#?}",
        file.path.display(),
        file.findings,
    );
}

fn assert_hotspot(file: &FileSlop, outer: &str, inner: &str, expected_cc: (u32, u32)) {
    let outer = file
        .functions
        .iter()
        .find(|function| function.name == outer)
        .unwrap();
    let inner = file
        .functions
        .iter()
        .find(|function| function.name == inner)
        .unwrap();
    assert_eq!((outer.cc, inner.cc), expected_cc, "{}", file.path.display());
    assert!(outer.max_nesting > 4 && inner.max_nesting <= 2);
    for rule in ["complexity", "nesting", "param-bloat"] {
        assert_rule(file, rule, outer.start_line);
    }
}

#[test]
fn corpus_recall_and_precision() {
    let analyzer = NativeSlopAnalyzer;
    let config = SlopConfig::default();
    let clean = analyzer
        .analyze_project(&project("clean"), &config)
        .unwrap();
    let (sloppy, evidence) = analyzer
        .analyze_project_with_evidence(&project("sloppy"), &config)
        .unwrap();

    assert_eq!(clean.files.len(), 7);
    assert_eq!(sloppy.files.len(), 8);
    assert_eq!(clean.duplication_state, AnalysisState::Complete);
    assert_eq!(sloppy.duplication_state, AnalysisState::Complete);
    for file in &clean.files {
        assert!(
            file.findings.is_empty(),
            "{}: {:#?}",
            file.path.display(),
            file.findings
        );
    }

    let checkout = source(&sloppy, "node/checkout.ts");
    let comments = &evidence.files[&checkout.path].comments;
    let spans: BTreeSet<_> = comments
        .spans
        .iter()
        .flat_map(|span| {
            span.tags
                .iter()
                .map(|&tag| (tag, span.line, span.advisory_only))
        })
        .collect();
    let regions: BTreeSet<_> = comments
        .regions
        .iter()
        .map(|region| (region.tag, region.start_line, region.advisory_only))
        .collect();
    assert!(
        BTreeSet::from([
            (CommentTag::Banner, 1, true),
            (CommentTag::Emoji, 2, true),
            (CommentTag::EmptyLabel, 3, true),
            (CommentTag::VagueTodo, 4, true),
            (CommentTag::Narration, 8, true),
            (CommentTag::Obvious, 15, true),
            (CommentTag::EndMarker, 49, true),
        ])
        .is_subset(&spans)
    );
    assert!(
        BTreeSet::from([
            (CommentTag::LongBlock, 8, true),
            (CommentTag::Density, 8, true),
        ])
        .is_subset(&regions)
    );
    assert_eq!(checkout.slop_comment_count, 0);
    assert!(checkout.findings.iter().all(|finding| {
        !finding
            .rule
            .as_deref()
            .is_some_and(|rule| rule.starts_with("slop/comment-"))
    }));
    for (rule, line) in [
        ("escape-hatch", 5),
        ("swallowed-error", 90),
        ("function-size", 7),
    ] {
        assert_rule(checkout, rule, line);
    }
    assert_hotspot(checkout, "processOrder", "reviewLine", (21, 6));
    let python = source(&sloppy, "python/importer.py");
    assert_hotspot(python, "import_customers", "lookup", (17, 5));
    assert_rule(python, "escape-hatch", 33);
    assert_rule(python, "escape-hatch", 46);
    assert_rule(python, "swallowed-error", 47);
    let rust = source(&sloppy, "rust/reconcile.rs");
    assert_hotspot(rust, "reconcile", "rank", (13, 4));
    assert_rule(rust, "escape-hatch", 6);
    assert_rule(rust, "swallowed-error", 28);
    let java = source(&sloppy, "java/ShipmentImporter.java");
    assert_hotspot(java, "importBatch", "urgent", (12, 5));
    assert_rule(java, "escape-hatch", 12);
    assert_rule(java, "swallowed-error", 43);

    let targets: BTreeSet<_> = ["node/history.ts", "node/outbox.ts"]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    assert!(sloppy.production_clones.iter().any(|group| {
        group.token_count >= 100
            && group
                .members
                .iter()
                .map(|member| member.path.clone())
                .collect::<BTreeSet<_>>()
                == targets
    }));

    let clean_score = score_project(&clean, &config.thresholds);
    let sloppy_score = score_project(&sloppy, &config.thresholds);
    assert!(clean_score.index <= 2, "clean index: {}", clean_score.index);
    assert!(
        sloppy_score.index >= clean_score.index + 40,
        "sloppy index: {}",
        sloppy_score.index
    );

    let mut without_tests = clean.clone();
    without_tests.files.retain(|file| !file.is_test);
    assert_eq!(without_tests.files.len(), 5);
    assert_eq!(
        score_project(&without_tests, &config.thresholds),
        clean_score
    );
    let mut with_clean_tests = sloppy.clone();
    with_clean_tests
        .files
        .extend(clean.files.into_iter().filter(|file| file.is_test));
    assert_eq!(
        score_project(&with_clean_tests, &config.thresholds),
        sloppy_score
    );

    eprintln!(
        "Corpus scores: clean {}, sloppy {}",
        clean_score.index, sloppy_score.index
    );
}

#[test]
fn corpus_latency() {
    let analyzer = NativeSlopAnalyzer;
    let config = SlopConfig::default();
    let mut slowest_file = Duration::ZERO;
    let mut slowest_project = Duration::ZERO;
    for name in ["clean", "sloppy"] {
        let project = project(name);
        let inventory = analyzer.analyze_project(&project, &config).unwrap();
        let mut corpus = Duration::MAX;
        for _ in 0..5 {
            let start = Instant::now();
            let report = analyzer.analyze_project(&project, &config).unwrap();
            corpus = corpus.min(start.elapsed());
            assert_eq!(report.files.len(), inventory.files.len());
        }
        slowest_project = slowest_project.max(corpus);
        eprintln!(
            "{name} project ({} files): {:.3} ms",
            inventory.files.len(),
            corpus.as_secs_f64() * 1000.0
        );
        for file in inventory.files {
            let mut elapsed = Duration::MAX;
            for _ in 0..5 {
                let start = Instant::now();
                let measured = analyzer
                    .analyze_file(&project, &file.path, file.is_test, &config)
                    .unwrap();
                elapsed = elapsed.min(start.elapsed());
                assert_eq!(
                    measured.state,
                    AnalysisState::Complete,
                    "{}",
                    file.path.display()
                );
            }
            slowest_file = slowest_file.max(elapsed);
            eprintln!(
                "{name}/{}: {:.3} ms",
                file.path.display(),
                elapsed.as_secs_f64() * 1000.0
            );
        }
    }
    assert!(slowest_file < Duration::from_millis(if cfg!(debug_assertions) { 50 } else { 5 }));
    assert!(slowest_project < Duration::from_millis(if cfg!(debug_assertions) { 250 } else { 30 }));
}

#[test]
fn php_corpus_separates_clean_and_sloppy_code() {
    let analyzer = NativeSlopAnalyzer;
    let config = SlopConfig::default();
    let analyze = |name| {
        let mut project = project(name);
        project.root.push("php");
        project.ecosystem = Ecosystem::Php;
        analyzer.analyze_project(&project, &config).unwrap()
    };
    let clean = analyze("clean");
    let sloppy = analyze("sloppy");
    let clean_file = source(&clean, "ShippingQuote.php");
    assert!(clean_file.findings.is_empty());
    assert_eq!(clean_file.functions[1].cc, 3);
    let sloppy_file = source(&sloppy, "ImportOrders.php");
    for line in [5, 8, 9, 10, 12] {
        assert_rule(sloppy_file, "escape-hatch", line);
    }
    assert_rule(sloppy_file, "swallowed-error", 25);
    assert_hotspot(sloppy_file, "importOrders", "<anonymous:11>", (12, 3));
    let clean_score = score_project(&clean, &config.thresholds);
    let sloppy_score = score_project(&sloppy, &config.thresholds);
    assert!(
        sloppy_score.index >= clean_score.index + 30,
        "{} vs {}",
        sloppy_score.index,
        clean_score.index
    );
    eprintln!(
        "PHP corpus scores: clean {}, sloppy {}",
        clean_score.index, sloppy_score.index
    );
}
