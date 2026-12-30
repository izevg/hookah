//! Preprocessor directive scanner for C/C++ with backslash line continuations.

use std::borrow::Cow;

use super::super::{Language, Scanner, TokenClass, symbol_class, word_class};
use super::{
    comment, line_splice_len, line_splice_len_bytes, literals, scan_cpp_symbol, scan_spliced_word,
};

/// Scans one preprocessor directive beginning at `#` or its `%:` digraph (including spliced
/// `%\<newline>:`), continuing across `\` + newline splices until an unescaped newline or EOF.
pub(super) fn scan_directive(scanner: &mut Scanner<'_>, intro_len: usize) {
    let start_tok = scanner.lexed.tokens.len();
    let logical = (intro_len > 1).then(|| "#".to_owned());
    scanner.token_with_logical(intro_len, symbol_class("#"), logical, true);
    let mut expect_directive_name = true;
    let mut expect_header_name = false;

    while let Some(byte) = scanner.first() {
        let input = scanner.rest();
        if byte == b'\n' {
            scanner.advance(1);
            break;
        }
        if matches!(byte, b' ' | b'\t' | b'\r' | 0x0b | 0x0c) {
            scanner.advance(1);
            continue;
        }
        if let Some(splice) = line_splice_len(input) {
            scanner.advance(splice);
            continue;
        }
        if let Some((end, closed, doc)) = comment(input) {
            scanner.lexed.incomplete |= !closed;
            scanner.comment(end, doc);
            continue;
        }
        if expect_header_name && byte == b'<' {
            let (len, closed) = scan_angle_header(input);
            scanner.lexed.incomplete |= !closed;
            scanner.token_with_logical(len, TokenClass::LITERAL, None, true);
            expect_header_name = false;
            continue;
        }
        expect_header_name = false;
        let is_include = scan_directive_token(scanner, input, byte);
        if expect_directive_name {
            expect_directive_name = false;
            expect_header_name = is_include;
        }
        debug_assert!(scanner.rest().len() < input.len());
    }
    let end_tok = scanner.lexed.tokens.len();
    if end_tok > start_tok {
        scanner.lexed.directive_ranges.push(start_tok..end_tok);
    }
}

fn scan_directive_token(scanner: &mut Scanner<'_>, input: &str, byte: u8) -> bool {
    if let Some((end, closed)) = literals::scan_literal(input) {
        scanner.lexed.incomplete |= !closed;
        scanner.token_with_logical(end, TokenClass::LITERAL, None, true);
        return false;
    }
    if byte.is_ascii_digit()
        || (byte == b'.' && input.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
    {
        scanner.token_with_logical(literals::number_len(input), TokenClass::LITERAL, None, true);
        return false;
    }
    if let Some((physical_len, logical)) = scan_spliced_word(input) {
        let is_inc = matches!(logical.as_ref(), "include" | "include_next");
        let class = word_class(Language::Cpp, &logical);
        let owned = match logical {
            Cow::Owned(s) => Some(s),
            Cow::Borrowed(_) => None,
        };
        scanner.token_with_logical(physical_len, class, owned, true);
        return is_inc;
    }
    let (physical_len, logical) = scan_cpp_symbol(input);
    let class = symbol_class(&logical);
    let owned = match logical {
        Cow::Owned(s) => Some(s),
        Cow::Borrowed(_) => None,
    };
    scanner.token_with_logical(physical_len, class, owned, true);
    false
}

fn scan_angle_header(input: &str) -> (usize, bool) {
    let bytes = input.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        if let Some(splice) = line_splice_len_bytes(&bytes[i..]) {
            i += splice;
            continue;
        }
        if bytes[i] == b'>' {
            return (i + 1, true);
        }
        if bytes[i] == b'\n' {
            return (i, false);
        }
        i += 1;
    }
    (bytes.len(), false)
}
