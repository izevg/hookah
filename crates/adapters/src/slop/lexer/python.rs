use super::types::Comment;
use super::{
    Language, Lexed, Scanner, TokenClass, number_len, quoted, symbol, symbol_class, word_class,
    word_len,
};

pub(super) fn lex(source: &str) -> Lexed<'_> {
    let mut scanner = Scanner::new(source);
    let mut at_line_start = true;
    while let Some(byte) = scanner.first() {
        let input = scanner.rest();
        if byte == b'\n' {
            at_line_start = true;
            scanner.indent = 0;
            scanner.advance(1);
            continue;
        }
        if byte.is_ascii_whitespace() {
            if at_line_start {
                scanner.indent = match byte {
                    b'\t' => (scanner.indent / 8 + 1) * 8,
                    0x0c => 0,
                    _ => scanner.indent + 1,
                };
            }
            scanner.advance(1);
            continue;
        }
        at_line_start = false;
        if byte == b'#' {
            scanner.comment(input.find('\n').unwrap_or(input.len()), false);
        } else if let Some(string) = string_start(input) {
            let (end, closed) = string_end(input, string, 0);
            scanner.lexed.incomplete |= !closed;
            scanner.token(end, TokenClass::LITERAL);
        } else if byte.is_ascii_digit() {
            scanner.token(number_len(input), TokenClass::LITERAL);
        } else if let n @ 1.. = word_len(input) {
            scanner.token(n, word_class(Language::Python, &input[..n]));
        } else {
            let text = symbol(input);
            scanner.token(text.len(), symbol_class(text));
        }
    }
    separate_docstrings(&mut scanner.lexed);
    scanner.finish()
}

#[derive(Clone, Copy)]
struct StringStart {
    prefix: usize,
    delimiter: &'static str,
    formatted: bool,
    bytes: bool,
}

fn string_start(input: &str) -> Option<StringStart> {
    let prefix = input
        .bytes()
        .take_while(|byte| matches!(byte.to_ascii_lowercase(), b'r' | b'f' | b'b' | b'u' | b't'))
        .take(3)
        .count();
    let formatted = input[..prefix]
        .bytes()
        .any(|c| matches!(c, b'f' | b'F' | b't' | b'T'));
    let bytes = input[..prefix].bytes().any(|c| matches!(c, b'b' | b'B'));
    let delimiter = ["\"\"\"", "'''", "\"", "'"]
        .into_iter()
        .find(|d| input[prefix..].starts_with(d))?;
    Some(StringStart {
        prefix,
        delimiter,
        formatted,
        bytes,
    })
}

fn string_end(input: &str, string: StringStart, depth: usize) -> (usize, bool) {
    let rest = &input[string.prefix..];
    let multiline = string.delimiter.len() == 3;
    if !string.formatted {
        let (end, closed) = quoted(rest, string.delimiter, multiline);
        return (string.prefix + end, closed);
    }
    if depth >= 128 {
        return (input.len(), false);
    }
    let bytes = rest.as_bytes();
    let mut at = string.delimiter.len();
    while at < bytes.len() {
        if bytes[at..].starts_with(string.delimiter.as_bytes()) {
            return (string.prefix + at + string.delimiter.len(), true);
        }
        match bytes[at] {
            b'\n' if !multiline => return (string.prefix + at, false),
            b'\\' if matches!(bytes.get(at + 1), Some(b'\'' | b'"' | b'\\' | b'\n')) => at += 2,
            b'{' if bytes.get(at + 1) == Some(&b'{') => at += 2,
            b'{' => at += 1 + interpolation_end(&rest[at + 1..], depth + 1),
            _ => at += 1,
        }
    }
    (input.len(), false)
}

fn interpolation_end(input: &str, depth: usize) -> usize {
    let mut braces = 0;
    let mut at = 0;
    while at < input.len() {
        let rest = &input[at..];
        if let Some(string) = string_start(rest) {
            at += string_end(rest, string, depth).0;
        } else {
            match rest.as_bytes()[0] {
                b'{' => braces += 1,
                b'}' if braces == 0 => return at + 1,
                b'}' => braces -= 1,
                b'#' => {
                    at += rest.find('\n').unwrap_or(rest.len());
                    continue;
                }
                _ => {}
            }
            at += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    input.len()
}

fn separate_docstrings(lexed: &mut Lexed<'_>) {
    let mut suite = Some((0, 0));
    let mut header = None;
    let mut brackets = 0_u32;
    let mut previous_line = 0;
    let mut index = 0;
    let mut retained = 0;
    while index < lexed.tokens.len() {
        let token = lexed.tokens[index];
        let line_start = previous_line < token.line;
        if let Some((line, indent)) = suite.take()
            && (line == 0 || token.line == line || token.indent > indent)
            && docstring(token.text)
        {
            let mut end = index + 1;
            while let Some(next) = lexed.tokens.get(end) {
                if next.line != lexed.tokens[end - 1].end_line || !docstring(next.text) {
                    break;
                }
                end += 1;
            }
            let last = lexed.tokens[end - 1];
            if lexed
                .tokens
                .get(end)
                .is_none_or(|next| next.line > last.end_line || next.is(";"))
            {
                lexed
                    .comments
                    .extend(lexed.tokens[index..end].iter().map(|string| Comment {
                        text: string.text,
                        line: string.line,
                        end_line: string.end_line,
                        doc: true,
                        trailing: false,
                    }));
                previous_line = last.end_line;
                index = end;
                continue;
            }
        }
        if line_start
            && brackets == 0
            && matches!(token.text, "def" | "class" | "async")
            && (token.text != "async" || lexed.tokens.get(index + 1).is_some_and(|t| t.is("def")))
        {
            header = Some(token.indent);
        }
        match token.text {
            "(" | "[" | "{" => brackets += 1,
            ")" | "]" | "}" => brackets = brackets.saturating_sub(1),
            ":" if brackets == 0 => {
                if let Some(indent) = header.take() {
                    suite = Some((token.line, indent));
                }
            }
            _ => {}
        }
        previous_line = token.end_line;
        lexed.tokens[retained] = token;
        retained += 1;
        index += 1;
    }
    lexed.tokens.truncate(retained);
    lexed.comments.sort_by_key(|comment| comment.line);
}

fn docstring(text: &str) -> bool {
    string_start(text).is_some_and(|start| !start.formatted && !start.bytes)
}
