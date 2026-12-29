use super::review::{body_shape, brace_handler, call, word};
use super::{BodyShape, DecisionKind, DecisionProfile, HandlerBreadth, TrackDecision};
use crate::lexer::{Language, lex};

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
