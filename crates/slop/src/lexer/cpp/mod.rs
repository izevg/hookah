//! Native lexical scanner for C and C++ sources and headers.
//!
//! Handles line splicing (`\` + newline), `//` and non-nested `/* ... */` comments, preprocessor
//! directives, raw/prefixed string literals, C++14 digit separators, and C/C++ operators while
//! preserving physical 1-based line numbers.

mod directives;
mod literals;

use super::{Language, Lexed, Scanner, TokenClass, symbol_class, word_class, word_len};

pub(super) fn lex(source: &str) -> Lexed<'_> {
    let mut scanner = Scanner::new(source);
    let mut at_line_start = true;

    while let Some(byte) = scanner.first() {
        let input = scanner.rest();
        if byte == b'\n' {
            scanner.advance(1);
            at_line_start = true;
        } else if matches!(byte, b' ' | b'\t' | b'\r' | 0x0b | 0x0c) {
            scanner.advance(1);
        } else if let Some(splice) = line_splice_len(input) {
            scanner.advance(splice);
        } else if let Some((end, closed, doc)) = comment(input) {
            scanner.lexed.incomplete |= !closed;
            scanner.comment(end, doc);
        } else if byte == b'#' && at_line_start {
            directives::scan_directive(&mut scanner);
            at_line_start = true;
        } else {
            scan_code_token(&mut scanner, input, byte);
            at_line_start = false;
        }
        debug_assert!(scanner.rest().len() < input.len());
    }
    scanner.finish()
}

fn scan_code_token(scanner: &mut Scanner<'_>, input: &str, byte: u8) {
    if let Some((end, closed)) = literals::scan_literal(input) {
        scanner.lexed.incomplete |= !closed;
        scanner.token(end, TokenClass::LITERAL);
    } else if byte.is_ascii_digit()
        || (byte == b'.' && input.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
    {
        scanner.token(literals::number_len(input), TokenClass::LITERAL);
    } else if let n @ 1.. = word_len(input) {
        scanner.token(n, word_class(Language::Cpp, &input[..n]));
    } else {
        let text = cpp_symbol(input);
        scanner.token(text.len(), symbol_class(text));
    }
}

pub(super) fn line_splice_len(input: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'\\') {
        return None;
    }
    match bytes.get(1) {
        Some(b'\n') => Some(2),
        Some(b'\r') if bytes.get(2) == Some(&b'\n') => Some(3),
        _ => None,
    }
}

pub(super) fn comment(input: &str) -> Option<(usize, bool, bool)> {
    if input.starts_with("//") {
        let end = line_comment_end(input);
        let doc =
            input.starts_with("//!") || (input.starts_with("///") && !input.starts_with("////"));
        Some((end, true, doc))
    } else if input.starts_with("/*") {
        let (end, closed) = block_comment_end(input);
        let doc =
            (input.starts_with("/**") && !input.starts_with("/***")) || input.starts_with("/*!");
        Some((end, closed, doc))
    } else {
        None
    }
}

fn line_comment_end(input: &str) -> usize {
    let bytes = input.as_bytes();
    let mut i = 2;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let before_nl = if i > 0 && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            if before_nl > 0 && bytes[before_nl - 1] == b'\\' {
                i += 1;
                continue;
            }
            return before_nl;
        }
        i += 1;
    }
    bytes.len()
}

fn block_comment_end(input: &str) -> (usize, bool) {
    let bytes = input.as_bytes();
    let mut i = 2;
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return (i + 2, true);
        }
        i += 1;
    }
    (bytes.len(), false)
}

const MULTI_CHAR_OPERATORS: &[&str] = &[
    "::", "->*", "->", "<=>", "<<=", ">>=", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "++",
    "--", "...", ".*", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "##",
];

pub(super) fn cpp_symbol(input: &str) -> &str {
    MULTI_CHAR_OPERATORS
        .iter()
        .copied()
        .find(|op| input.starts_with(op))
        .unwrap_or_else(|| &input[..input.chars().next().map_or(0, char::len_utf8)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_pairs<'a>(lexed: &Lexed<'a>) -> Vec<(&'a str, bool)> {
        lexed.tokens.iter().map(|t| (t.text, t.literal())).collect()
    }

    #[test]
    fn raw_string_with_delimiter_ignores_comment_markers() {
        let source = r#"const char* s = R"tag(// not a comment /* also not */)tag"; // real"#;

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(lexed.comments.len(), 1);
        assert_eq!(lexed.comments[0].text, "// real");
        assert!(lexed.comments[0].trailing);
        assert_eq!(
            token_pairs(&lexed),
            [
                ("const", false),
                ("char", false),
                ("*", false),
                ("s", false),
                ("=", false),
                (r#"R"tag(// not a comment /* also not */)tag""#, true),
                (";", false),
            ]
        );
    }

    #[test]
    fn prefixed_raw_and_quoted_strings_stay_single_literals() {
        let source = r#"auto a = u8R"(line1\nline2)"; auto b = L"wide"; auto c = U'x';"#;

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        let literals: Vec<&str> = lexed
            .tokens
            .iter()
            .filter(|t| t.literal())
            .map(|t| t.text)
            .collect();
        assert_eq!(literals, [r#"u8R"(line1\nline2)""#, r#"L"wide""#, "U'x'"]);
    }

    #[test]
    fn digit_separators_distinguish_numbers_from_char_literals() {
        let source = "auto n = 1'000'000; auto h = 0xFF'FF; char c = 'a';";

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        let literals: Vec<&str> = lexed
            .tokens
            .iter()
            .filter(|t| t.literal())
            .map(|t| t.text)
            .collect();
        assert_eq!(literals, ["1'000'000", "0xFF'FF", "'a'"]);
    }

    #[test]
    fn multiline_define_with_backslash_preserves_line_numbers_and_sloc() {
        let source = concat!(
            "#include <vector>\n",
            "#define ADD(a, b) \\\n",
            "  ((a) + (b)) // sum\n",
            "int x = ADD(1, 2);\n",
        );

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(lexed.sloc(), 4);
        assert_eq!(lexed.code_lines, [1, 2, 3, 4]);
        assert_eq!(lexed.comments.len(), 1);
        assert_eq!(lexed.comments[0].line, 3);
        assert_eq!(lexed.comments[0].text, "// sum");
        assert!(lexed.comments[0].trailing);
        assert_eq!(
            lexed.tokens.last().map(|t| (t.text, t.line)),
            Some((";", 4))
        );
    }

    #[test]
    fn line_spliced_line_comment_spans_both_physical_lines() {
        let source = "// first \\\nstill comment\nint after = 1;\n";

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(lexed.comments.len(), 1);
        assert_eq!(lexed.comments[0].line, 1);
        assert_eq!(lexed.comments[0].end_line, 2);
        assert_eq!(lexed.comment_lines, 2);
        assert_eq!(lexed.code_lines, [3]);
        assert_eq!(lexed.tokens[0].text, "int");
        assert_eq!(lexed.tokens[0].line, 3);
    }

    #[test]
    fn crlf_line_spliced_comment_preserves_line_numbers() {
        let source = "// first \\\r\nstill comment\r\nint after = 1;\r\n";

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(lexed.comments.len(), 1);
        assert_eq!(lexed.comments[0].line, 1);
        assert_eq!(lexed.comments[0].end_line, 2);
        assert_eq!(lexed.tokens[0].line, 3);
    }

    #[test]
    fn block_comments_are_non_nested_and_mark_doc_forms() {
        let source = "/** doc */ /* outer /* inner */ int x = 1; /*! doc2 */";

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(lexed.comments.len(), 3);
        assert!(lexed.comments[0].doc);
        assert!(!lexed.comments[1].doc);
        assert_eq!(lexed.comments[1].text, "/* outer /* inner */");
        assert!(lexed.comments[2].doc);
        assert_eq!(
            token_pairs(&lexed),
            [
                ("int", false),
                ("x", false),
                ("=", false),
                ("1", true),
                (";", false)
            ]
        );
    }

    #[test]
    fn unterminated_raw_string_and_block_comment_set_incomplete() {
        let raw = lex(r#"auto s = R"tag(unclosed"#);
        let block = lex("/* unclosed");

        assert!(raw.incomplete);
        assert!(block.incomplete);
    }

    #[test]
    fn cpp_operators_match_longest_forms() {
        let source = "a::b->*c->d <=> e <<= f >>= g << h >> i <= j >= k == l != m && n || o++ -- ... += -= *= /= %= &= |= ^=";

        let lexed = lex(source);
        let ops: Vec<&str> = lexed
            .tokens
            .iter()
            .filter(|t| !t.ident() && !t.literal())
            .map(|t| t.text)
            .collect();

        assert_eq!(
            ops,
            [
                "::", "->*", "->", "<=>", "<<=", ">>=", "<<", ">>", "<=", ">=", "==", "!=", "&&",
                "||", "++", "--", "...", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
            ]
        );
    }

    #[test]
    fn cpp_keywords_and_nullptr_classify_accurately() {
        let source = "constexpr auto* p = nullptr; int* q = NULL; foo = bar;";

        let lexed = lex(source);
        let classified: Vec<(&str, bool, bool)> = lexed
            .tokens
            .iter()
            .map(|t| (t.text, t.ident(), t.literal()))
            .collect();

        assert_eq!(
            classified,
            [
                ("constexpr", false, false),
                ("auto", false, false),
                ("*", false, false),
                ("p", true, false),
                ("=", false, false),
                ("nullptr", false, true),
                (";", false, false),
                ("int", false, false),
                ("*", false, false),
                ("q", true, false),
                ("=", false, false),
                ("NULL", false, true),
                (";", false, false),
                ("foo", true, false),
                ("=", false, false),
                ("bar", true, false),
                (";", false, false),
            ]
        );
    }

    #[test]
    fn multiline_raw_string_and_spliced_string_preserve_line_numbers() {
        let source = "auto a = R\"(line1\nline2)\";\nauto b = \"part1 \\\npart2\";\nint end = 1;";

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(lexed.code_lines, [1, 2, 3, 4, 5]);
        assert_eq!(
            lexed.tokens.last().map(|t| (t.text, t.line)),
            Some((";", 5))
        );
    }

    #[test]
    fn block_comment_before_hash_still_scans_preprocessor_directive() {
        let source = "/* guard */ #include <sys/stat.h>\nint ok = .5f;";

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(lexed.comments.len(), 1);
        assert!(
            lexed
                .tokens
                .iter()
                .any(|t| t.literal() && t.text == "<sys/stat.h>")
        );
        assert!(lexed.tokens.iter().any(|t| t.literal() && t.text == ".5f"));
    }
}
