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
/// single-quote digit separators (`1'000'000`, `0xFF'FF`) and hex/decimal exponents.
pub(super) fn number_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    let mut end = 1;
    while end < bytes.len() {
        let byte = bytes[end];
        let previous = bytes[end - 1];
        if byte.is_ascii_alphanumeric()
            || byte == b'_'
            || (byte == b'\'' && bytes.get(end + 1).is_some_and(u8::is_ascii_alphanumeric))
            || (byte == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit))
            || (matches!(byte, b'+' | b'-') && matches!(previous, b'e' | b'E' | b'p' | b'P'))
        {
            end += 1;
            continue;
        }
        return end;
    }
    bytes.len().max(1)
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
    let bytes = after_open_quote.as_bytes();
    let mut delim_len = 0;
    while delim_len < bytes.len() && delim_len <= 16 {
        let b = bytes[delim_len];
        if b == b'(' {
            break;
        }
        if !is_raw_delim_char(b) {
            return (after_open_quote.len(), false);
        }
        delim_len += 1;
    }
    if bytes.get(delim_len) != Some(&b'(') || delim_len > 16 {
        return (after_open_quote.len(), false);
    }
    let delim = &after_open_quote[..delim_len];
    let body_start = delim_len + 1;
    let body = &after_open_quote[body_start..];
    let closing = format!("){delim}\"");
    match body.find(&closing) {
        Some(offset) => (body_start + offset + closing.len(), true),
        None => (after_open_quote.len(), false),
    }
}

fn is_raw_delim_char(byte: u8) -> bool {
    !matches!(
        byte,
        b'(' | b')' | b'\\' | b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c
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
