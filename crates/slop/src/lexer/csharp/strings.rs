use super::{Scanner, TokenClass, code, symbol_class};

enum Style {
    Regular,
    Verbatim,
    Raw,
}

struct StringStart<'a> {
    delimiter: &'a str,
    braces: usize,
    style: Style,
    prefix: usize,
}

impl<'a> StringStart<'a> {
    fn parse(input: &'a str) -> Option<Self> {
        let rest = input.strip_prefix('@').unwrap_or(input);
        let quotes = rest.trim_start_matches('$');
        let braces = rest.len() - quotes.len();
        let quotes = quotes.strip_prefix('@').unwrap_or(quotes);
        let verbatim = input.starts_with('@') || input.starts_with("$@");
        let (style, delimiter) = match quotes.as_bytes() {
            [b'"', ..] if verbatim => (Style::Verbatim, "\""),
            [b'"', b'"', b'"', ..] => {
                let end = quotes.find(|c| c != '"').unwrap_or(quotes.len());
                (Style::Raw, &quotes[..end])
            }
            [b'"', ..] => (Style::Regular, "\""),
            _ => return None,
        };
        Some(Self {
            delimiter,
            braces,
            style,
            prefix: input.len() - quotes.len() + delimiter.len(),
        })
    }

    fn chunk(&self, input: &str) -> Chunk {
        let mut rest = input;
        while let Some(c) = rest.chars().next() {
            let tail = &rest[c.len_utf8()..];
            match (&self.style, c) {
                (Style::Verbatim, '"') if tail.starts_with('"') => rest = &tail[1..],
                (_, '"') if rest.starts_with(self.delimiter) => {
                    return Chunk::Closed(input.len() - rest.len() + self.delimiter.len());
                }
                (Style::Regular, '\\') => {
                    rest = tail
                        .chars()
                        .next()
                        .map_or(tail, |next| &tail[next.len_utf8()..]);
                }
                (Style::Regular, '\n') => break,
                (_, '{') => {
                    let after = rest.trim_start_matches('{');
                    if self.opens_hole(rest.len() - after.len()) {
                        return Chunk::Hole(input.len() - after.len() - self.braces);
                    }
                    rest = after;
                }
                _ => rest = tail,
            }
        }
        Chunk::Unclosed(input.len() - rest.len())
    }

    fn opens_hole(&self, width: usize) -> bool {
        match (&self.style, self.braces) {
            (_, 0) => false,
            (Style::Raw, braces) => width >= braces,
            _ => width % 2 == 1,
        }
    }
}

enum Chunk {
    Closed(usize),
    Hole(usize),
    Unclosed(usize),
}

pub(super) fn scan(scanner: &mut Scanner<'_>, depth: usize) -> bool {
    let Some(start) = StringStart::parse(scanner.rest()) else {
        return false;
    };
    let mut prefix = start.prefix;
    for _ in scanner.rest().bytes() {
        let input = scanner.rest();
        match start.chunk(&input[prefix..]) {
            Chunk::Closed(n) => {
                scanner.token(prefix + n, TokenClass::LITERAL);
                break;
            }
            Chunk::Unclosed(n) => {
                literal(scanner, prefix + n);
                scanner.lexed.incomplete = true;
                break;
            }
            Chunk::Hole(n) => {
                if depth == 64 {
                    scanner.lexed.incomplete = true;
                    scanner.token(input.len(), TokenClass::LITERAL);
                    break;
                }
                literal(scanner, prefix + n);
                scanner.token_with_logical(
                    start.braces,
                    symbol_class("${"),
                    Some("${".into()),
                    false,
                );
                code(scanner, start.braces, depth + 1);
                prefix = 0;
            }
        }
    }
    true
}

fn literal(scanner: &mut Scanner<'_>, len: usize) {
    if len != 0 {
        scanner.token(len, TokenClass::LITERAL);
    }
}

pub(super) fn close_hole(scanner: &mut Scanner<'_>, braces: usize) -> bool {
    let input = scanner.rest();
    let format = input.starts_with(':') && !input.starts_with("::");
    if format {
        scanner.token(input.find('}').unwrap_or(input.len()), TokenClass::LITERAL);
    }
    if scanner
        .rest()
        .as_bytes()
        .get(..braces)
        .is_some_and(|end| end.iter().all(|&b| b == b'}'))
    {
        scanner.token_with_logical(braces, symbol_class("}"), Some("}".into()), false);
        return true;
    }
    scanner.lexed.incomplete |= format;
    format
}
