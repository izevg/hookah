use super::{Lexed, Scanner, TokenClass, number_len, symbol, symbol_class};

pub(super) fn lex(source: &str) -> Lexed<'_> {
    let mut scanner = Scanner::new(source);
    let mut php = false;
    while let Some(first) = scanner.first() {
        let text = scanner.rest();
        if !php {
            let Some(open) = text.find("<?") else { break };
            let tag = &text[open..];
            let width = if tag.starts_with("<?=") {
                3
            } else if tag
                .get(..5)
                .is_some_and(|start| start.eq_ignore_ascii_case("<?php"))
                && tag.as_bytes().get(5).is_none_or(u8::is_ascii_whitespace)
            {
                5
            } else {
                0
            };
            php = width != 0;
            scanner.advance(open + width.max(2));
        } else if text.starts_with("?>") {
            scanner.advance(2);
            php = false;
        } else if first.is_ascii_whitespace() {
            scanner.advance(1);
        } else if text.starts_with("//") || (first == b'#' && !text.starts_with("#[")) {
            let line_end = text.find(['\n', '\r']).unwrap_or(text.len());
            let end = text[..line_end].find("?>").unwrap_or(line_end);
            scanner.comment(end, false);
        } else if let Some(body) = text.strip_prefix("/*") {
            let end = body.find("*/").map(|at| at + 4);
            scanner.lexed.incomplete |= end.is_none();
            scanner.comment(end.unwrap_or(text.len()), text.starts_with("/**"));
        } else if matches!(first, b'\'' | b'"' | b'\x60') {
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
            let end = 1 + text.as_bytes()[1..]
                .iter()
                .take_while(|&&b| label_byte(b))
                .count();
            scanner.token(end, word_class(&text[..end]));
        } else {
            let op = ["?->", "<=>"]
                .into_iter()
                .find(|op| text.starts_with(op))
                .unwrap_or_else(|| symbol(text));
            scanner.token(op.len(), symbol_class(op));
        }
    }
    scanner.finish()
}

fn word_class(word: &str) -> TokenClass {
    const KEYWORDS: &[&str] = &[
        "abstract",
        "and",
        "array",
        "as",
        "break",
        "case",
        "catch",
        "class",
        "clone",
        "const",
        "continue",
        "declare",
        "default",
        "do",
        "echo",
        "else",
        "elseif",
        "enum",
        "extends",
        "final",
        "finally",
        "fn",
        "for",
        "foreach",
        "function",
        "global",
        "if",
        "implements",
        "include",
        "instanceof",
        "interface",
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
        "return",
        "static",
        "switch",
        "throw",
        "trait",
        "try",
        "use",
        "while",
        "xor",
        "yield",
    ];
    let normalized = word.to_ascii_lowercase();
    if matches!(normalized.as_str(), "true" | "false" | "null") {
        TokenClass::LITERAL
    } else {
        KEYWORDS
            .binary_search(&normalized.as_str())
            .map_or(TokenClass::IDENT, TokenClass::keyword)
    }
}

// Braced interpolation can contain another quoted string using the outer delimiter.
fn quoted(text: &str, delimiter: u8) -> (usize, bool) {
    #[derive(Clone, Copy)]
    enum Frame {
        String(u8),
        Interpolation,
    }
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
            Some(Frame::String(b'"' | b'`'))
                if byte == b'{' && bytes.peek().is_some_and(|&(_, b)| b == b'$') =>
            {
                frames.push(Frame::Interpolation);
            }
            Some(Frame::String(b'"' | b'`'))
                if byte == b'$' && bytes.next_if(|&(_, b)| b == b'{').is_some() =>
            {
                frames.push(Frame::Interpolation);
            }
            Some(Frame::Interpolation) => match byte {
                b'{' => frames.push(Frame::Interpolation),
                b'}' => {
                    frames.pop();
                }
                b'\'' | b'"' | b'`' => frames.push(Frame::String(byte)),
                _ => {}
            },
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
mod tests {
    use super::*;

    #[test]
    fn php_tags_attributes_and_literals_are_lexed_independently() {
        let source = r#"<!-- // @phpstan-ignore -->
<?php
#[Attribute('if')]
/** @param string $email */
function address(string $email = "a\"b@example.org") {
    $other = "Email: {$record["if"]} @example.org";
    $doc = <<<"BODY"
        if (false) { @never(); }
        BODY;
    $plain = <<<'TEXT'
        /** a non-comment */
        TEXT;
    # True line comment
    return $email?->value ?? $plain;
} // end ?> <!-- # external HTML -->
<?= '>' ?>
"#;
        let result = lex(source);
        assert!(!result.incomplete);
        assert_eq!(
            result
                .comments
                .iter()
                .map(|c| (c.line, c.doc))
                .collect::<Vec<_>>(),
            [(4, true), (13, false), (15, false)]
        );
        let tokens = result
            .tokens
            .iter()
            .map(|token| token.text)
            .collect::<Vec<_>>();
        for expected in ["#", "[", "?->", "??", "$email", "'>'"] {
            assert!(tokens.contains(&expected), "{tokens:?}");
        }
        assert!(!tokens.contains(&"@"));
        assert!(!tokens.contains(&"if"));
        assert_eq!(
            result
                .tokens
                .iter()
                .filter(|t| t.literal() && t.text.starts_with("<<<"))
                .count(),
            2
        );
    }
}
