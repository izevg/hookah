//! Native lexical scanner for C and C++ sources and headers.
//!
//! Handles line splicing (`\` + newline), `//` and non-nested `/* ... */` comments, preprocessor
//! directives, raw/prefixed string literals, C++14 digit separators, and C/C++ operators while
//! preserving physical 1-based line numbers.

mod directives;
mod literals;

use std::borrow::Cow;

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
        } else if at_line_start && let Some(intro_len) = directive_introducer_len(input) {
            directives::scan_directive(&mut scanner, intro_len);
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
    } else if let Some((physical_len, logical)) = scan_spliced_word(input) {
        let class = word_class(Language::Cpp, &logical);
        let owned = match logical {
            Cow::Owned(s) => Some(s),
            Cow::Borrowed(_) => None,
        };
        scanner.token_with_logical(physical_len, class, owned, false);
    } else {
        let (physical_len, logical) = scan_cpp_symbol(input);
        let class = symbol_class(&logical);
        let owned = match logical {
            Cow::Owned(s) => Some(s),
            Cow::Borrowed(_) => None,
        };
        scanner.token_with_logical(physical_len, class, owned, false);
    }
}

pub(super) fn directive_introducer_len(input: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    match bytes.first() {
        Some(b'#') => Some(1),
        Some(b'%') => {
            let next = skip_splices_bytes(bytes, 1);
            (bytes.get(next) == Some(&b':')).then_some(next + 1)
        }
        _ => None,
    }
}

pub(super) fn scan_spliced_word(input: &str) -> Option<(usize, Cow<'_, str>)> {
    let first_len = word_len(input);
    if first_len == 0 {
        return None;
    }
    let bytes = input.as_bytes();
    let mut end = first_len;
    let mut logical = String::new();
    let mut spliced = false;
    loop {
        let after = skip_splices_bytes(bytes, end);
        if after <= end {
            break;
        }
        let next_len = word_continue_len(&input[after..]);
        if next_len == 0 {
            break;
        }
        if !spliced {
            logical.push_str(&input[..end]);
            spliced = true;
        }
        logical.push_str(&input[after..after + next_len]);
        end = after + next_len;
    }
    if spliced {
        Some((end, Cow::Owned(logical)))
    } else {
        Some((end, Cow::Borrowed(&input[..end])))
    }
}

fn word_continue_len(input: &str) -> usize {
    input
        .char_indices()
        .find(|&(_, ch)| !(ch.is_alphanumeric() || ch == '_'))
        .map_or(input.len(), |(i, _)| i)
}

pub(crate) fn is_cpp_splice_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | 0x0b | 0x0c)
}

pub(crate) fn unsplice_cpp(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        if let Some(splice) = line_splice_len(tail) {
            rest = &tail[splice..];
        } else {
            out.push('\\');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

pub(super) fn line_splice_len(input: &str) -> Option<usize> {
    let tail = line_splice_tail(input.as_bytes())?;
    Some(input.len() - tail.len())
}

fn line_splice_tail(bytes: &[u8]) -> Option<&[u8]> {
    let after_slash = bytes.strip_prefix(b"\\")?;
    let offset = after_slash
        .iter()
        .position(|&byte| !is_cpp_splice_ws(byte))?;
    let newline = &after_slash[offset..];
    newline
        .strip_prefix(b"\n")
        .or_else(|| newline.strip_prefix(b"\r\n"))
}

fn skip_splices(mut bytes: &[u8]) -> &[u8] {
    while let Some(tail) = line_splice_tail(bytes).filter(|tail| tail.len() < bytes.len()) {
        bytes = tail;
    }
    bytes
}

pub(super) fn skip_splices_bytes(bytes: &[u8], at: usize) -> usize {
    bytes.len() - skip_splices(&bytes[at..]).len()
}

fn logical_byte_indices(bytes: &[u8], start: usize) -> impl Iterator<Item = (usize, u8)> {
    let mut remaining = &bytes[start..];
    std::iter::from_fn(move || {
        let after_splices = skip_splices(remaining);
        let (&byte, tail) = after_splices.split_first()?;
        remaining = tail;
        Some((bytes.len() - after_splices.len(), byte))
    })
}

pub(super) fn comment(input: &str) -> Option<(usize, bool, bool)> {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'/') {
        return None;
    }
    let second = skip_splices_bytes(bytes, 1);
    match bytes.get(second) {
        Some(b'/') => {
            let third = skip_splices_bytes(bytes, second + 1);
            let doc = bytes.get(third) == Some(&b'!')
                || (bytes.get(third) == Some(&b'/')
                    && bytes.get(skip_splices_bytes(bytes, third + 1)) != Some(&b'/'));
            let end = line_comment_end_from(bytes, third);
            Some((end, true, doc))
        }
        Some(b'*') => {
            let third = skip_splices_bytes(bytes, second + 1);
            let doc = bytes.get(third) == Some(&b'!')
                || (bytes.get(third) == Some(&b'*')
                    && bytes.get(skip_splices_bytes(bytes, third + 1)) != Some(&b'*'));
            let (end, closed) = block_comment_end_from(bytes, second + 1);
            (end > second).then_some((end, closed, doc))
        }
        _ => None,
    }
}

fn line_comment_end_from(bytes: &[u8], start: usize) -> usize {
    logical_byte_indices(bytes, start)
        .find(|&(_, byte)| byte == b'\n')
        .map_or(bytes.len(), |(i, _)| {
            bytes[..i].strip_suffix(b"\r").unwrap_or(&bytes[..i]).len()
        })
}

fn block_comment_end_from(bytes: &[u8], start: usize) -> (usize, bool) {
    for (i, byte) in logical_byte_indices(bytes, start) {
        if byte == b'*' {
            let next = skip_splices_bytes(bytes, i + 1);
            if bytes.get(next) == Some(&b'/') {
                return (next + 1, true);
            }
        }
    }
    (bytes.len(), false)
}

const MULTI_CHAR_OPERATORS: &[&str] = &[
    "::", "->*", "->", "<=>", "<<=", ">>=", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "++",
    "--", "...", ".*", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "##",
];

pub(super) fn scan_cpp_symbol(input: &str) -> (usize, Cow<'_, str>) {
    let bytes = input.as_bytes();
    let Some(&first) = bytes.first() else {
        return (0, Cow::Borrowed(""));
    };
    if !first.is_ascii() {
        let len = input.chars().next().map_or(0, char::len_utf8);
        return (len, Cow::Borrowed(&input[..len]));
    }
    let mut logical = [0u8; 4];
    let mut ends = [0usize; 4];
    let mut count = 0usize;
    let mut pos = 0usize;
    while count < 4 && pos < bytes.len() {
        let b = bytes[pos];
        if !b.is_ascii() {
            break;
        }
        logical[count] = b;
        pos += 1;
        ends[count] = pos;
        count += 1;
        pos = skip_splices_bytes(bytes, pos);
    }
    let logical_str = std::str::from_utf8(&logical[..count]).unwrap_or("");
    if let Some(op) = MULTI_CHAR_OPERATORS
        .iter()
        .copied()
        .find(|op| logical_str.starts_with(op))
    {
        let phys_len = ends[op.len() - 1];
        let spelling = if phys_len == op.len() {
            Cow::Borrowed(&input[..phys_len])
        } else {
            Cow::Owned(op.to_owned())
        };
        return (phys_len, spelling);
    }
    if let Some(normalized) = digraph_delimiter(logical_str) {
        return (ends[1], Cow::Owned(normalized.to_owned()));
    }
    (1, Cow::Borrowed(&input[..1]))
}

fn digraph_delimiter(logical: &str) -> Option<&'static str> {
    if logical.starts_with("<%") {
        Some("{")
    } else if logical.starts_with("%>") {
        Some("}")
    } else if logical.starts_with(":>") {
        Some("]")
    } else if logical.starts_with("<:")
        && !(logical.starts_with("<::") && !matches!(logical.as_bytes().get(3), Some(b':' | b'>')))
    {
        Some("[")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpp_array_digraphs_have_bracket_spellings() {
        let lexed = lex("a<:12:>");
        let spellings: Vec<_> = lexed.tokens.iter().map(|token| token.spelling()).collect();

        assert_eq!(spellings, ["a", "[", "12", "]"]);
    }

    #[test]
    fn cpp_spliced_comments_preserve_documentation_kind_and_physical_end() {
        let line = "/\\\n// doc\r\nint a;";
        let block = "/\\\n*\\\n* doc *\\\n/int b;";
        let regular = "//// regular\nint c;";
        let unclosed = "/*/";

        let outcomes = [line, block, regular, unclosed].map(comment);

        assert_eq!(
            outcomes,
            [
                line.find("\r\n").map(|end| (end, true, true)),
                block.find("int").map(|end| (end, true, true)),
                regular.find('\n').map(|end| (end, true, false)),
                Some((unclosed.len(), false, false)),
            ]
        );
    }

    #[test]
    fn cpp_splice_removal_preserves_unicode_and_normal_backslashes() {
        let source = "α\\q\\ \t\r\nβ\\\nγ\\\rδ";

        let logical = unsplice_cpp(source);

        assert_eq!(logical, "α\\qβγ\\\rδ");
    }

    #[test]
    fn cpp_spliced_directive_digraph_has_hash_spelling_and_full_range() {
        let lexed = lex("%\\\n: include <some\\\n/path.h>\nint n;");
        let spellings: Vec<_> = lexed.tokens.iter().map(|t| t.spelling()).collect();

        assert!(!lexed.incomplete);
        assert_eq!(
            lexed.directive_ranges,
            std::iter::once(0..3).collect::<Vec<_>>()
        );
        assert_eq!(
            spellings,
            ["#", "include", "<some\\\n/path.h>", "int", "n", ";"]
        );
    }

    #[test]
    fn cpp_unclosed_angle_header_ends_at_newline_or_eof() {
        let sources = ["#include <foo\nint n;", "#include <foo"];

        let outcomes = sources.map(|source| {
            let lexed = lex(source);
            let header = &lexed.tokens[2];
            (header.text, header.end_line, lexed.incomplete)
        });

        assert_eq!(outcomes, [("<foo", 1, true); 2]);
    }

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

    #[test]
    fn lf_line_splice_joins_directive_without_emitting_backslash() {
        let source = "#include \\\n<vector>\n";

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(
            token_pairs(&lexed),
            [("#", false), ("include", false), ("<vector>", true)]
        );
    }

    #[test]
    fn crlf_line_splice_joins_code_without_emitting_backslash() {
        let source = "int \\\r\nx = 1;";

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(
            token_pairs(&lexed),
            [
                ("int", false),
                ("x", false),
                ("=", false),
                ("1", true),
                (";", false),
            ]
        );
    }

    #[test]
    fn backslash_cr_without_lf_is_not_a_line_splice() {
        let source = "a\\\rb";

        let lexed = lex(source);

        assert_eq!(
            token_pairs(&lexed),
            [("a", false), ("\\", false), ("b", false)]
        );
    }

    #[test]
    fn line_comment_doc_classification_distinguishes_bang_triple_and_quad_slashes() {
        let source = "//! bang\n/// triple\n//// banner\n// regular\n";

        let lexed = lex(source);

        let flags: Vec<bool> = lexed.comments.iter().map(|c| c.doc).collect();
        assert_eq!(flags, [true, true, false, false]);
    }

    #[test]
    fn unclosed_block_comment_ending_with_star_marks_incomplete() {
        let lexed = lex("/* unclosed*");

        assert!(lexed.incomplete);
        assert_eq!(lexed.comments.len(), 1);
    }

    #[test]
    fn directive_unclosed_block_comment_marks_incomplete() {
        let lexed = lex("#define X /* unclosed");

        assert!(lexed.incomplete);
    }

    #[test]
    fn directive_quoted_include_and_non_include_less_than_stay_complete() {
        let source = "#include \"local.h\"\n#if a < b\n#error <tag\n";

        let lexed = lex(source);

        assert!(!lexed.incomplete);
        assert_eq!(
            token_pairs(&lexed),
            [
                ("#", false),
                ("include", false),
                ("\"local.h\"", true),
                ("#", false),
                ("if", false),
                ("a", false),
                ("<", false),
                ("b", false),
                ("#", false),
                ("error", false),
                ("<", false),
                ("tag", false),
            ]
        );
    }

    #[test]
    fn directive_unclosed_angle_header_marks_incomplete() {
        let lexed = lex("#include <vector\n");

        assert!(lexed.incomplete);
    }

    #[test]
    fn directive_closed_and_unclosed_string_literals_update_incomplete_flag() {
        let closed = lex("#define MSG \"ok\"\n");
        let unclosed = lex("#define MSG \"unclosed\n");

        assert!(!closed.incomplete);
        assert!(unclosed.incomplete);
    }

    #[test]
    fn directive_numbers_distinguish_leading_dot_float_from_member_dot() {
        let source = "#define A 42\n#define B .5f\n#define C a.b\n";

        let lexed = lex(source);

        assert_eq!(
            token_pairs(&lexed),
            [
                ("#", false),
                ("define", false),
                ("A", false),
                ("42", true),
                ("#", false),
                ("define", false),
                ("B", false),
                (".5f", true),
                ("#", false),
                ("define", false),
                ("C", false),
                ("a", false),
                (".", false),
                ("b", false),
            ]
        );
    }

    #[test]
    fn numeric_literals_handle_eof_exponents_dots_and_adjacent_operators() {
        let eof_num = lex("42");
        let expr = lex("1.5 + 1.5e+2 + 0x1p-3 + 1+2 + 1+a + 1.foo");

        assert_eq!(token_pairs(&eof_num), [("42", true)]);
        assert_eq!(
            token_pairs(&expr),
            [
                ("1.5", true),
                ("+", false),
                ("1.5e+2", true),
                ("+", false),
                ("0x1p-3", true),
                ("+", false),
                ("1", true),
                ("+", false),
                ("2", true),
                ("+", false),
                ("1", true),
                ("+", false),
                ("a", false),
                ("+", false),
                ("1", true),
                (".", false),
                ("foo", false),
            ]
        );
    }

    #[test]
    fn trailing_quote_after_digit_does_not_extend_numeric_literal() {
        let len = literals::number_len("1'+2");

        assert_eq!(len, 1);
    }

    #[test]
    fn raw_string_accepts_sixteen_char_delimiter_and_rejects_seventeen_or_invalid() {
        let max_valid = lex("auto a = R\"1234567890123456(ok)1234567890123456\";");
        let too_long = lex("auto b = R\"12345678901234567(no)12345678901234567\";");
        let bad_char = lex("auto c = R\"bad space(no)bad space\";");
        let no_paren = lex("auto d = R\"abc");

        assert!(!max_valid.incomplete);
        assert_eq!(
            token_pairs(&max_valid),
            [
                ("auto", false),
                ("a", false),
                ("=", false),
                ("R\"1234567890123456(ok)1234567890123456\"", true),
                (";", false),
            ]
        );
        assert!(too_long.incomplete);
        assert!(bad_char.incomplete);
        assert!(no_paren.incomplete);
    }

    #[test]
    fn quoted_string_handles_eof_newline_termination_and_crlf_escape() {
        let at_eof = lex("\"unclosed");
        let newline_cut = lex("\"unclosed\nauto ok = \"yes\";");
        let crlf_escaped = lex("auto s = \"ab\\\r\nc\";");
        let cr_only_escape = lex("auto t = \"ab\\\r\";");

        assert!(at_eof.incomplete);
        assert!(newline_cut.incomplete);
        assert!(
            newline_cut
                .tokens
                .iter()
                .any(|t| t.literal() && t.text == "\"yes\"")
        );
        assert!(!crlf_escaped.incomplete);
        assert!(!cr_only_escape.incomplete);
        assert_eq!(
            token_pairs(&cr_only_escape),
            [
                ("auto", false),
                ("t", false),
                ("=", false),
                ("\"ab\\\r\"", true),
                (";", false),
            ]
        );
    }

    #[test]
    fn line_splicing_handles_split_comment_delimiters_and_angle_headers_lf_and_crlf() {
        let lf_comment = lex("/* hi *\\\n/\nint after = 1;\n");
        let crlf_comment = lex("/* hi *\\\r\n/\r\nint after = 1;\r\n");
        let split_openers = lex("/\\\n/ line\n/\\\r\n* block *\\\r\n/\nint ok = 2;\n");
        let lf_header = lex("#inc\\\nlude <std\\\ndef.h>\nint x = 0;\n");
        let crlf_header = lex("#inc\\\r\nlude <std\\\r\ndef.h>\r\nint x = 0;\r\n");

        assert!(!lf_comment.incomplete);
        assert_eq!(lf_comment.code_lines, [3]);
        assert!(!crlf_comment.incomplete);
        assert_eq!(crlf_comment.code_lines, [3]);
        assert!(!split_openers.incomplete);
        assert_eq!(split_openers.comments.len(), 2);
        assert_eq!(split_openers.code_lines, [6]);
        assert!(!lf_header.incomplete);
        assert!(
            lf_header
                .tokens
                .iter()
                .any(|t| t.literal() && t.text == "<std\\\ndef.h>")
        );
        assert!(!crlf_header.incomplete);
        assert!(
            crlf_header
                .tokens
                .iter()
                .any(|t| t.literal() && t.text == "<std\\\r\ndef.h>")
        );
    }

    #[test]
    fn fractional_numeric_literals_lex_as_single_literals() {
        let nums = lex("double a = 1.; double b = 1.e+2; double c = 0x1.fp3;");

        let literals: Vec<&str> = nums
            .tokens
            .iter()
            .filter(|t| t.literal())
            .map(|t| t.text)
            .collect();
        assert_eq!(literals, ["1.", "1.e+2", "0x1.fp3"]);
    }

    #[test]
    fn cpp_alternative_operator_keywords_have_distinct_non_ident_clone_codes() {
        let ops = lex("bool r = (not a) and (b or c); auto x = static_cast<int>(a);");

        let find = |text: &str| {
            ops.tokens
                .iter()
                .find(|t| t.text == text)
                .map(|t| (!t.ident(), t.clone_code()))
        };
        let (and_kw, and_code) = find("and").unwrap_or((false, 0));
        let (or_kw, or_code) = find("or").unwrap_or((false, 0));
        let (not_kw, not_code) = find("not").unwrap_or((false, 0));
        let (cast_kw, _) = find("static_cast").unwrap_or((false, 0));
        assert!(and_kw);
        assert!(or_kw);
        assert!(not_kw);
        assert!(cast_kw);
        assert_ne!(and_code, or_code);
        assert_ne!(not_code, and_code);
    }

    #[test]
    fn differing_numeric_literals_share_clone_code_while_logical_ops_differ() {
        let lit_a: Vec<u32> = lex("double v = 1.;")
            .tokens
            .iter()
            .map(|t| t.clone_code())
            .collect();
        let lit_b: Vec<u32> = lex("double v = 0x1.fp3;")
            .tokens
            .iter()
            .map(|t| t.clone_code())
            .collect();
        let op_and: Vec<u32> = lex("bool v = a and b;")
            .tokens
            .iter()
            .map(|t| t.clone_code())
            .collect();
        let op_or: Vec<u32> = lex("bool v = a or b;")
            .tokens
            .iter()
            .map(|t| t.clone_code())
            .collect();

        assert_eq!(lit_a, lit_b);
        assert_ne!(op_and, op_or);
    }

    #[test]
    fn utf8_multibyte_line_comment_never_panics() {
        let out = lex("// café\nint x = 1;\n");

        assert!(!out.incomplete);
        assert_eq!(out.comments.len(), 1);
        assert_eq!(out.comments[0].text, "// café");
    }

    #[test]
    fn utf8_multibyte_block_comment_never_panics() {
        let out = lex("/* café */\nint x = 1;\n");

        assert!(!out.incomplete);
        assert_eq!(out.comments.len(), 1);
        assert_eq!(out.comments[0].text, "/* café */");
    }

    #[test]
    fn utf8_immediate_multibyte_line_comment_is_not_doc() {
        let out = lex("//é\nint x = 1;\n");

        assert!(!out.incomplete);
        assert_eq!(out.comments[0].text, "//é");
        assert!(!out.comments[0].doc);
    }

    #[test]
    fn utf8_immediate_multibyte_block_comment_is_not_doc() {
        let out = lex("/*é*/\nint x = 1;\n");

        assert!(!out.incomplete);
        assert_eq!(out.comments[0].text, "/*é*/");
        assert!(!out.comments[0].doc);
    }

    #[test]
    fn utf8_multibyte_doc_comments_preserve_doc_flag() {
        let out = lex("///é\n/**é*/\nint x = 1;\n");

        assert!(!out.incomplete);
        assert_eq!(out.comments.len(), 2);
        assert!(out.comments[0].doc);
        assert!(out.comments[1].doc);
    }

    #[test]
    fn utf8_multibyte_angle_header_lexes_as_literal() {
        let out = lex("#include <é.h>\nint x = 1;\n");

        assert!(!out.incomplete);
        assert!(out.tokens.iter().any(|t| t.literal() && t.text == "<é.h>"));
    }

    #[test]
    fn utf8_multibyte_quoted_and_raw_strings_lex_complete() {
        let out = lex("auto s = \"café\\é\";\nauto r = R\"(café)\";\n");

        assert!(!out.incomplete);
        assert_eq!(
            out.tokens
                .iter()
                .filter(|t| t.literal())
                .map(|t| t.text)
                .collect::<Vec<_>>(),
            ["\"café\\é\"", "R\"(café)\""]
        );
    }

    #[test]
    fn spliced_lf_raw_string_prefix_stays_complete() {
        let lf_raw = lex("const char* s = R\\\n\"tag(line1\\\nline2)tag\";\nint ok = 1;\n");

        assert!(!lf_raw.incomplete);
        assert_eq!(lf_raw.code_lines, [1, 2, 3, 4]);
        assert!(
            lf_raw
                .tokens
                .iter()
                .any(|t| t.literal() && t.text == "R\\\n\"tag(line1\\\nline2)tag\"")
        );
    }

    #[test]
    fn spliced_crlf_raw_string_prefix_stays_complete() {
        let crlf_raw =
            lex("const char* s = u\\\r\n8R\\\r\n\"(line1\\\r\nline2)\";\r\nint ok = 1;\r\n");

        assert!(!crlf_raw.incomplete);
        assert!(
            crlf_raw
                .tokens
                .iter()
                .any(|t| t.literal() && t.text == "u\\\r\n8R\\\r\n\"(line1\\\r\nline2)\"")
        );
    }

    #[test]
    fn spliced_lf_double_backslash_escape_stays_complete() {
        let lf_escape = lex("const char* s = \"\\\\\nn\";\nint ok = 1;\n");

        assert!(!lf_escape.incomplete);
        assert_eq!(
            token_pairs(&lf_escape),
            [
                ("const", false),
                ("char", false),
                ("*", false),
                ("s", false),
                ("=", false),
                ("\"\\\\\nn\"", true),
                (";", false),
                ("int", false),
                ("ok", false),
                ("=", false),
                ("1", true),
                (";", false),
            ]
        );
    }

    #[test]
    fn spliced_crlf_double_backslash_escape_stays_complete() {
        let crlf_escape = lex("const char* s = \"\\\\\r\nn\";\r\nint ok = 1;\r\n");

        assert!(!crlf_escape.incomplete);
        assert!(
            crlf_escape
                .tokens
                .iter()
                .any(|t| t.literal() && t.text == "\"\\\\\r\nn\"")
        );
    }

    #[test]
    fn spliced_triple_backslash_before_quote_stays_complete() {
        let triple_bs = lex("const char* s = \"\\\\\\\n\";\nint ok = 1;\n");

        assert!(!triple_bs.incomplete);
        assert!(
            triple_bs
                .tokens
                .iter()
                .any(|t| t.literal() && t.text == "\"\\\\\\\n\"")
        );
    }

    #[test]
    fn spliced_prefixed_string_and_char_literals_stay_complete() {
        let prefixed_spliced = lex("auto s = u8\\\n\"hi\"; auto c = L\\\r\n'x';\n");

        assert!(!prefixed_spliced.incomplete);
        assert_eq!(
            prefixed_spliced
                .tokens
                .iter()
                .filter(|t| t.literal())
                .map(|t| t.text)
                .collect::<Vec<_>>(),
            ["u8\\\n\"hi\"", "L\\\r\n'x'"]
        );
    }
}
