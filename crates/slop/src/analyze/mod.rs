mod bucket;
pub(crate) mod manifest;
mod sha256;

use std::path::Path;

use hookah_application::error::PortError;
use hookah_domain::session::FileRole;
use hookah_domain::slop::{
    AnalysisState, CloneGroup, FileSlop, ProjectSlop, SlopConfig, SlopMode, clone_findings,
    hotspot_findings, warning,
};

use super::SourceFile;
use super::clones::{Budget, Interner, Resources, Source};
use super::lexer::{Language, Lexed, lex_jsx};
use super::{comments, escapes, structure};
use crate::evidence::{
    CloneBucketStatus, CloneTruncation, FileEvidence, SlopEvidence, suppressions,
};
use bucket::{Bucket, measure_bucket};

#[cfg(test)]
fn file(
    path: &Path,
    is_test: bool,
    language: Language,
    text: &str,
    config: &SlopConfig,
) -> FileSlop {
    file_with_evidence(path, is_test, language, text, config).0
}

pub(super) fn file_with_evidence(
    path: &Path,
    is_test: bool,
    language: Language,
    text: &str,
    config: &SlopConfig,
) -> (FileSlop, SlopEvidence) {
    let entry = SourceFile {
        path: path.into(),
        language,
        is_test,
    };
    let (mut report, evidence) = scan(vec![entry], config, |_| Ok(text));
    (report.files.pop().unwrap_or_default(), evidence)
}

fn measure(
    entry: &SourceFile,
    text: &str,
    config: &SlopConfig,
    clones: Option<(&mut Interner, &mut Budget<'_>)>,
) -> (
    FileSlop,
    FileEvidence,
    Option<Result<Source, CloneTruncation>>,
) {
    let path = &entry.path;
    let language = entry.language;
    let mut file = FileSlop {
        path: path.clone(),
        is_test: entry.is_test,
        state: AnalysisState::Complete,
        ..FileSlop::default()
    };
    let mut evidence = FileEvidence::default();
    if language == Language::Ui {
        file.state = AnalysisState::Unsupported;
        file.findings = escapes::ui_findings(path, text);
        return (file, evidence, None);
    }
    let jsx = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext, "tsx" | "jsx"));
    let (lexed, mut structure) = parse_source(entry, text, jsx, config);
    file.sloc = lexed.sloc();
    file.comment_lines = lexed.comment_lines;
    evidence.structure_incomplete = lexed.incomplete || structure.incomplete;
    if evidence.structure_incomplete {
        file.state = AnalysisState::Incomplete(
            "Source contains an unterminated literal, comment, or group".into(),
        );
    }
    if config.rules.comments {
        evidence.comments = comments::scan(&lexed, &structure, &config.thresholds);
    }
    if config.rules.escapes {
        record_escapes(entry, &lexed, &mut structure, &mut file, &mut evidence);
    }
    if config.rules.ui_a11y && jsx {
        file.findings.extend(escapes::ui_findings(path, text));
    }
    if config.rules.complexity {
        file.functions = structure.functions;
        evidence.decisions = structure.decisions;
        file.findings
            .extend(hotspot_findings(&file, &config.thresholds));
    }
    let source = clones
        .filter(|_| !lexed.incomplete)
        .map(|(interner, budget)| Source::new(&lexed, language, interner, budget));
    (file, evidence, source)
}

fn parse_source<'a>(
    entry: &SourceFile,
    text: &'a str,
    jsx: bool,
    config: &SlopConfig,
) -> (Lexed<'a>, structure::Structure) {
    let language = entry.language;
    let mut lexed = lex_jsx(text, language, jsx);
    if language == Language::Rust && !entry.is_test {
        lexed.clone_cuts = structure::rust::exclude_test_code(&mut lexed);
    }
    let structure = if config.rules.comments || config.rules.complexity || config.rules.escapes {
        structure::extract(&lexed, language)
    } else {
        structure::Structure::default()
    };
    (lexed, structure)
}

fn record_escapes(
    entry: &SourceFile,
    lexed: &Lexed<'_>,
    structure: &mut structure::Structure,
    file: &mut FileSlop,
    evidence: &mut FileEvidence,
) {
    let language = entry.language;
    let path = &entry.path;
    evidence.suppressions = suppressions(lexed, language);
    let findings = match language {
        Language::CSharp => {
            escapes::diagnostics(path, &evidence.suppressions, "Suppresses C# diagnostics")
        }
        Language::Swift => {
            escapes::diagnostics(path, &evidence.suppressions, "Suppresses Swift diagnostics")
        }
        _ => escapes::findings(path, lexed, language, entry.is_test),
    };
    file.escape_count = findings.len() as u32;
    file.findings.extend(findings);
    file.swallowed_error_count = structure.swallowed.len() as u32;
    for error in &structure.swallowed {
        file.findings.push(warning(
            path,
            error.line,
            "slop/swallowed-error",
            error.message,
        ));
    }
    evidence.handlers = std::mem::take(&mut structure.handlers);
    if !entry.is_test {
        evidence.placeholders = std::mem::take(&mut structure.placeholders);
    }
}

#[cfg(test)]
fn project(
    entries: Vec<SourceFile>,
    config: &SlopConfig,
    read: impl FnMut(&Path) -> Result<String, PortError>,
) -> Result<ProjectSlop, PortError> {
    Ok(scan(entries, config, read).0)
}

pub(super) fn scan<T: AsRef<str>>(
    mut entries: Vec<SourceFile>,
    config: &SlopConfig,
    mut read: impl FnMut(&Path) -> Result<T, PortError>,
) -> (ProjectSlop, SlopEvidence) {
    let mut report = ProjectSlop::default();
    let mut evidence = SlopEvidence::default();
    if config.mode == SlopMode::Off {
        return (report, evidence);
    }
    entries.sort_unstable_by(|left, right| {
        (left.is_test, left.language, &left.path).cmp(&(right.is_test, right.language, &right.path))
    });
    let mut resources = Resources::new(&config.thresholds);
    if config.rules.duplication {
        report.duplication_state = AnalysisState::Complete;
    }
    for entries in entries.chunk_by(|a, b| (a.is_test, a.language) == (b.is_test, b.language)) {
        let mut budget = resources.bucket();
        let start = report.files.len();
        if let Some(bucket) = measure_bucket(
            entries,
            config,
            &mut read,
            &mut budget,
            &mut report.files,
            &mut evidence,
        ) {
            record_bucket(&mut report, &mut evidence, bucket, start);
        }
    }
    report.files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    attach_clone_views(&mut report.production_clones, &mut report.files);
    attach_clone_views(&mut report.test_clones, &mut report.files);
    for file in &mut report.files {
        order_findings(file);
    }
    (report, evidence)
}

fn record_bucket(
    project: &mut ProjectSlop,
    evidence: &mut SlopEvidence,
    bucket: Bucket,
    start: usize,
) {
    let state = match bucket.report.status {
        CloneBucketStatus::Truncated(reason) => {
            let state = AnalysisState::Incomplete(reason.message().into());
            for file in &mut project.files[start..] {
                if file.state == AnalysisState::Complete {
                    file.state = state.clone();
                }
            }
            state
        }
        CloneBucketStatus::IncompletePeer => {
            AnalysisState::Incomplete("Clone bucket has incomplete peers".into())
        }
        _ => AnalysisState::Complete,
    };
    if bucket.report.role == FileRole::Test {
        project.test_clones.extend(bucket.groups);
        project.test_duplicated_lines = project
            .test_duplicated_lines
            .saturating_add(bucket.covered_lines);
    } else {
        project.production_clones.extend(bucket.groups);
        project.production_duplicated_lines = project
            .production_duplicated_lines
            .saturating_add(bucket.covered_lines);
        if project.duplication_state == AnalysisState::Complete {
            project.duplication_state = state;
        }
    }
    evidence.clone_buckets.push(bucket.report);
}

fn attach_clone_views(groups: &mut [CloneGroup], files: &mut [FileSlop]) {
    groups.sort_by(|left, right| {
        right.token_count.cmp(&left.token_count).then_with(|| {
            left.members[0]
                .path
                .cmp(&right.members[0].path)
                .then_with(|| left.members[0].start_line.cmp(&right.members[0].start_line))
        })
    });
    for (index, group) in groups.iter_mut().enumerate() {
        group.id = format!("clone-group-{}", index + 1);
    }
    for finding in clone_findings(groups, None) {
        if let Ok(index) = files.binary_search_by(|file| file.path.cmp(&finding.location.path)) {
            files[index].findings.push(finding);
        }
    }
    for group in groups {
        for local in group
            .members
            .chunk_by(|left, right| left.path == right.path)
        {
            let path = &local[0].path;
            if let Ok(index) = files.binary_search_by(|file| file.path.cmp(path)) {
                let mut members = local.to_vec();
                // Keep one peer in each file view. The project holds the full member list.
                let peer = group
                    .members
                    .first()
                    .filter(|member| &member.path != path)
                    .or_else(|| group.members.get(local.len()));
                if let Some(peer) = peer {
                    members.push(peer.clone());
                }
                files[index].clones.push(CloneGroup {
                    id: group.id.clone(),
                    token_count: group.token_count,
                    members,
                });
            }
        }
    }
}

fn order_findings(file: &mut FileSlop) {
    file.findings.sort_by(|left, right| {
        left.location
            .line
            .cmp(&right.location.line)
            .then_with(|| left.rule.cmp(&right.rule))
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn project_clone_views_include_local_occurrences_and_one_peer() {
        let config = SlopConfig {
            thresholds: hookah_domain::slop::SlopThresholds {
                min_clone_tokens: 15,
                ..Default::default()
            },
            ..Default::default()
        };
        let entries = ["c.ts", "a.ts", "b.ts"].map(|path| SourceFile {
            path: path.into(),
            language: Language::Node,
            is_test: false,
        });
        let fragment = "// @ts-ignore\nlet x: any = 1;\nlet y = 2;\nlet z = 3;\n";

        let report = project(entries.into(), &config, |path| {
            Ok(if path == Path::new("a.ts") {
                format!("{fragment}throw Error();\n{fragment}")
            } else {
                fragment.into()
            })
        })
        .unwrap();

        assert_eq!(report.production_clones.len(), 1);
        let group = &report.production_clones[0];
        assert_eq!(group.members.len(), 4);
        assert_eq!(report.production_duplicated_lines, 12);
        assert_eq!(report.files[0].duplicated_lines, 6);
        for (file, members) in report.files.iter().zip([
            vec![
                group.members[0].clone(),
                group.members[1].clone(),
                group.members[2].clone(),
            ],
            vec![group.members[2].clone(), group.members[0].clone()],
            vec![group.members[3].clone(), group.members[0].clone()],
        ]) {
            assert_eq!(
                file.clones,
                [CloneGroup {
                    id: group.id.clone(),
                    token_count: group.token_count,
                    members,
                }]
            );
            assert_eq!(
                file.findings
                    .iter()
                    .take(3)
                    .map(|f| (f.location.line, f.rule.as_deref()))
                    .collect::<Vec<_>>(),
                [
                    (Some(1), Some("slop/escape-hatch")),
                    (Some(2), Some("slop/duplication")),
                    (Some(2), Some("slop/escape-hatch")),
                ]
            );
        }
    }

    #[test]
    fn incomplete_source_only_marks_its_own_file_and_the_project_score_partial() {
        let entries = [
            ("a.ts", false),
            ("b.test.ts", true),
            ("c.ts", false),
            ("d.ts", false),
        ]
        .map(|(path, is_test)| SourceFile {
            path: path.into(),
            language: Language::Node,
            is_test,
        });

        let report = project(entries.into(), &SlopConfig::default(), |path| {
            Ok(match path.to_str().unwrap() {
                "a.ts" => "/* unterminated",
                "d.ts" => "function open() {",
                _ => "let x = 1;",
            }
            .into())
        })
        .unwrap();

        assert_eq!(
            report.duplication_state,
            AnalysisState::Incomplete("Clone bucket has incomplete peers".into())
        );
        assert!(matches!(
            report.files[0].state,
            AnalysisState::Incomplete(_)
        ));
        assert_eq!(report.files[1].state, AnalysisState::Complete);
        assert_eq!(report.files[2].state, AnalysisState::Complete);
        assert!(matches!(
            report.files[3].state,
            AnalysisState::Incomplete(_)
        ));
        let vector = hookah_domain::slop::EvidenceVector::from_project(
            &report,
            &Default::default(),
            &SlopConfig::default(),
            None,
        );
        assert!(vector.partial());
        assert!(vector.duplication.coverage.status.is_partial());
    }

    #[test]
    fn clone_groups_use_separate_languages_and_unique_project_ids() {
        let fragment = "first = change(1);
second = foo(2) + 5;
finish(second);
";
        let config = SlopConfig {
            thresholds: hookah_domain::slop::SlopThresholds {
                min_clone_tokens: 15,
                ..Default::default()
            },
            ..Default::default()
        };
        let files = |names: &[(&str, Language)]| {
            names
                .iter()
                .map(|&(path, language)| SourceFile {
                    path: path.into(),
                    language,
                    is_test: false,
                })
                .collect()
        };
        let mixed = project(
            files(&[("a.py", Language::Python), ("a.ts", Language::Node)]),
            &config,
            |_| Ok(fragment.into()),
        )
        .unwrap();
        assert!(mixed.production_clones.is_empty());
        assert_eq!(mixed.production_duplicated_lines, 0);

        let same_language = project(
            files(&[
                ("a.py", Language::Python),
                ("a.ts", Language::Node),
                ("b.py", Language::Python),
                ("b.ts", Language::Node),
            ]),
            &config,
            |_| Ok(fragment.into()),
        )
        .unwrap();
        assert_eq!(same_language.production_duplicated_lines, 12);
        let groups = same_language.production_clones;
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].id, "clone-group-1");
        assert_eq!(groups[1].id, "clone-group-2");
        for group in groups {
            assert_eq!(group.members.len(), 2);
            assert_eq!(
                group.members[0].path.extension(),
                group.members[1].path.extension()
            );
        }
    }

    #[test]
    fn clone_budgets_preserve_project_degradation_across_language_buckets() {
        let paths = [
            ("a.rs", Language::Rust, false),
            ("b.ts", Language::Node, false),
            ("c.test.ts", Language::Node, true),
        ];
        let text = "one = 1;\ntwo = 2;\nthree = 3;";
        for (tokens, work, expected) in [
            (13, 1_000, "Clone token budget exhausted"),
            (100, 50, "Clone match work budget exhausted"),
        ] {
            let config = SlopConfig {
                thresholds: hookah_domain::slop::SlopThresholds {
                    max_tokens_budget: tokens,
                    max_match_work_budget: work,
                    min_clone_tokens: 10,
                    ..Default::default()
                },
                ..Default::default()
            };
            let report = project(
                paths
                    .map(|(path, language, is_test)| SourceFile {
                        path: path.into(),
                        language,
                        is_test,
                    })
                    .into(),
                &config,
                |path| {
                    Ok(match path.to_str().unwrap() {
                        "a.rs" => format!("{text}\nfour;"),
                        "b.ts" => format!("{text}\n/* unfinished"),
                        _ => "test();".into(),
                    })
                },
            )
            .unwrap();
            let state = AnalysisState::Incomplete(expected.into());
            assert_eq!(report.duplication_state, state);
            assert_eq!(report.files[0].state, state);
            assert_eq!(
                report.files[1].state,
                AnalysisState::Incomplete(
                    "Source contains an unterminated literal, comment, or group".into()
                )
            );
            assert_eq!(report.files[2].state, AnalysisState::Complete);
            let vector = hookah_domain::slop::EvidenceVector::from_project(
                &report,
                &Default::default(),
                &config,
                None,
            );
            assert_eq!(vector.duplication.duplicated_fraction(), None);
            assert!(vector.duplication.coverage.status.is_partial());
        }
    }

    #[test]
    fn jsx_accessibility_is_opt_in_and_applies_only_to_jsx() {
        let source = "const result = <div onClick={go}>go</div>;";
        for (name, enabled, expected) in [
            ("app.tsx", true, 1),
            ("app.jsx", true, 1),
            ("app.tsx", false, 0),
            ("app.ts", true, 0),
        ] {
            let mut config = SlopConfig::default();
            config.rules.ui_a11y = enabled;
            let report = file(Path::new(name), false, Language::Node, source, &config);
            assert_eq!(
                report
                    .findings
                    .iter()
                    .filter(|finding| {
                        finding.rule.as_deref() == Some("slop/ui-clickable-non-interactive")
                    })
                    .count(),
                expected,
                "{name}, ui_a11y={enabled}"
            );
        }
    }

    #[test]
    fn extracts_function_structure_with_only_one_structure_rule_enabled() {
        let source = concat!(
            "fn f() {\n",
            "// upstream contract\nrun();\n",
            "// external state\nrun();\n",
            "// fixed schedule\nrun();\n",
            "// why this stays explicit\nrun();\n",
            "}\n",
        );
        let path = Path::new("sample.rs");

        let mut config = SlopConfig::default();
        config.rules.escapes = false;
        config.rules.complexity = false;
        let entries = vec![SourceFile {
            path: path.into(),
            language: Language::Rust,
            is_test: false,
        }];
        let (legacy, evidence) = scan(entries, &config, |_| Ok(source));
        assert_eq!(legacy.files[0].slop_comment_count, 0);
        assert!(legacy.files[0].findings.is_empty());
        assert!(legacy.files[0].functions.is_empty());
        assert_eq!(
            evidence.files[path].comments.regions[0].tag,
            crate::evidence::CommentTag::Density
        );

        config.rules.comments = false;
        config.rules.complexity = true;
        let complexity = file(path, false, Language::Rust, source, &config);
        assert_eq!(complexity.functions[0].name, "f");
        assert!(complexity.findings.is_empty());
    }

    #[test]
    fn rule_toggles_are_independent() {
        let source = "function f(x: any) {\n// Step 1: call\ntry { run(); } catch {}\nreturn x;\n}";
        let mut config = SlopConfig::default();
        config.rules.comments = false;
        config.rules.complexity = false;
        config.rules.duplication = false;
        let path = Path::new("f.ts");
        let file = file(path, false, Language::Node, source, &config);
        assert_eq!(file.sloc, 4);
        assert_eq!(file.comment_lines, 1);
        assert_eq!(file.escape_count, 1);
        assert_eq!(file.swallowed_error_count, 1);
        assert_eq!(file.findings.len(), 2);
        assert!(file.functions.is_empty());
        assert_eq!(file.slop_comment_count, 0);
    }

    #[test]
    fn exhausting_test_budget_preserves_production_analysis() {
        let options = SlopConfig {
            thresholds: hookah_domain::slop::SlopThresholds {
                max_tokens_budget: 10,
                ..Default::default()
            },
            ..Default::default()
        };
        let source = |name: &str, is_test| SourceFile {
            path: name.into(),
            language: Language::Node,
            is_test,
        };
        let files = vec![source("a.test.ts", true), source("z.ts", false)];
        let result = project(files, &options, |name| {
            Ok(if name == Path::new("a.test.ts") {
                "const value = produce(1, 2, 3, 4, 5, 6);".into()
            } else {
                "const x = 1;".into()
            })
        });
        assert!(result.is_ok());
        if let Ok(result) = result {
            assert_eq!(result.duplication_state, AnalysisState::Complete);
            assert!(matches!(
                result.files[0].state,
                AnalysisState::Incomplete(_)
            ));
            assert_eq!(result.files[1].state, AnalysisState::Complete);
        }
    }

    #[test]
    fn inline_rust_test_items_are_excluded_from_production() {
        let production = "fn start() {}\n// Why the public API stays stable.\nfn finish() {}\n";
        let mut source = String::from("fn start() {}\n");
        for cfg in [
            "test",
            "all(unix, test, any(feature = \"api\", target_os = \"macos\"))",
        ] {
            source.push_str(&format!(
                "// Step 1: set up tests\n#[allow(clippy::unwrap_used)]\n#[cfg({cfg})]\nmod inline_tests {{\n"
            ));
            source.push_str("#[test]\nfn checking() {\n// ✅ Assertion helper\n");
            source.push_str(&"assert_eq!(result, 42);\n".repeat(225));
            source.push_str("}\n}\n");
        }
        source.push_str("// Why the public API stays stable.\nfn finish() {}\n");
        let config = SlopConfig::default();
        let path = Path::new("src/example.rs");
        let clean = file(path, false, Language::Rust, production, &config);
        let report = file(path, false, Language::Rust, &source, &config);
        assert_eq!(report.state, AnalysisState::Complete);
        assert_eq!(report.sloc, clean.sloc);
        assert_eq!(report.comment_lines, clean.comment_lines);
        assert_eq!(report.escape_count, 0);
        assert!(report.findings.is_empty());
        assert!(report.clones.is_empty());
        assert_eq!(
            report
                .functions
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>(),
            ["start", "finish"]
        );
        assert_eq!(
            report.functions[1].start_line,
            source.lines().count() as u32
        );
    }

    #[test]
    fn rust_test_cfg_does_not_remove_other_cfg_items() {
        let source = concat!(
            "#[cfg(any(test, unix))]\n#[allow(unused)]\nfn shared() {}\n",
            "#[cfg(not(test))]\nfn production() {}\n",
            "#[cfg(all(test, unix))]\nuse crate::{one, two};\n",
            "#[cfg(test)]\nconst FIXTURE: i32 = { 42 };\n",
            "#[cfg(test)]\nfn fixture() {} fn same_line() {}\n",
            "mod inline {\n#![cfg(all(test, unix))]\nfn inner() {}\n}\n",
            "pub(crate) fn from_body<A>() where A: Into<Vec<u8>>, A: Clone {\n#![cfg(test)]\n}\n",
            "pub fn returns_impl() -> impl Clone {\n#![cfg(test)]\ntrue\n}\n",
            "#[cfg(test)]\nfn outer<A>() where A: Into<usize>, A: Clone {\nlet _ = 1;\n}\n",
        );
        let report = file(
            Path::new("src/lib.rs"),
            false,
            Language::Rust,
            source,
            &SlopConfig::default(),
        );
        assert_eq!(report.state, AnalysisState::Complete);
        assert_eq!(
            report
                .functions
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>(),
            ["shared", "production", "same_line"]
        );
        assert_eq!(report.escape_count, 1);
        assert_eq!(report.sloc, 6);
    }

    #[test]
    fn rust_crate_level_test_cfg_excludes_the_crate_from_production() {
        let source = "#![allow(clippy::unwrap_used)]\n#![cfg(all(test, unix))]\nfn sample() { value().unwrap(); }\n";
        let config = SlopConfig::default();
        let path = Path::new("src/sample.rs");
        let production = file(path, false, Language::Rust, source, &config);
        assert_eq!(production.sloc, 0);
        assert_eq!(production.escape_count, 0);
        assert!(production.functions.is_empty());
        let tests = file(path, true, Language::Rust, source, &config);
        assert_eq!(tests.sloc, 3);
        assert_eq!(tests.functions.len(), 1);
        assert_eq!(tests.escape_count, 0);
    }

    #[test]
    fn production_clones_cannot_span_removed_rust_test_items() {
        let before = format!("fn first() {{\n{}}}\n", "left += 1;\n".repeat(12));
        let after = format!("fn second() {{\n{}}}\n", "right -= 1;\n".repeat(12));
        let between = format!(
            "#[cfg(test)]\nmod tests {{\nfn fixture() {{\n{}}}\n}}\n",
            "assert_eq!(actual, expected);\n".repeat(20)
        );
        let entries = ["left.rs", "right.rs"]
            .into_iter()
            .map(|path| SourceFile {
                path: path.into(),
                language: Language::Rust,
                is_test: false,
            })
            .collect();
        let result = project(entries, &SlopConfig::default(), |path| {
            Ok(if path == Path::new("left.rs") {
                format!("{before}{between}{after}")
            } else {
                format!("{before}{after}")
            })
        });
        let Ok(result) = result else {
            panic!("Source analysis failed: {result:?}")
        };
        assert_eq!(result.duplication_state, AnalysisState::Complete);
        assert!(result.production_clones.is_empty());
        assert_eq!(result.production_duplicated_lines, 0);
        assert_eq!(result.files[0].sloc, result.files[1].sloc);
    }

    #[test]
    fn rust_test_files_exempt_lint_allows_but_keep_other_findings() {
        let source = "#![allow(clippy::unwrap_used)]\nfn sample() { match result { Err(_) => {}, _ => {} } }\n";
        let config = SlopConfig::default();
        let report = file(
            Path::new("tests/sample.rs"),
            true,
            Language::Rust,
            source,
            &config,
        );
        assert_eq!(report.escape_count, 0);
        assert_eq!(report.swallowed_error_count, 1);
        assert_eq!(report.functions.len(), 1);
    }

    #[test]
    fn analyzes_a_three_hundred_line_file_quickly() {
        let text: String = (0..65).map(|index| format!("function f{index}(a: number) {{\n  const value = a + {index};\n  if (value > 0) return value;\n  return a;\n}}\n")).collect();
        let config = SlopConfig::default();
        let mut best = Duration::MAX;
        for _ in 0..3 {
            let start = Instant::now();
            let report = file(
                Path::new("sample.ts"),
                false,
                Language::Node,
                &text,
                &config,
            );
            best = best.min(start.elapsed());
            assert_eq!(report.sloc, 325);
            assert_eq!(report.functions.len(), 65);
            assert_eq!(report.state, AnalysisState::Complete);
        }
        eprintln!("325 source lines: {:.3} ms", best.as_secs_f64() * 1000.0);
        let limit = if cfg!(debug_assertions) { 75 } else { 15 };
        assert!(
            best < Duration::from_millis(limit),
            "325 source lines took {best:?}"
        );
    }
}
