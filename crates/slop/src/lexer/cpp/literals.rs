//! C/C++ literal scanners: raw strings, prefixed strings/chars, and C++14 digit-separated numbers.

use super::{logical_byte_indices, skip_splices_bytes};

/// Scans a C/C++ string or character literal (including raw and prefixed forms).
///
/// Handles logical line splicing (`\<LF>` / `\<CRLF>`) inside literal prefixes and ordinary
/// quoted literal escapes while preserving physical byte spans and verbatim raw-string bodies.
///
/// Returns `(byte_len, closed)` when `input` starts a literal, or `None` otherwise.
pub(super) fn scan_literal(input: &str) -> Option<(usize, bool)> {
    let bytes = input.as_bytes();
    for raw_open in [b"u8R\"".as_slice(), b"uR\"", b"UR\"", b"LR\"", b"R\""] {
        if let Some(after_open) = match_logical_bytes(bytes, raw_open) {
            let (raw_len, closed) = scan_raw_string(&input[after_open..]);
            return Some((after_open + raw_len, closed));
        }
    }
    for str_open in [b"u8\"".as_slice(), b"u\"", b"U\"", b"L\"", b"\""] {
        if let Some(after_open) = match_logical_bytes(bytes, str_open) {
            let (body_len, closed) = scan_quoted_body(&input[after_open..], b'"');
            return Some((after_open + body_len, closed));
        }
    }
    for chr_open in [b"u8'".as_slice(), b"u'", b"U'", b"L'", b"'"] {
        if let Some(after_open) = match_logical_bytes(bytes, chr_open) {
            let (body_len, closed) = scan_quoted_body(&input[after_open..], b'\'');
            return Some((after_open + body_len, closed));
        }
    }
    None
}

fn match_logical_bytes(bytes: &[u8], expected: &[u8]) -> Option<usize> {
    let mut pos = 0;
    for (idx, &want) in expected.iter().enumerate() {
        if idx > 0 {
            pos = skip_splices_bytes(bytes, pos);
        }
        if bytes.get(pos) != Some(&want) {
            return None;
        }
        pos += 1;
    }
    Some(pos)
}

/// Returns the byte length of a C/C++ numeric literal starting at `input`, supporting C++14
/// single-quote digit separators (`1'000'000`, `0xFF'FF`), decimal fractional forms (`1.`,
/// `1.e+2`), and hexadecimal floating-point literals (`0x1.fp3`).
pub(super) fn number_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    let is_hex = bytes.starts_with(b"0x") || bytes.starts_with(b"0X");
    let mut seen_dot = bytes.first() == Some(&b'.');
    let mut seen_exp = false;
    for (end, &byte) in bytes.iter().enumerate().skip(1) {
        if byte == b'.' && !seen_dot && !seen_exp && is_fractional_dot(bytes, end, is_hex) {
            seen_dot = true;
        } else if is_exp_marker(byte, is_hex) && !seen_exp {
            seen_exp = true;
        } else if !is_number_continuation(bytes, end, is_hex) {
            return end;
        }
    }
    bytes.len().max(1)
}

fn is_fractional_dot(bytes: &[u8], dot_at: usize, is_hex: bool) -> bool {
    let Some(&next) = bytes.get(dot_at + 1) else {
        return true;
    };
    if next == b'.' {
        return false;
    }
    if is_hex {
        return next.is_ascii_hexdigit() || matches!(next, b'p' | b'P');
    }
    if next.is_ascii_digit() || matches!(next, b'e' | b'E') {
        return true;
    }
    if matches!(next, b'f' | b'F' | b'l' | b'L') {
        return !bytes
            .get(dot_at + 2)
            .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_');
    }
    !(next.is_ascii_alphabetic() || next == b'_')
}

fn is_exp_marker(byte: u8, is_hex: bool) -> bool {
    if is_hex {
        matches!(byte, b'p' | b'P')
    } else {
        matches!(byte, b'e' | b'E')
    }
}

fn is_number_continuation(bytes: &[u8], end: usize, is_hex: bool) -> bool {
    let byte = bytes[end];
    if matches!(byte, b'+' | b'-') {
        return is_exp_marker(bytes[end - 1], is_hex);
    }
    byte.is_ascii_alphanumeric()
        || byte == b'_'
        || (byte == b'\'' && bytes.get(end + 1).is_some_and(u8::is_ascii_alphanumeric))
}

fn scan_raw_string(after_open_quote: &str) -> (usize, bool) {
    let Some((delim, body)) = after_open_quote.split_once('(') else {
        return (after_open_quote.len(), false);
    };
    if delim.len() > 16 || !delim.bytes().all(is_raw_delim_char) {
        return (after_open_quote.len(), false);
    }
    let closing = format!("){delim}\"");
    match body.find(&closing) {
        Some(offset) => (delim.len() + 1 + offset + closing.len(), true),
        None => (after_open_quote.len(), false),
    }
}

fn is_raw_delim_char(byte: u8) -> bool {
    !matches!(
        byte,
        b')' | b'\\' | b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c
    )
}

fn scan_quoted_body(after_open_quote: &str, quote: u8) -> (usize, bool) {
    let bytes = after_open_quote.as_bytes();
    let mut body = logical_byte_indices(bytes, 0);
    while let Some((i, byte)) = body.next() {
        match byte {
            b'\\' => {
                if let Some((end, b'\n')) = body.next() {
                    return (end, false);
                }
            }
            b if b == quote => return (i + 1, true),
            b'\n' => return (i, false),
            _ => {}
        }
    }
    (bytes.len(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpp_literal_prefix_can_contain_a_splice_after_its_first_character() {
        let prefix = b"u8\"";
        let cases = [b"u\\\n8\"".as_slice(), b"\\\nu8\""];

        let lengths = cases.map(|source| match_logical_bytes(source, prefix));

        assert_eq!(lengths, [Some(5), None]);
    }

    #[test]
    fn cpp_number_stops_at_nonfractional_dots_and_accepts_hex_exponent_after_a_dot() {
        let cases = [
            ("1e3.5", 3),
            ("42..field", 2),
            ("123.field", 3),
            ("1.f;", 3),
            ("1.name", 1),
            ("3.5f", 4),
            ("0x1.fp3", 7),
            ("0x1.p3", 6),
            ("0x1.z", 3),
        ];

        let lengths = cases.map(|(source, _)| number_len(source));

        assert_eq!(lengths, cases.map(|(_, expected)| expected));
    }

    #[test]
    fn cpp_quoted_literals_advance_across_splices_and_escapes() {
        let quoted = "\"a\\\n\\\"b\"";
        let wide = "L'\\é'";
        let unterminated = "\"a\\q\n";

        let lengths = [quoted, wide, unterminated].map(scan_literal);

        assert_eq!(
            lengths,
            [
                Some((quoted.len(), true)),
                Some((wide.len(), true)),
                Some((unterminated.len() - 1, false)),
            ]
        );
    }
}
