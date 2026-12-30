use super::{Language, Path, SlopConfig, analyze_sources, input};
use hookah_slop::evidence::{SuppressionBreadth, SuppressionReport, SuppressionScope};

fn suppressions(path: &str, language: Language, text: &str) -> SuppressionReport {
    let (_, mut evidence) =
        analyze_sources(&[input(path, language, text)], &SlopConfig::default()).unwrap();
    evidence.files.remove(Path::new(path)).unwrap().suppressions
}

#[test]
fn block_suppressions_keep_directive_lines_and_next_code_scope() {
    let php = "<?php\n/**\n * @psalm-suppress MixedAssignment\n * @mago-expect analysis:unused-variable\n * @mago-ignore format:line-length\n */\nrun();";
    let node = "/*\n * @ts-ignore\n */\nrun();";

    let php = suppressions("a.php", Language::Php, php);
    let node = suppressions("a.ts", Language::Node, node);

    assert_eq!(
        php.sites
            .iter()
            .map(|site| (site.directive, site.line))
            .collect::<Vec<_>>(),
        [
            ("@psalm-suppress", 3),
            ("@mago-expect", 4),
            ("@mago-ignore", 5),
        ]
    );
    assert_eq!(node.sites[0].line, 2);
    assert_eq!(node.sites[0].scope, SuppressionScope::Line(4));
    assert_eq!(node.affected_code_lines, [4]);
}

#[test]
fn a_same_line_eslint_region_covers_the_code_between_directives() {
    let text = "/* eslint-disable no-alert */ alert(); /* eslint-enable no-alert */\nfinish();";

    let report = suppressions("a.ts", Language::Node, text);

    assert_eq!(report.sites[0].scope, SuppressionScope::Line(1));
    assert_eq!(report.affected_code_lines, [1]);
}

#[test]
fn an_eslint_region_includes_code_before_a_trailing_enable() {
    let text = "/* eslint-disable no-alert */\nalert(); /* eslint-enable no-alert */\nfinish();";

    let report = suppressions("a.ts", Language::Node, text);

    assert_eq!(
        report.sites[0].scope,
        SuppressionScope::Region {
            start_line: 1,
            end_line: 2
        }
    );
    assert_eq!(report.affected_code_lines, [2]);
}

#[test]
fn an_eslint_disable_after_the_last_code_has_a_valid_empty_coverage_region() {
    let text = "finish();\n/* eslint-disable no-alert */";

    let report = suppressions("a.ts", Language::Node, text);

    assert_eq!(
        report.sites[0].scope,
        SuppressionScope::Region {
            start_line: 2,
            end_line: 2
        }
    );
    assert!(report.affected_code_lines.is_empty());
}

#[test]
fn blanket_spellings_ignore_case_and_rust_reasons_do_not_consume_lints() {
    let python = "run()  # noqa: ALL";
    let java = "@SuppressWarnings(\"ALL\") class A {}";
    let rust = "#[allow(reason = \"why\", dead_code)]\nfn retained() {}";

    let python = suppressions("a.py", Language::Python, python);
    let java = suppressions("A.java", Language::Java, java);
    let rust = suppressions("a.rs", Language::Rust, rust);

    assert_eq!(python.sites[0].breadth, SuppressionBreadth::Blanket);
    assert_eq!(java.sites[0].breadth, SuppressionBreadth::Blanket);
    assert_eq!(
        rust.sites[0].breadth,
        SuppressionBreadth::Named(vec!["dead_code".into()])
    );
}

fn breadth_by_scope(report: &SuppressionReport) -> Vec<(SuppressionScope, SuppressionBreadth)> {
    report
        .sites
        .iter()
        .map(|site| (site.scope, site.breadth.clone()))
        .collect()
}

#[test]
fn eslint_enable_ends_the_matching_named_region() {
    let text = concat!(
        "// eslint-disable-next-line no-undef\n",
        "load(); // eslint-disable-line no-unused-vars, no-undef\n",
        "/* eslint-disable no-alert */\n",
        "alert('temporary');\n",
        "\n",
        "/* eslint-enable no-alert */\n",
        "alert('outside the region');\n",
        "// @ts-ignore\n",
        "load();\n",
    );
    let report = suppressions("a.ts", Language::Node, text);
    let scopes: Vec<_> = report.sites.iter().map(|site| site.scope).collect();

    assert_eq!(
        scopes,
        [
            SuppressionScope::Line(2),
            SuppressionScope::Line(2),
            SuppressionScope::Region {
                start_line: 3,
                end_line: 5
            },
            SuppressionScope::Line(9),
        ]
    );
    assert_eq!(report.affected_code_lines, [2, 4, 9]);
}

#[test]
fn selective_eslint_enables_leave_the_other_suppressed_rules_active() {
    let text = concat!(
        "/* eslint-disable no-alert, no-console */\n",
        "alert();\n",
        "/* eslint-enable no-unused-vars */\n",
        "alert();\n",
        "/* eslint-enable no-alert */\n",
        "console.info();\n",
        "/* eslint-enable no-console */\n",
        "console.info();\n",
    );

    let report = suppressions("a.ts", Language::Node, text);

    assert_eq!(
        report.sites[0].scope,
        SuppressionScope::Region {
            start_line: 1,
            end_line: 6
        }
    );
    assert_eq!(
        report.sites[0].breadth,
        SuppressionBreadth::Named(vec!["no-alert".into(), "no-console".into()])
    );
    assert_eq!(report.affected_code_lines, [2, 4, 6]);
}

#[test]
fn eslint_scope_depends_on_the_position_of_the_first_code_line() {
    let prologue = "/* eslint-disable -- migration */ load();\nfinish();";
    let later = "load();\n/* eslint-disable */\nfinish();\n/* eslint-enable */\nend();";

    let initial = suppressions("a.ts", Language::Node, prologue);
    let region = suppressions("a.ts", Language::Node, later);

    assert_eq!(initial.sites[0].scope, SuppressionScope::File);
    assert_eq!(initial.sites[0].breadth, SuppressionBreadth::Blanket);
    assert_eq!(initial.affected_code_lines, [1, 2]);
    assert_eq!(
        region.sites[0].scope,
        SuppressionScope::Region {
            start_line: 2,
            end_line: 3
        }
    );
    assert_eq!(region.affected_code_lines, [3]);
}

#[test]
fn rust_attributes_identify_crate_item_and_inner_region_scopes() {
    let text = concat!(
        "#![allow(warnings)]\n",
        "#[allow(unused, clippy::needless_return, reason = \"local\")]\n",
        "fn a() {\n",
        "    #![allow(clippy::all)]\n",
        "    run();\n",
        "}\n",
        "fn b() {}\n",
    );
    let report = suppressions("a.rs", Language::Rust, text);
    let sites = breadth_by_scope(&report);

    assert_eq!(
        sites,
        [
            (SuppressionScope::File, SuppressionBreadth::Blanket),
            (
                SuppressionScope::Region {
                    start_line: 2,
                    end_line: 6
                },
                SuppressionBreadth::Named(vec!["clippy::needless_return".into(), "unused".into()])
            ),
            (
                SuppressionScope::Region {
                    start_line: 4,
                    end_line: 6
                },
                SuppressionBreadth::Blanket
            ),
        ]
    );
    assert_eq!(report.affected_code_lines, [1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn rust_suppression_requires_an_allow_attribute_and_a_known_target_range() {
    let malformed = concat!(
        "#(allow(unused))\n",
        "#[deny(unused)]\n",
        "#[allow[unused]]\n",
        "#[allow(unused) trailing]\n",
    );
    let orphan = "#[allow(unused)]";

    let skipped = suppressions("a.rs", Language::Rust, malformed);
    let unattached = suppressions("b.rs", Language::Rust, orphan);

    assert!(skipped.sites.is_empty());
    assert_eq!(unattached.sites[0].scope, SuppressionScope::Unknown);
    assert!(unattached.affected_code_lines.is_empty());
}

#[test]
fn python_suppressions_preserve_named_rule_lists_and_omit_lookalikes() {
    let text = concat!(
        "# ruff: noqa: F401\n",
        "load()  # noqa: F401, E501, F401\n",
        "save()  # type: ignore[assignment]\n",
        "done()  # type: ignored\n",
    );
    let report = suppressions("a.py", Language::Python, text);
    let sites = breadth_by_scope(&report);

    assert_eq!(
        sites,
        [
            (
                SuppressionScope::File,
                SuppressionBreadth::Named(vec!["F401".into()])
            ),
            (
                SuppressionScope::Line(2),
                SuppressionBreadth::Named(vec!["E501".into(), "F401".into()])
            ),
            (
                SuppressionScope::Line(3),
                SuppressionBreadth::Named(vec!["assignment".into()])
            ),
        ]
    );
    assert_eq!(report.affected_code_lines, [2, 3, 4]);
}

#[test]
fn java_suppressions_preserve_annotation_breadth_and_abstain_on_unresolved_scopes() {
    let text = concat!(
        "@java.lang.SuppressWarnings({\"unchecked\", \"deprecation\"}) class A {}\n",
        "@SuppressWarnings(\"all\") class B {}\n",
        "@other.lang.SuppressWarnings(\"all\") class C {}\n",
        "@Other(\"all\") class D {}\n",
        "class E { void f() { tool.SuppressWarnings(\"all\"); } }\n",
    );
    let report = suppressions("A.java", Language::Java, text);
    let sites = breadth_by_scope(&report);

    assert_eq!(
        sites,
        [
            (
                SuppressionScope::Unknown,
                SuppressionBreadth::Named(vec!["deprecation".into(), "unchecked".into()])
            ),
            (SuppressionScope::Unknown, SuppressionBreadth::Blanket),
        ]
    );
    assert!(report.affected_code_lines.is_empty());
}

#[test]
fn php_suppression_comments_target_the_current_or_following_line() {
    let text = concat!(
        "<?php\n",
        "// @phpstan-ignore-next-line\n",
        "load();\n",
        "save(); // @phpstan-ignore variable.undefined (legacy)\n",
        "// @phpstan-ignore variable.undefined\n",
        "finish();\n",
    );

    let report = suppressions("a.php", Language::Php, text);
    let sites = breadth_by_scope(&report);

    assert_eq!(
        sites,
        [
            (SuppressionScope::Line(3), SuppressionBreadth::Blanket),
            (
                SuppressionScope::Line(4),
                SuppressionBreadth::Named(vec!["variable.undefined".into()])
            ),
            (
                SuppressionScope::Line(6),
                SuppressionBreadth::Named(vec!["variable.undefined".into()])
            ),
        ]
    );
    assert_eq!(report.affected_code_lines, [3, 4, 6]);
}

#[test]
fn cpp_nolint_comments_and_diagnostic_pragmas_record_breadth_and_scope() {
    let text = concat!(
        "#pragma clang diagnostic ignored \"-Wunused-variable\"\n",
        "#pragma GCC diagnostic ignored \"-Wall\"\n",
        "int a = 0; // NOLINT\n",
        "// NOLINTNEXTLINE(modernize-use-nullptr)\n",
        "int* p = 0;\n",
        "// NOLINTBEGIN(readability-magic-numbers)\n",
        "int x = 42;\n",
        "// NOLINTEND(readability-magic-numbers)\n",
        "int y = 7;\n",
    );

    let (legacy, mut evidence) = analyze_sources(
        &[input("src/a.cpp", Language::Cpp, text)],
        &SlopConfig::default(),
    )
    .unwrap();
    let report = evidence
        .files
        .remove(Path::new("src/a.cpp"))
        .unwrap()
        .suppressions;
    let sites = breadth_by_scope(&report);

    assert_eq!(
        sites,
        [
            (
                SuppressionScope::Unknown,
                SuppressionBreadth::Named(vec!["-Wunused-variable".into()])
            ),
            (SuppressionScope::Unknown, SuppressionBreadth::Blanket),
            (SuppressionScope::Line(3), SuppressionBreadth::Blanket),
            (
                SuppressionScope::Line(5),
                SuppressionBreadth::Named(vec!["modernize-use-nullptr".into()])
            ),
            (
                SuppressionScope::Region {
                    start_line: 6,
                    end_line: 7,
                },
                SuppressionBreadth::Named(vec!["readability-magic-numbers".into()])
            ),
        ]
    );
    assert_eq!(report.affected_code_lines, [3, 5, 7]);
    assert!(
        legacy.files[0]
            .findings
            .iter()
            .filter(|f| f.rule.as_deref() == Some("slop/escape-hatch"))
            .count()
            >= 5
    );
}
