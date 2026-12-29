use super::{Lexed, Scanner, TokenClass, number_len, symbol, symbol_class};

pub(super) fn lex(source: &str) -> Lexed<'_> {
    let mut scanner = Scanner::new(source);
    let mut php = false;
    while let Some(first) = scanner.first() {
        let start = scanner.at;
        let text = scanner.rest();
        if !php {
            let Some(open) = text.find("<?") else { break };
            let tag = &text[open..];
            let width = if tag.starts_with("<?=") {
                3
            } else if tag
                .get(..5)
                .is_some_and(|start| start.eq_ignore_ascii_case("<?php"))
                && tag.as_bytes().get(5).is_none_or(u8::is_ascii_whitespace)
            {
                5
            } else {
                0
            };
            php = width != 0;
            if php && !scanner.lexed.tokens.is_empty() {
                scanner.lexed.clone_cuts.push(scanner.lexed.tokens.len());
            }
            scanner.advance(open + width.max(2));
        } else if text.starts_with("?>") {
            scanner.advance(2);
            php = false;
        } else if first.is_ascii_whitespace() {
            scanner.advance(1);
        } else if text.starts_with("//") || (first == b'#' && !text.starts_with("#[")) {
            let line_end = text.find(['\n', '\r']).unwrap_or(text.len());
            let end = text[..line_end].find("?>").unwrap_or(line_end);
            scanner.comment(end, false);
        } else if let Some(body) = text.strip_prefix("/*") {
            let end = body.find("*/").map(|at| at + 4);
            scanner.lexed.incomplete |= end.is_none();
            scanner.comment(end.unwrap_or(text.len()), text.starts_with("/**"));
        } else if matches!(first, b'\'' | b'"' | b'\x60') {
            let (len, closed) = quoted(text, first);
            scanner.lexed.incomplete |= !closed;
            scanner.token(len, TokenClass::LITERAL);
        } else if text.starts_with("<<<") {
            if let Some((len, closed)) = heredoc(text) {
                scanner.lexed.incomplete |= !closed;
                scanner.token(len, TokenClass::LITERAL);
            } else {
                scanner.token(1, symbol_class("<"));
            }
        } else if first.is_ascii_digit() {
            scanner.token(number_len(text), TokenClass::LITERAL);
        } else if first == b'$' || label_byte(first) {
            let end = text
                .as_bytes()
                .iter()
                .enumerate()
                .skip(1)
                .find(|&(_, &b)| !label_byte(b))
                .map_or(text.len(), |(at, _)| at);
            scanner.token(end, word_class(&text[..end]));
        } else {
            let op = ["?->", "<=>"]
                .into_iter()
                .find(|op| text.starts_with(op))
                .unwrap_or_else(|| symbol(text));
            scanner.token(op.len(), symbol_class(op));
        }
        debug_assert!(scanner.at > start);
    }
    scanner.finish()
}

const KEYWORDS: &[&str] = &[
    "__halt_compiler",
    "abstract",
    "and",
    "array",
    "as",
    "break",
    "callable",
    "case",
    "catch",
    "class",
    "clone",
    "const",
    "continue",
    "declare",
    "default",
    "die",
    "do",
    "echo",
    "else",
    "elseif",
    "empty",
    "enddeclare",
    "endfor",
    "endforeach",
    "endif",
    "endswitch",
    "endwhile",
    "enum",
    "eval",
    "exit",
    "extends",
    "final",
    "finally",
    "fn",
    "for",
    "foreach",
    "from",
    "function",
    "global",
    "goto",
    "if",
    "implements",
    "include",
    "include_once",
    "instanceof",
    "insteadof",
    "interface",
    "isset",
    "list",
    "match",
    "namespace",
    "new",
    "or",
    "print",
    "private",
    "protected",
    "public",
    "readonly",
    "require",
    "require_once",
    "return",
    "static",
    "switch",
    "throw",
    "trait",
    "try",
    "unset",
    "use",
    "var",
    "while",
    "xor",
    "yield",
];

fn word_class(word: &str) -> TokenClass {
    let normalized = word.to_ascii_lowercase();
    if matches!(normalized.as_str(), "true" | "false" | "null") {
        TokenClass::LITERAL
    } else {
        KEYWORDS
            .binary_search(&normalized.as_str())
            .map_or(TokenClass::IDENT, TokenClass::keyword)
    }
}

// Braced interpolation can contain another quoted string using the outer delimiter.
fn quoted(text: &str, delimiter: u8) -> (usize, bool) {
    #[derive(Clone, Copy)]
    enum Frame {
        String(u8),
        Interpolation,
    }
    let mut frames = vec![Frame::String(delimiter)];
    let mut bytes = text
        .as_bytes()
        .iter()
        .copied()
        .enumerate()
        .skip(1)
        .peekable();
    while let Some((index, byte)) = bytes.next() {
        match frames.last().copied() {
            Some(Frame::String(_)) if byte == b'\\' => {
                bytes.next();
            }
            Some(Frame::String(quote)) if byte == quote => {
                frames.pop();
                if frames.is_empty() {
                    return (index + 1, true);
                }
            }
            Some(Frame::String(b'"' | b'`'))
                if byte == b'{' && bytes.peek().is_some_and(|&(_, b)| b == b'$') =>
            {
                frames.push(Frame::Interpolation);
            }
            Some(Frame::String(b'"' | b'`'))
                if byte == b'$' && bytes.next_if(|&(_, b)| b == b'{').is_some() =>
            {
                frames.push(Frame::Interpolation);
            }
            Some(Frame::Interpolation) => match byte {
                b'{' => frames.push(Frame::Interpolation),
                b'}' => {
                    frames.pop();
                }
                b'\'' | b'"' | b'`' => frames.push(Frame::String(byte)),
                _ => {}
            },
            _ => {}
        }
    }
    (text.len(), false)
}

fn heredoc(text: &str) -> Option<(usize, bool)> {
    let (header, body) = text[3..].split_once('\n')?;
    let header = header
        .trim_start_matches([' ', '\t'])
        .trim_end_matches('\r');
    let label = header
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| header.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .unwrap_or(header);
    let first = *label.as_bytes().first()?;
    if first.is_ascii_digit() || !label.bytes().all(label_byte) {
        return None;
    }
    let mut offset = text.len() - body.len();
    for line in body.split_inclusive('\n') {
        let unindented = line.trim_start_matches([' ', '\t']);
        if let Some(tail) = unindented.strip_prefix(label)
            && tail.as_bytes().first().is_none_or(|&b| !label_byte(b))
        {
            return Some((offset + line.len() - tail.len(), true));
        }
        offset += line.len();
    }
    Some((text.len(), false))
}

fn label_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for expected in ["#", "[", "?->", "??", "$email", "'>'"] {
            assert!(tokens.contains(&expected), "{tokens:?}");
        }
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

    #[test]
    fn non_php_tags_are_not_lexed_as_php() {
        for source in ["<?xml version=\"1.0\"?>\n<root />", "<?phpfoo echo 1; ?>"] {
            let result = lex(source);
            assert!(result.tokens.is_empty(), "{source}: {:?}", result.tokens);
            assert!(!result.incomplete, "{source}");
        }
    }

    #[test]
    fn unclosed_comments_strings_and_heredocs_mark_lexed_incomplete() {
        for source in [
            "<?php /* unclosed comment",
            "<?php $s = \"unclosed string",
            "<?php $s = <<<EOF\nunclosed body",
        ] {
            assert!(lex(source).incomplete, "{source}");
        }
    }

    #[test]
    fn quoted_handles_dollar_brace_nested_braces_and_inner_quotes() {
        for (input, expected) in [
            ("\"prefix { suffix\" + 1", "\"prefix { suffix\""),
            ("\" $a\" + 1", "\" $a\""),
            ("\"a{b\" + 1", "\"a{b\""),
            ("\"a$b\" + 1", "\"a$b\""),
            ("\"${arr[\"if\"]}\" + 1", "\"${arr[\"if\"]}\""),
            ("\"{$a[{1}][\"if\"]}\" + 1", "\"{$a[{1}][\"if\"]}\""),
            ("\"{$record[\"}\"]}\" + 1", "\"{$record[\"}\"]}\""),
            ("\"{$record['}']}\";", "\"{$record['}']}\""),
            ("`{$record[`}`]}`;", "`{$record[`}`]}`"),
        ] {
            let delimiter = input.as_bytes()[0];
            assert_eq!(quoted(input, delimiter), (expected.len(), true), "{input}");
        }
    }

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
                assert_eq!(word_class($word) == TokenClass::IDENT, $is_ident);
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
}
