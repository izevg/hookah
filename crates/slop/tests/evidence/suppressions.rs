use super::{Language, Path, SlopConfig, analyze_sources, input};
use hookah_slop::evidence::{SuppressionBreadth, SuppressionReport, SuppressionScope};

fn suppressions(path: &str, language: Language, text: &str) -> SuppressionReport {
    let (_, mut evidence) =
        analyze_sources(&[input(path, language, text)], &SlopConfig::default()).unwrap();
    evidence.files.remove(Path::new(path)).unwrap().suppressions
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
