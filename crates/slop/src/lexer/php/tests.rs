use super::*;

#[test]
fn php_tag_boundaries_exclude_markup_and_end_line_comments_at_close_tags() {
    let source = "<?phpx skip ?><?=1 // end ?>markup<?PhP\n# stop ?><?php";

    let result = lex(source);
    let tokens: Vec<_> = result.tokens.iter().map(|token| token.text).collect();
    let comments: Vec<_> = result
        .comments
        .iter()
        .map(|comment| (comment.text, comment.line))
        .collect();

    assert_eq!(tokens, ["1"]);
    assert_eq!(result.clone_cuts, [1, 1]);
    assert_eq!(comments, [("// end ", 1), ("# stop ", 2)]);
    assert!(!result.incomplete);
}

#[test]
fn clone_cuts_mark_only_transitions_between_actual_php_token_runs() {
    let source = "<?php run(); ?> <?opaque ?> <?php finish(); ?>";

    let result = lex(source);

    assert_eq!(result.clone_cuts, [4]);
}

#[test]
fn php_tags_attributes_and_literals_are_lexed_independently() {
    let source = r#"<!-- // @phpstan-ignore -->
<?php
#[Attribute('if')]
/** @param string $email */
function address(string $email = "a\"b@example.org") {
    $other = "Email: {$record["if"]} @example.org";
    $doc = <<<"BODY"
        if (false) { @never(); }
        BODY;
    $plain = <<<'TEXT'
        /** a non-comment */
        TEXT;
    # True line comment
    return $email?->value ?? $plain;
} // end ?> <!-- # external HTML -->
<?= '>' ?>
"#;
    let result = lex(source);
    assert!(!result.incomplete);
    assert_eq!(
        result
            .comments
            .iter()
            .map(|c| (c.line, c.doc))
            .collect::<Vec<_>>(),
        [(4, true), (13, false), (15, false)]
    );
    let tokens = result
        .tokens
        .iter()
        .map(|token| token.text)
        .collect::<Vec<_>>();
    assert!(tokens.contains(&"#"), "{tokens:?}");
    assert!(tokens.contains(&"["), "{tokens:?}");
    assert!(tokens.contains(&"?->"), "{tokens:?}");
    assert!(tokens.contains(&"??"), "{tokens:?}");
    assert!(tokens.contains(&"$email"), "{tokens:?}");
    assert!(tokens.contains(&"'>'"), "{tokens:?}");
    assert!(!tokens.contains(&"@"));
    assert!(!tokens.contains(&"if"));
    assert_eq!(
        result
            .tokens
            .iter()
            .filter(|t| t.literal() && t.text.starts_with("<<<"))
            .count(),
        2
    );
}

macro_rules! non_php_tag_cases {
    ($(($name:ident, $source:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let result = lex($source);
            assert!(result.tokens.is_empty(), "{}: {:?}", $source, result.tokens);
            assert!(!result.incomplete, "{}", $source);
        }
    )*};
}

non_php_tag_cases!(
    (
        xml_processing_instruction_is_not_lexed_as_php,
        "<?xml version=\"1.0\"?>\n<root />"
    ),
    (
        php_prefixed_tag_without_whitespace_is_not_lexed_as_php,
        "<?phpfoo echo 1; ?>"
    ),
);

macro_rules! unclosed_php_cases {
    ($(($name:ident, $source:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let result = lex($source);

            assert!(result.incomplete, "{}", $source);
        }
    )*};
}

unclosed_php_cases!(
    (
        unclosed_php_block_comment_marks_incomplete,
        "<?php /* unclosed comment"
    ),
    (
        unclosed_php_string_literal_marks_incomplete,
        "<?php $s = \"unclosed string"
    ),
    (
        unclosed_php_heredoc_marks_incomplete,
        "<?php $s = <<<EOF\nunclosed body"
    ),
);

macro_rules! quoted_php_cases {
    ($(($name:ident, $input:expr, $expected:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let delimiter = $input.as_bytes()[0];

            let actual = quoted($input, delimiter);

            assert_eq!(actual, ($expected.len(), true), "{}", $input);
        }
    )*};
}

quoted_php_cases!(
    (
        quoted_preserves_lone_open_brace_inside_string,
        "\"prefix { suffix\" + 1",
        "\"prefix { suffix\""
    ),
    (
        quoted_preserves_dollar_variable_inside_string,
        "\" $a\" + 1",
        "\" $a\""
    ),
    (
        quoted_preserves_non_dollar_brace_inside_string,
        "\"a{b\" + 1",
        "\"a{b\""
    ),
    (
        quoted_preserves_non_braced_dollar_inside_string,
        "\"a$b\" + 1",
        "\"a$b\""
    ),
    (
        quoted_handles_dollar_brace_with_inner_double_quotes,
        "\"${arr[\"if\"]}\" + 1",
        "\"${arr[\"if\"]}\""
    ),
    (
        quoted_handles_nested_braces_inside_interpolation,
        "\"{$a[{1}][\"if\"]}\" + 1",
        "\"{$a[{1}][\"if\"]}\""
    ),
    (
        quoted_handles_closing_brace_in_double_quoted_key,
        "\"{$record[\"}\"]}\" + 1",
        "\"{$record[\"}\"]}\""
    ),
    (
        quoted_handles_closing_brace_in_single_quoted_key,
        "\"{$record['}']}\";",
        "\"{$record['}']}\""
    ),
    (
        quoted_handles_backtick_interpolation_with_inner_backticks,
        "`{$record[`}`]}`;",
        "`{$record[`}`]}`"
    ),
);

#[test]
fn heredoc_validates_labels_and_returns_exact_closing_offset() {
    assert_eq!(heredoc("<<<123\n123\n"), None);
    assert_eq!(heredoc("<<<A-B\nA-B\n"), None);

    let closed = "<<<\"BODY\"\n    hello\n    BODY;\n$after = 1;";
    let expected_len = "<<<\"BODY\"\n    hello\n    BODY".len();
    assert_eq!(heredoc(closed), Some((expected_len, true)));

    let unclosed = "<<<EOF\nhello";
    assert_eq!(heredoc(unclosed), Some((unclosed.len(), false)));
}

#[test]
fn php_keyword_table_is_strictly_sorted() {
    assert!(KEYWORDS.windows(2).all(|pair| pair[0] < pair[1]));
}

macro_rules! php_word_class_cases {
    ($(($name:ident, $word:expr, $is_ident:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let actual = word_class($word);

            assert_eq!(actual == TokenClass::IDENT, $is_ident);
        }
    )*};
}

php_word_class_cases!(
    (php_include_once_is_fixed_keyword, "include_once", false),
    (php_require_once_is_fixed_keyword, "require_once", false),
    (php_isset_is_fixed_keyword, "isset", false),
    (php_unset_is_fixed_keyword, "unset", false),
    (php_endfor_is_fixed_keyword, "endfor", false),
    (php_variable_include_once_is_ident, "$include_once", true),
    (php_helper_once_is_ident, "helper_once", true),
);
