//! Preprocessor directive scanner for C/C++ with backslash line continuations.

use std::borrow::Cow;

use super::super::{Language, Scanner, TokenClass, symbol_class, word_class};
use super::{
    comment, line_splice_len, literals, logical_byte_indices, scan_cpp_symbol, scan_spliced_word,
};

/// Scans one preprocessor directive beginning at `#` or its `%:` digraph (including spliced
/// `%\<newline>:`), continuing across `\` + newline splices until an unescaped newline or EOF.
pub(super) fn scan_directive(scanner: &mut Scanner<'_>, intro_len: usize) {
    let start_tok = scanner.lexed.tokens.len();
    let logical = scanner.rest().starts_with('%').then(|| "#".to_owned());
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
            scanner.advance(splice.get());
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
    scanner
        .lexed
        .directive_ranges
        .push(start_tok..scanner.lexed.tokens.len());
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
    for (i, byte) in logical_byte_indices(bytes, 1) {
        if byte == b'>' {
            return (i + 1, true);
        }
        if byte == b'\n' {
            return (i, false);
        }
    }
    (bytes.len(), false)
}

#[cfg(test)]
mod tests {
    use crate::lexer::{Language, lex};

    #[test]
    fn cpp_directive_hash_spelling_is_normalized_only_for_digraphs() {
        let source = "#define A 1\n%:define B 2";
        let lexed = lex(source, Language::Cpp);
        let [hash_range, digraph_range] = lexed.directive_ranges.as_slice() else {
            panic!("expected two directives");
        };

        let hash = &lexed.tokens[hash_range.start];
        assert_eq!(hash.text, "#");
        assert!(std::ptr::eq(hash.spelling(), hash.text));

        let digraph = &lexed.tokens[digraph_range.start];
        assert_eq!(digraph.text, "%:");
        assert_eq!(digraph.spelling(), "#");
    }
}
