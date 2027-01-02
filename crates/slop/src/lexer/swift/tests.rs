use super::lex;
use crate::lexer::{Lexed, Token};

fn spellings<'a>(lexed: &Lexed<'a>) -> Vec<&'a str> {
    lexed.tokens.iter().map(|t| t.text).collect()
}

#[test]
fn division_operators_do_not_start_comments() {
    let source = "total /= price / 2 // share";

    let result = lex(source);
    let tokens = spellings(&result);

    assert_eq!(tokens, ["total", "/=", "price", "/", "2"]);
    assert_eq!(result.comments.len(), 1);
    assert_eq!(result.comments[0].text, "// share");
}

#[test]
fn nested_unicode_comments_preserve_lines_and_doc_status() {
    let source = "/// API\n/* α /* body */\n /* nested */ */ var x // value\n/** doc */";

    let result = lex(source);
    let comments: Vec<_> = result
        .comments
        .iter()
        .map(|c| (c.line, c.end_line, c.doc, c.trailing))
        .collect();
    let tokens = spellings(&result);

    assert_eq!(
        comments,
        [
            (1, 1, true, false),
            (2, 3, false, false),
            (3, 3, false, true),
            (4, 4, true, false)
        ]
    );
    assert_eq!(tokens, ["var", "x"]);
    assert_eq!(result.code_lines, [3]);
    assert_eq!(result.comment_lines, 4);
    assert!(!result.incomplete);
}

#[test]
fn consecutive_unclosed_identifiers_keep_the_scan_incomplete() {
    let source = "`first\n`second\n`valid`";

    let result = lex(source);
    let names = spellings(&result);

    assert!(result.incomplete);
    assert_eq!(names, ["`first", "`second", "`valid`"]);
}

#[test]
fn only_documentation_blocks_set_the_doc_flag() {
    let source = "/**/ /*** SECTION ***/ /****/ /* plain */ /** API */";

    let result = lex(source);
    let flags: Vec<_> = result.comments.iter().map(|c| c.doc).collect();

    assert_eq!(flags, [false, false, false, false, true]);
    assert!(!result.incomplete);
}

#[test]
fn nested_comments_fail_closed_at_the_depth_limit() {
    let source = format!("{} body {} next", "/*".repeat(255), "*/".repeat(255));
    let excessive = format!("/*{source}*/ next");

    let accepted = lex(&source);
    let rejected = lex(&excessive);
    let truncated = lex("/* /* inner */ unfinished");
    let names = spellings(&accepted);

    assert!(!accepted.incomplete);
    assert_eq!(names, ["next"]);
    assert!(rejected.incomplete);
    assert!(rejected.tokens.is_empty());
    assert!(truncated.incomplete);
    assert_eq!(truncated.comments[0].text, "/* /* inner */ unfinished");
}

#[test]
fn interpolation_reenters_code_through_nested_calls_strings_and_comments() {
    let source = r#""a \" \\(notCode) \(f((1), "b \(x)", /* ) */ y)) tail" + z"#;

    let result = lex(source);
    let tokens = spellings(&result);
    let literals: Vec<_> = result
        .tokens
        .iter()
        .filter(|t| t.literal())
        .map(|t| t.text)
        .collect();

    assert_eq!(
        tokens,
        [
            r#""a \" \\(notCode) \"#,
            "(",
            "f",
            "(",
            "(",
            "1",
            ")",
            ",",
            r#""b \"#,
            "(",
            "x",
            ")",
            "\"",
            ",",
            "y",
            ")",
            ")",
            " tail\"",
            "+",
            "z"
        ]
    );
    assert_eq!(
        literals,
        [r#""a \" \\(notCode) \"#, "1", r#""b \"#, "\"", " tail\""]
    );
    assert_eq!(result.comments[0].text, "/* ) */");
    assert!(!result.incomplete);
}

#[test]
fn extended_delimiters_match_quotes_escapes_and_interpolation_hash_counts() {
    let source = r###"#"a \#(x) \#" b"# ##"a "# \#(y) \##(z) \##" c"##"###;

    let result = lex(source);
    let tokens = spellings(&result);

    assert_eq!(
        tokens,
        [
            r###"#"a \#"###,
            "(",
            "x",
            ")",
            r###" \#" b"#"###,
            r###"##"a "# \#(y) \##"###,
            "(",
            "z",
            ")",
            r###" \##" c"##"###
        ]
    );
    assert!(!result.incomplete);
}

#[test]
fn multiline_literals_keep_physical_ranges_and_ignore_comment_syntax() {
    let source = "let s = \"\"\"\n// not a comment\n\"\"\"\n#\"\"\"\n\"\"\" \\#(v)\n\"\"\"#";

    let result = lex(source);
    let spans: Vec<_> = result
        .tokens
        .iter()
        .filter(|t| t.literal())
        .map(|t| (t.line, t.end_line))
        .collect();

    assert_eq!(spans, [(1, 3), (4, 5), (5, 6)]);
    assert_eq!(result.code_lines, [1, 2, 3, 4, 5, 6]);
    assert!(result.comments.is_empty());
    assert!(!result.incomplete);
}

#[test]
fn unterminated_literals_report_partial_coverage_and_resume_on_new_lines() {
    let incomplete = [
        "\"truncated",
        "#\"wrong\"",
        "\"\"\"\n",
        "\"\\(x)",
        "\"\\(x",
        "\"\\",
        "`class\n",
    ];

    let partial = incomplete.map(|source| lex(source).incomplete);
    let result = lex("\"missing\nlet x = 4");
    let tokens = spellings(&result);

    assert_eq!(partial, [true; 7]);
    assert_eq!(tokens, ["\"missing", "let", "x", "=", "4"]);
    assert!(result.incomplete);
}

#[test]
fn deeply_nested_strings_stop_before_recursive_stack_exhaustion() {
    let valid = format!("{}x{}", "\"\\(".repeat(64), ")\"".repeat(64));
    let excess = format!("\"\\({valid})\"");

    let accepted = lex(&valid);
    let rejected = lex(&excess);

    assert!(!accepted.incomplete);
    assert_eq!(accepted.tokens.len(), 257);
    assert!(rejected.incomplete);
}

#[test]
fn escaped_names_and_attributes_remain_identifiers_even_for_reserved_words() {
    let source = "`class` `default` `init` @Test @available @Sendable café $0";

    let result = lex(source);
    let identifiers: Vec<_> = result
        .tokens
        .iter()
        .filter(|t| t.ident())
        .map(|t| t.text)
        .collect();

    assert_eq!(
        identifiers,
        [
            "`class`",
            "`default`",
            "`init`",
            "@Test",
            "@available",
            "@Sendable",
            "café",
            "$0"
        ]
    );
    assert!(!result.incomplete);
}

#[test]
fn keywords_are_fixed_and_boolean_nil_and_numeric_values_are_literals() {
    let source = "func async throws guard let else repeat where willSet true false nil 0x4p+2";

    let result = lex(source);
    let classes: Vec<_> = result.tokens.iter().map(Token::clone_code).collect();
    let values: Vec<_> = result
        .tokens
        .iter()
        .filter(|t| t.literal())
        .map(|t| t.text)
        .collect();

    assert!(classes[..9].iter().all(|&class| class > 2));
    assert_ne!(classes[0], classes[1]);
    assert_eq!(values, ["true", "false", "nil", "0x4p+2"]);
}

#[test]
fn control_directives_are_opaque_but_macros_stay_in_code() {
    let source = "#if DEBUG\n#elseif X\n#else\n#endif\n#sourceLocation()\n#warning(\"{\")\n#error(\"}\")\n#available(iOS 17, *) #ifElse ###";

    let result = lex(source);
    let directives: Vec<_> = result
        .tokens
        .iter()
        .filter(|t| t.directive)
        .map(|t| t.text)
        .collect();
    let code: Vec<_> = result
        .tokens
        .iter()
        .filter(|t| !t.directive)
        .map(|t| t.text)
        .collect();

    assert_eq!(
        directives,
        [
            "#if DEBUG",
            "#elseif X",
            "#else",
            "#endif",
            "#sourceLocation()",
            "#warning(\"{\")",
            "#error(\"}\")"
        ]
    );
    assert_eq!(
        code,
        [
            "#available",
            "(",
            "iOS",
            "17",
            ",",
            "*",
            ")",
            "#ifElse",
            "###"
        ]
    );
}
