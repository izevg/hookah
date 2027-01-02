use super::{Lexed, Scanner, TokenClass, number_len, symbol, symbol_class};

pub(super) fn lex(source: &str) -> Lexed<'_> {
    let mut scanner = Scanner::new(source);
    let mut php = false;
    while let Some(first) = scanner.first() {
        let start = scanner.at;
        let text = scanner.rest();
        if !php {
            let Some(open) = text.find("<?") else { break };
            let width = tag_width(&text[open..]);
            php = width != 0;
            if php && !scanner.lexed.tokens.is_empty() {
                scanner.lexed.clone_cuts.push(scanner.lexed.tokens.len());
            }
            scanner.advance(open + width.max(2));
        } else if text.starts_with("?>") {
            scanner.advance(2);
            php = false;
        } else {
            scan_token(&mut scanner, first);
        }
        debug_assert!(scanner.at > start);
    }
    scanner.finish()
}

fn tag_width(tag: &str) -> usize {
    if tag.starts_with("<?=") {
        3
    } else if tag
        .get(..5)
        .is_some_and(|start| start.eq_ignore_ascii_case("<?php"))
        && tag.as_bytes().get(5).is_none_or(u8::is_ascii_whitespace)
    {
        5
    } else {
        0
    }
}

fn scan_token(scanner: &mut Scanner<'_>, first: u8) {
    let text = scanner.rest();
    if first.is_ascii_whitespace() {
        scanner.advance(1);
    } else if text.starts_with("//") || (first == b'#' && !text.starts_with("#[")) {
        let line_end = text.find(['\n', '\r']).unwrap_or(text.len());
        let end = text[..line_end].find("?>").unwrap_or(line_end);
        scanner.comment(end, false);
    } else if let Some(body) = text.strip_prefix("/*") {
        let end = body.find("*/").map(|at| at + 4);
        scanner.lexed.incomplete |= end.is_none();
        scanner.comment(end.unwrap_or(text.len()), text.starts_with("/**"));
    } else {
        scan_value(scanner, first);
    }
}

fn scan_value(scanner: &mut Scanner<'_>, first: u8) {
    let text = scanner.rest();
    if matches!(first, b'\'' | b'"' | b'\x60') {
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

#[derive(Clone, Copy)]
enum Frame {
    String(u8),
    Interpolation,
}

impl Frame {
    fn starts_interpolation(
        byte: u8,
        bytes: &mut std::iter::Peekable<impl Iterator<Item = (usize, u8)>>,
    ) -> bool {
        match byte {
            b'{' => bytes.peek().is_some_and(|&(_, b)| b == b'$'),
            b'$' => bytes.next_if(|&(_, b)| b == b'{').is_some(),
            _ => false,
        }
    }

    fn interpolate(frames: &mut Vec<Self>, byte: u8) {
        match byte {
            b'{' => frames.push(Frame::Interpolation),
            b'}' => {
                frames.pop();
            }
            b'\'' | b'"' | b'`' => frames.push(Frame::String(byte)),
            _ => {}
        }
    }
}
// Braced interpolation can contain another quoted string using the outer delimiter.
fn quoted(text: &str, delimiter: u8) -> (usize, bool) {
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
            Some(Frame::String(b'"' | b'`')) if Frame::starts_interpolation(byte, &mut bytes) => {
                frames.push(Frame::Interpolation)
            }
            Some(Frame::Interpolation) => Frame::interpolate(&mut frames, byte),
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
mod tests;
