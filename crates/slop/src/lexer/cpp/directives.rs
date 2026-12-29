//! Preprocessor directive scanner for C/C++ with backslash line continuations.

use super::super::{Language, Scanner, TokenClass, symbol_class, word_class};
use super::{
    comment, cpp_symbol, line_splice_len, line_splice_len_bytes, literals, scan_spliced_word,
};

/// Scans one preprocessor directive beginning at `#`, continuing across `\` + newline splices
/// until an unescaped newline or EOF.
pub(super) fn scan_directive(scanner: &mut Scanner<'_>) {
    scanner.token(1, symbol_class("#"));
    let mut expect_directive_name = true;
    let mut expect_header_name = false;

    while let Some(byte) = scanner.first() {
        let input = scanner.rest();
        if byte == b'\n' {
            scanner.advance(1);
            return;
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
            scanner.token(len, TokenClass::LITERAL);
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
}

fn scan_directive_token(scanner: &mut Scanner<'_>, input: &str, byte: u8) -> bool {
    if let Some((end, closed)) = literals::scan_literal(input) {
        scanner.lexed.incomplete |= !closed;
        scanner.token(end, TokenClass::LITERAL);
        return false;
    }
    if byte.is_ascii_digit()
        || (byte == b'.' && input.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
    {
        scanner.token(literals::number_len(input), TokenClass::LITERAL);
        return false;
    }
    if let Some((physical_len, logical)) = scan_spliced_word(input) {
        scanner.token(physical_len, word_class(Language::Cpp, &logical));
        return matches!(logical.as_str(), "include" | "include_next");
    }
    let text = cpp_symbol(input);
    scanner.token(text.len(), symbol_class(text));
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
