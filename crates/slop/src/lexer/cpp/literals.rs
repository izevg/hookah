//! C/C++ literal scanners: raw strings, prefixed strings/chars, and C++14 digit-separated numbers.

/// Scans a C/C++ string or character literal (including raw and prefixed forms).
///
/// Returns `(byte_len, closed)` when `input` starts a literal, or `None` otherwise.
pub(super) fn scan_literal(input: &str) -> Option<(usize, bool)> {
    let prefix = literal_prefix_len(input);
    let rest = &input[prefix..];
    if let Some(after_r) = rest.strip_prefix("R\"") {
        let (raw_len, closed) = scan_raw_string(after_r);
        return Some((prefix + 2 + raw_len, closed));
    }
    match rest.as_bytes().first()? {
        b'"' => {
            let (len, closed) = scan_quoted(rest, b'"');
            Some((prefix + len, closed))
        }
        b'\'' => {
            let (len, closed) = scan_quoted(rest, b'\'');
            Some((prefix + len, closed))
        }
        _ => None,
    }
}

/// Returns the byte length of a C/C++ numeric literal starting at `input`, supporting C++14
/// single-quote digit separators (`1'000'000`, `0xFF'FF`), decimal fractional forms (`1.`,
/// `1.e+2`), and hexadecimal floating-point literals (`0x1.fp3`).
pub(super) fn number_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    let is_hex = bytes.starts_with(b"0x") || bytes.starts_with(b"0X");
    let mut seen_dot = bytes.first() == Some(&b'.');
    let mut seen_exp = false;
    let mut end = 1;
    while end < bytes.len() {
        let byte = bytes[end];
        if byte == b'.' && !seen_dot && !seen_exp && is_fractional_dot(bytes, end, is_hex) {
            seen_dot = true;
            end += 1;
        } else if is_exp_marker(byte, is_hex) && !seen_exp {
            seen_exp = true;
            end += 1;
        } else if is_number_continuation(bytes, end, is_hex) {
            end += 1;
        } else {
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

fn literal_prefix_len(input: &str) -> usize {
    for prefix in ["u8", "u", "U", "L"] {
        if let Some(rest) = input.strip_prefix(prefix)
            && (rest.starts_with('"') || rest.starts_with('\'') || rest.starts_with("R\""))
        {
            return prefix.len();
        }
    }
    0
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

fn scan_quoted(input: &str, quote: u8) -> (usize, bool) {
    let bytes = input.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += escape_len(bytes, i),
            b if b == quote => return (i + 1, true),
            b'\n' => return (i, false),
            _ => i += 1,
        }
    }
    (bytes.len(), false)
}

fn escape_len(bytes: &[u8], backslash_at: usize) -> usize {
    match bytes.get(backslash_at + 1) {
        Some(b'\r') if bytes.get(backslash_at + 2) == Some(&b'\n') => 3,
        Some(_) => 2,
        None => 1,
    }
}
