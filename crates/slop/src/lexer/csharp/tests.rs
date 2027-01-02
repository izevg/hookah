use super::lex;
use crate::lexer::{Lexed, Token};

fn texts<'a>(lexed: &Lexed<'a>) -> Vec<&'a str> {
    lexed.tokens.iter().map(|t| t.text).collect()
}

#[test]
fn alias_and_indexer_colons_inside_holes_remain_code() {
    let source = r#"$"{global::A}" $"{items[ok ? 0 : 1]}""#;

    let result = lex(source);
    let values = texts(&result);

    assert_eq!(
        values,
        [
            "$\"", "{", "global", "::", "A", "}", "\"", "$\"", "{", "items", "[", "ok", "?", "0",
            ":", "1", "]", "}", "\""
        ]
    );
    assert!(!result.incomplete);
}

#[test]
fn regular_verbatim_and_character_literals_protect_escapes_and_delimiters() {
    let source = r#""\"\\\n\u0041" 'a' '\'' '\u0041' @"a""b\
    { // π" @"""quoted""" """raw \""" tail"#;

    let result = lex(source);
    let values = texts(&result);
    let kinds = result.tokens.iter().map(Token::literal).collect::<Vec<_>>();

    assert_eq!(
        values,
        [
            r#""\"\\\n\u0041""#,
            "'a'",
            r"'\''",
            r"'\u0041'",
            "@\"a\"\"b\\\n    { // π\"",
            r#"@"""quoted""""#,
            r#""""raw \""""#,
            "tail"
        ]
    );
    assert_eq!(kinds, [true, true, true, true, true, true, true, false]);
    assert_eq!(result.code_lines, [1, 2]);
    assert!(result.comments.is_empty());
    assert!(!result.incomplete);
}

#[test]
fn regular_interpolation_splits_only_unescaped_holes_and_keeps_format_text_literal() {
    let source = r#"$"{{literal}} {{{amount,6:0.00;#}}}{other} \"end\"";"#;

    let result = lex(source);
    let values = texts(&result);
    let literals = result
        .tokens
        .iter()
        .filter(|t| t.literal())
        .map(|t| t.text)
        .collect::<Vec<_>>();

    assert_eq!(
        values,
        [
            "$\"{{literal}} {{",
            "{",
            "amount",
            ",",
            "6",
            ":0.00;#",
            "}",
            "}}",
            "{",
            "other",
            "}",
            " \\\"end\\\"\"",
            ";"
        ]
    );
    assert_eq!(
        literals,
        ["$\"{{literal}} {{", "6", ":0.00;#", "}}", " \\\"end\\\"\""]
    );
    assert!(!result.incomplete);
}

#[test]
fn both_verbatim_prefix_orders_allow_quotes_newlines_and_adjacent_holes() {
    let source = "$@\"\"\"x\"\"\n{a}{b}\" @$\"c\"\"d\\\n{e}\"";

    let result = lex(source);
    let values = texts(&result);

    assert_eq!(
        values,
        [
            "$@\"\"\"x\"\"\n",
            "{",
            "a",
            "}",
            "{",
            "b",
            "}",
            "\"",
            "@$\"c\"\"d\\\n",
            "{",
            "e",
            "}",
            "\""
        ]
    );
    assert_eq!(result.code_lines, [1, 2, 3]);
    assert!(!result.incomplete);
}

#[test]
fn nested_strings_and_groups_hide_inner_braces_and_colons() {
    let source = r#"$"{new { Name = $"{items["}"]}" }.Name}{(ok ? global::A : B):yyyy//MM}""#;

    let result = lex(source);
    let values = texts(&result);

    assert_eq!(
        values,
        [
            "$\"",
            "{",
            "new",
            "{",
            "Name",
            "=",
            "$\"",
            "{",
            "items",
            "[",
            "\"}\"",
            "]",
            "}",
            "\"",
            "}",
            ".",
            "Name",
            "}",
            "{",
            "(",
            "ok",
            "?",
            "global",
            "::",
            "A",
            ":",
            "B",
            ")",
            ":yyyy//MM",
            "}",
            "\""
        ]
    );
    assert!(result.comments.is_empty());
    assert!(!result.incomplete);
}

#[test]
fn raw_delimiters_preserve_shorter_quote_runs_and_unmatched_literal_braces() {
    let source = r#"""""
""" { } // not a comment
"""" $$"""{"v": {{{n:000}}}}""" $"""x{v}""" $$$"""{{x}} {{{a}}}""""#;

    let result = lex(source);
    let values = texts(&result);
    let spellings = result
        .tokens
        .iter()
        .filter(|t| !t.literal())
        .map(Token::spelling)
        .collect::<Vec<_>>();

    assert_eq!(
        values,
        [
            "\"\"\"\"\n\"\"\" { } // not a comment\n\"\"\"\"",
            "$$\"\"\"{\"v\": {",
            "{{",
            "n",
            ":000",
            "}}",
            "}}\"\"\"",
            "$\"\"\"x",
            "{",
            "v",
            "}",
            "\"\"\"",
            "$$$\"\"\"{{x}} ",
            "{{{",
            "a",
            "}}}",
            "\"\"\""
        ]
    );
    assert_eq!(spellings, ["${", "n", "}", "${", "v", "}", "${", "a", "}"]);
    assert!(result.comments.is_empty());
    assert!(!result.incomplete);
}

#[test]
fn comments_in_holes_retain_physical_lines_and_doc_flags() {
    let source = "/// <summary>Doc</summary>\r\n$\"{x /* } */ + // }\n y}\"; // end";

    let result = lex(source);
    let comments = result
        .comments
        .iter()
        .map(|c| (c.text, c.doc, c.line))
        .collect::<Vec<_>>();

    assert_eq!(
        comments,
        [
            ("/// <summary>Doc</summary>\r", true, 1),
            ("/* } */", false, 2),
            ("// }", false, 2),
            ("// end", false, 3)
        ]
    );
    assert_eq!(result.code_lines, [2, 3]);
    assert!(!result.incomplete);
}

#[test]
fn escaped_identifiers_remain_renameable_while_keywords_are_fixed() {
    let source = "class @class @if @π if int record when true false null 12.5m name";

    let result = lex(source);
    let identifiers = result
        .tokens
        .iter()
        .filter(|t| t.ident())
        .map(|t| t.text)
        .collect::<Vec<_>>();
    let literals = result
        .tokens
        .iter()
        .filter(|t| t.literal())
        .map(|t| t.text)
        .collect::<Vec<_>>();

    assert_eq!(identifiers, ["@class", "@if", "@π", "name"]);
    assert_eq!(literals, ["true", "false", "null", "12.5m"]);
}

#[test]
fn unfinished_tokens_mark_the_file_incomplete_and_resume_after_regular_newlines() {
    let sources = [
        "\"x\\",
        "'x",
        "/*",
        "@\"a\nb",
        "\"\"\"ab\"\"",
        "$\"{x",
        "$\"{x}",
        "$\"{x:00",
        "$$\"\"\"{{v:0}\"\"\"",
    ];

    let incomplete = sources.map(|s| lex(s).incomplete);
    let recovered = lex("\"missing\nnext");
    let values = texts(&recovered);

    assert_eq!(incomplete, [true; 9]);
    assert!(recovered.incomplete);
    assert_eq!(values, ["\"missing", "next"]);
}

#[test]
fn recursion_limit_reports_partial_evidence_without_empty_tokens() {
    let nested = |n| format!("{}v{}", "$\"{".repeat(n), "}\"".repeat(n));
    let boundary = nested(64);
    let excess = nested(65);

    let full = lex(&boundary);
    let truncated = lex(&excess);
    let nonempty = truncated.tokens.iter().all(|t| !t.text.is_empty());

    assert!(!full.incomplete);
    assert!(truncated.incomplete);
    assert!(nonempty);
}
