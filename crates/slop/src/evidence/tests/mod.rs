use super::review::{body_shape, brace_handler, call, word};
use super::{BodyShape, DecisionKind, DecisionProfile, HandlerBreadth, TrackDecision};
use crate::lexer::{Language, lex};

#[test]
fn cpp_handler_classifies_builtin_types_and_exception_bindings() {
    use HandlerBreadth::{Broad, Specific, Unknown};
    let cases = [
        ("(unsigned long long int value)", (Specific, Some("value"))),
        ("(unsigned long long long int)", (Unknown, None)),
        ("(const int* const)", (Specific, None)),
        ("(long double value)", (Specific, Some("value"))),
        ("(short unsigned)", (Specific, None)),
        ("(int error)", (Specific, Some("error"))),
        (
            "(const volatile class ::std::exception&& ex)",
            (Broad, Some("ex")),
        ),
        ("(const volatile)", (Unknown, None)),
        ("(::)", (Unknown, None)),
        ("(::exception)", (Broad, None)),
        ("(other::exception)", (Specific, None)),
        ("(std::logic_error)", (Specific, None)),
        ("(outer::inner::Error * ex)", (Specific, Some("ex"))),
        ("(outer + Error)", (Unknown, None)),
        ("(outer::42)", (Unknown, None)),
        ("(Error<T> ex)", (Unknown, Some("ex"))),
        ("(std::exception)", (Broad, None)),
        ("(exception &err)", (Broad, Some("err"))),
        ("(42 err)", (Unknown, None)),
        ("(int 42)", (Unknown, None)),
    ];

    let handlers = cases.map(|(source, _)| {
        let lexed = lex(source, Language::Cpp);
        let (breadth, binding) = brace_handler(&lexed.tokens, Language::Cpp);
        (breadth, binding.map(str::to_owned))
    });

    assert_eq!(
        handlers,
        cases.map(|(_, (breadth, binding))| (breadth, binding.map(str::to_owned)))
    );
}

#[test]
fn cpp_review_only_counts_complete_ignored_diagnostic_pragmas() {
    use hookah_domain::slop::SuppressionBreadth;
    let lexed = lex(
        concat!(
            "#pragma clang diagnostic ignored \"-Wpadded\"\n",
            "#pragma GCC diagnostic ignored \"-Wall\"\n",
            "#pragma clang diagnostic ignored\n",
            "#pragma other diagnostic ignored \"-Wextra\"\n",
            "#define clang diagnostic ignored \"-Wextra\"\n",
            "#pragma clang warning ignored \"-Wextra\"\n",
            "#pragma clang diagnostic warning \"-Wextra\"\n",
            "#pragma clang diagnostic ignored FLAG\n",
            "#pragma clang diagnostic ignored \"\"\n",
            "#pragma GCC diagnostic ignored \"-Wextra\"\n",
            "#pragma clang diagnostic ignored \"-Weverything\"\n",
            "#pragma GCC diagnostic ignored \"-w\"\n",
            "#pragma clang diagnostic ignored \"-Wconversion\" ;\n",
        ),
        Language::Cpp,
    );

    let sites = super::suppressions::cpp_pragma_sites(&lexed);
    let summaries: Vec<_> = sites
        .into_iter()
        .map(|site| (site.line, site.breadth))
        .collect();

    assert_eq!(
        summaries,
        [
            (1, SuppressionBreadth::Named(vec!["-Wpadded".into()])),
            (2, SuppressionBreadth::Blanket),
            (9, SuppressionBreadth::Blanket),
            (10, SuppressionBreadth::Blanket),
            (11, SuppressionBreadth::Blanket),
            (12, SuppressionBreadth::Blanket),
            (13, SuppressionBreadth::Named(vec!["-Wconversion".into()])),
        ]
    );
}

#[test]
fn cpp_review_nolint_end_includes_code_only_on_the_comment_start_line() {
    let lexed = lex(
        concat!(
            "// NOLINTBEGIN\n",
            "int a; // NOLINTEND\n",
            "// NOLINTBEGIN\n",
            "int b; /* continuing\n",
            "NOLINTEND */ int c;\n",
        ),
        Language::Cpp,
    );

    let report = super::suppressions::scan(&lexed, Language::Cpp);

    assert_eq!(report.affected_code_lines, [2, 4]);
}

#[test]
fn cpp_review_nolint_selectors_are_consumed_as_a_single_directive() {
    use hookah_domain::slop::SuppressionBreadth;
    let lexed = lex(
        "// café _NOLINT NOLINT(NOLINT) NOLINTNEXTLINE(check)\n",
        Language::Cpp,
    );

    let report = super::suppressions::scan(&lexed, Language::Cpp);
    let summaries: Vec<_> = report
        .sites
        .into_iter()
        .map(|site| (site.directive, site.breadth))
        .collect();

    assert_eq!(
        summaries,
        [
            ("NOLINT", SuppressionBreadth::Named(vec!["NOLINT".into()])),
            (
                "NOLINTNEXTLINE",
                SuppressionBreadth::Named(vec!["check".into()])
            ),
        ]
    );
}

#[test]
fn recording_supported_events_preserves_an_incomplete_profile() {
    let mut profile = DecisionProfile::new(0);
    profile.complete = false;

    profile.record(1, "if");

    assert!(!profile.complete);
    assert_eq!(
        profile.histogram.get(&(1, DecisionKind::Conditional)),
        Some(&1)
    );
    assert_eq!(profile.load, Some(2));
}

#[test]
fn malformed_headers_do_not_infer_a_binding_or_breadth() {
    let headers = [
        (Language::Node, "[e)"),
        (Language::Node, "(e]"),
        (Language::Node, "(42)"),
        (Language::Node, "(42: unknown)"),
        (Language::Node, "(e = unknown)"),
        (Language::Java, ""),
        (Language::Java, "(java.lang. e)"),
        (Language::Java, "(java,lang e)"),
    ];

    let findings = headers.map(|(language, text)| {
        let lexed = lex(text, language);
        let (breadth, binding) = brace_handler(&lexed.tokens, language);
        (breadth, binding.map(str::to_owned))
    });

    assert_eq!(
        &findings[..6],
        &[const { (HandlerBreadth::Unknown, None) }; 6]
    );
    assert_eq!(
        &findings[6..],
        &[
            (HandlerBreadth::Unknown, Some("e".into())),
            (HandlerBreadth::Unknown, Some("e".into())),
        ]
    );
}

#[test]
fn java_rejects_a_non_identifier_after_the_exception_type() {
    let lexed = lex("(Exception 42)", Language::Java);

    let handler = brace_handler(&lexed.tokens, Language::Java);

    assert_eq!(handler, (HandlerBreadth::Unknown, None));
}

#[test]
fn php_classifies_a_union_without_a_binding() {
    let lexed = lex(r"<?php (Project\Failure | \Exception)", Language::Php);

    let handler = brace_handler(&lexed.tokens, Language::Php);

    assert_eq!(handler, (HandlerBreadth::Broad, None));
}

#[test]
fn only_java_lang_exception_types_get_the_qualified_broad_spelling() {
    let headers = [
        "(java.lang.Throwable e)",
        "(other.lang.Throwable e)",
        "(java.util.Throwable e)",
        "(java.lang.OtherException e)",
    ];

    let breadth =
        headers.map(|header| brace_handler(&lex(header, Language::Java).tokens, Language::Java).0);

    assert_eq!(
        breadth,
        [
            HandlerBreadth::Broad,
            HandlerBreadth::Specific,
            HandlerBreadth::Specific,
            HandlerBreadth::Specific,
        ]
    );
}

#[test]
fn a_signed_string_and_optional_method_are_outside_supported_handler_shapes() {
    let bodies = ["return +\"1\";", "console?.warn(e);"];

    let shapes =
        bodies.map(|body| body_shape(&lex(body, Language::Node).tokens, Language::Node, None));

    assert_eq!(shapes, [BodyShape::Other, BodyShape::Other]);
}

#[test]
fn call_classification_requires_a_complete_argument_list() {
    let incomplete = lex("logger.warn(error", Language::Node);

    let recognized = call(&incomplete.tokens);

    assert!(recognized.is_none());
}

#[test]
fn call_classification_preserves_nested_arguments_without_outer_delimiters() {
    let source = lex("warn(format(error), label)", Language::Node);

    let names = call(&source.tokens).map(|(callee, args)| {
        (
            callee.iter().map(|token| token.text).collect::<Vec<_>>(),
            args.iter().map(|token| token.text).collect::<Vec<_>>(),
        )
    });

    assert_eq!(
        names,
        Some((
            vec!["warn"],
            vec!["format", "(", "error", ")", ",", "label"]
        ))
    );
}

#[test]
fn php_global_exception_is_broad_but_project_exception_is_specific() {
    let global = lex(r"<?php (\Exception $error)", Language::Php);
    let local = lex(r"<?php (Project\Exception $error)", Language::Php);

    let (global, _) = brace_handler(&global.tokens, Language::Php);
    let (local, _) = brace_handler(&local.tokens, Language::Php);

    assert_eq!(global, HandlerBreadth::Broad);
    assert_eq!(local, HandlerBreadth::Specific);
}

#[test]
fn rust_macro_scan_skips_nested_tokens_then_records_the_following_placeholder() {
    use super::{PlaceholderKind, placeholders::rust_macros};
    use crate::structure::Delimiters;

    let source = lex(
        "fn run() { ignore!(todo!());\nunimplemented!(); }",
        Language::Rust,
    );
    let pairs = Delimiters::new(&source.tokens);

    let sites = rust_macros(&source.tokens, &pairs);

    assert_eq!(
        sites
            .iter()
            .map(|site| (site.line, site.kind))
            .collect::<Vec<_>>(),
        [(2, PlaceholderKind::RustUnimplemented)]
    );
}

#[test]
fn qualified_java_suppression_reads_rules_after_the_full_annotation_name() {
    use super::{SuppressionBreadth, SuppressionScope, suppressions};

    let source = lex(
        "class Reader {\n@java.lang.SuppressWarnings({\"unchecked\", \"deprecation\"})\nvoid read() {}\n}",
        Language::Java,
    );

    let report = suppressions(&source, Language::Java);

    assert!(matches!(&report.sites[..], [site] if site.line == 2
        && site.scope == SuppressionScope::Unknown
        && site.breadth == SuppressionBreadth::Named(vec!["deprecation".into(), "unchecked".into()])));
}

#[test]
fn java_suppressions_reject_incomplete_or_similarly_named_annotations() {
    let source = lex(
        concat!(
            "@vendor.lang.SuppressWarnings(\"wrong root\")\n",
            "@java.util.SuppressWarnings(\"wrong package\")\n",
            "@java.lang.SuppressWarningsExtra(\"suffix\")\n",
            "@java:lang.SuppressWarnings(\"first separator\")\n",
            "@java.lang:SuppressWarnings(\"second separator\")\n",
            "@SuppressWarnings\n",
            "@SuppressWarnings(\"unchecked\")\n",
            "@java.lang.SuppressWarnings(KEY)\n",
        ),
        Language::Java,
    );

    let report = super::suppressions(&source, Language::Java);
    let sites: Vec<_> = report
        .sites
        .into_iter()
        .map(|site| (site.line, site.breadth))
        .collect();

    assert_eq!(
        sites,
        [
            (
                7,
                super::SuppressionBreadth::Named(vec!["unchecked".into()])
            ),
            (8, super::SuppressionBreadth::Unknown)
        ]
    );
}

#[test]
fn line_suppression_counts_the_target_line_only() {
    use super::suppressions;

    let source = lex(
        "read();\n// eslint-disable-next-line no-console\nconsole.log(value);\nfinish();\n",
        Language::Node,
    );

    let report = suppressions(&source, Language::Node);

    assert_eq!(report.affected_code_lines, [3]);
}

#[test]
fn keyword_matching_respects_php_case_rules_without_treating_strings_as_code() {
    let spellings = [
        (Language::Php, "<?php RETURN"),
        (Language::Node, "RETURN"),
        (Language::Node, "\"return\""),
    ];

    let results = spellings
        .map(|(language, source)| word(&lex(source, language).tokens[0], "return", language));

    assert_eq!(results, [true, false, false]);
}
