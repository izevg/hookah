//! YAML scalars, list items and flow collections used by clang-tidy.

pub(super) fn content_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines().filter_map(|line| {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || matches!(trimmed, "---" | "...") {
            return None;
        }
        let indent = line.bytes().take_while(|&b| b == b' ').count();
        Some((indent, trimmed))
    })
}

pub(super) fn list_item(line: &str) -> Option<String> {
    let rest = line.strip_prefix('-')?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    parse_yaml_scalar_allow_empty(rest)
}

pub(super) fn parse_yaml_list_header(rest: &str, out: &mut Vec<String>) -> Option<bool> {
    let trimmed = rest.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Some(false);
    }
    if matches!(trimmed, "null" | "~") {
        return Some(true);
    }
    let inner = strip_yaml_flow_sequence(trimmed)?;
    if inner.trim().is_empty() {
        return Some(true);
    }
    for entry in split_yaml_flow_entries(inner) {
        let item = parse_yaml_scalar_allow_empty(&entry)?;
        out.push(item);
    }
    Some(true)
}

#[derive(Default)]
struct FlowQuotes {
    quote: Option<char>,
    escaped: bool,
}

impl FlowQuotes {
    /// Only unquoted punctuation can delimit a collection or an entry.
    fn outside(&mut self, ch: char) -> bool {
        if self.escaped {
            self.escaped = false;
        } else if self.quote == Some('"') && ch == '\\' {
            self.escaped = true;
        } else if self.quote == Some(ch) {
            self.quote = None;
        } else if self.quote.is_none() && matches!(ch, '\'' | '"') {
            self.quote = Some(ch);
        } else {
            return self.quote.is_none();
        }
        false
    }
}

fn strip_yaml_flow_sequence(trimmed: &str) -> Option<&str> {
    let body = trimmed.strip_prefix('[')?;
    let mut quotes = FlowQuotes::default();
    for (idx, ch) in body.char_indices() {
        if quotes.outside(ch) && ch == ']' {
            let tail = body[idx + 1..].trim_start();
            return (tail.is_empty() || tail.starts_with('#')).then_some(&body[..idx]);
        }
    }
    None
}

pub(super) fn split_yaml_flow_entries(flow: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quotes = FlowQuotes::default();
    let mut bracket_depth = 0usize;
    for ch in flow.chars() {
        if quotes.outside(ch) {
            match ch {
                '[' | '{' => bracket_depth += 1,
                ']' | '}' => bracket_depth = bracket_depth.saturating_sub(1),
                ',' if bracket_depth == 0 => {
                    out.push(std::mem::take(&mut cur));
                    continue;
                }
                _ => {}
            }
        }
        cur.push(ch);
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

pub(super) fn parse_yaml_scalar(raw: &str) -> Option<String> {
    let decoded = parse_yaml_scalar_allow_empty(raw)?;
    if decoded.is_empty() || matches!(decoded.as_str(), "null" | "~") {
        None
    } else {
        Some(decoded)
    }
}

pub(super) fn parse_yaml_scalar_allow_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix('\'') {
        parse_yaml_single_quoted(rest)
    } else if let Some(rest) = trimmed.strip_prefix('"') {
        parse_yaml_double_quoted(rest)
    } else {
        Some(strip_yaml_plain_comment(trimmed).to_owned())
    }
}

fn parse_yaml_single_quoted(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                let tail: String = chars.collect();
                let tail_trimmed = tail.trim_start();
                if tail_trimmed.is_empty() || tail_trimmed.starts_with('#') {
                    return Some(out);
                }
                return None;
            }
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_yaml_double_quoted(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            out.push(decode_escape(&mut chars)?);
        } else if ch == '"' {
            let tail: String = chars.collect();
            let tail_trimmed = tail.trim_start();
            if tail_trimmed.is_empty() || tail_trimmed.starts_with('#') {
                return Some(out);
            }
            return None;
        } else {
            out.push(ch);
        }
    }
    None
}

fn decode_escape(chars: &mut std::str::Chars<'_>) -> Option<char> {
    match chars.next()? {
        'n' => Some('\n'),
        'r' => Some('\r'),
        't' => Some('\t'),
        'x' => read_hex_char(chars, 2),
        'u' => read_hex_char(chars, 4),
        'U' => read_hex_char(chars, 8),
        other => Some(other),
    }
}

fn read_hex_char(chars: &mut std::str::Chars<'_>, digits: usize) -> Option<char> {
    let mut hex = String::with_capacity(digits);
    for _ in 0..digits {
        hex.push(chars.next()?);
    }
    let code = u32::from_str_radix(&hex, 16).ok()?;
    char::from_u32(code)
}

fn strip_yaml_plain_comment(trimmed: &str) -> &str {
    let bytes = trimmed.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'#' && (idx == 0 || bytes[idx - 1].is_ascii_whitespace()) {
            return trimmed[..idx].trim_end();
        }
    }
    trimmed.trim_end()
}
