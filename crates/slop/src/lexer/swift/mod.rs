//! Swift lexical boundaries, including nested comments and interpolation expressions.

mod strings;
#[cfg(test)]
mod tests;

use super::{
    Language, Lexed, Scanner, TokenClass, brace, number_len, symbol, symbol_class,
    word_class as classify, word_len,
};

pub(super) fn lex(source: &str) -> Lexed<'_> {
    let mut scanner = Scanner::new(source);
    code(&mut scanner, 0);
    scanner.finish()
}

// An interpolation starts on its opening parenthesis. Emit both delimiters so
// commas and branches inside it belong to the expression, even in defaults.
fn code(scanner: &mut Scanner<'_>, depth: usize) {
    let mut parens = 0usize;
    for _ in scanner.rest().bytes() {
        let Some(byte) = scanner.first() else { break };
        match byte {
            b if b.is_ascii_whitespace() => {
                scanner.advance(1);
                continue;
            }
            b'(' => parens += 1,
            b')' => parens = parens.saturating_sub(1),
            _ => {}
        }
        token(scanner, byte, depth);
        if depth != 0 && parens == 0 {
            return;
        }
    }
}

fn token(scanner: &mut Scanner<'_>, byte: u8, depth: usize) {
    let input = scanner.rest();
    match byte {
        b'/' => slash(scanner),
        b'"' | b'#' if strings::scan(scanner, depth) => {}
        b'#' => pound(scanner),
        b'@' => scanner.token(1 + word_len(&input[1..]), TokenClass::IDENT),
        b'`' => escaped_identifier(scanner),
        b'0'..=b'9' => scanner.token(number_len(input), TokenClass::LITERAL),
        _ => word_or_symbol(scanner, input),
    }
}

fn escaped_identifier(scanner: &mut Scanner<'_>) {
    let input = scanner.rest();
    let line = input.lines().next().unwrap_or(input);
    let len = match line[1..].find('`') {
        Some(at) => at + 2,
        None => {
            scanner.lexed.incomplete = true;
            line.len()
        }
    };
    scanner.token(len, TokenClass::IDENT);
}

fn word_or_symbol(scanner: &mut Scanner<'_>, input: &str) {
    let len = word_len(input);
    if len == 0 {
        let op = symbol(input);
        scanner.token(op.len(), symbol_class(op));
    } else {
        scanner.token(len, classify(Language::Swift, &input[..len]));
    }
}

fn pound(scanner: &mut Scanner<'_>) {
    let input = scanner.rest();
    let hashes = input.trim_start_matches('#');
    let len = input.len() - hashes.len() + word_len(hashes);
    match &input[..len] {
        "#if" | "#elseif" | "#else" | "#endif" | "#sourceLocation" | "#warning" | "#error" => {
            let line = input.lines().next().unwrap_or(input);
            scanner.token_with_logical(line.len(), symbol_class("#"), None, true);
        }
        _ => scanner.token(len, symbol_class("#")),
    }
}

fn slash(scanner: &mut Scanner<'_>) {
    let input = scanner.rest();
    if input.starts_with("/*") {
        block_comment(scanner);
    } else if let Some((len, _, doc)) = brace::comment(input, Language::Swift) {
        scanner.comment(len, doc);
    } else {
        word_or_symbol(scanner, input);
    }
}

fn block_comment(scanner: &mut Scanner<'_>) {
    let input = scanner.rest();
    let mut rest = &input[2..];
    let mut depth = 1u8;
    let doc = input
        .strip_prefix("/**")
        .is_some_and(|after| !after.starts_with(['*', '/']));
    while let Some(ch) = rest.chars().next() {
        if let Some(next) = rest.strip_prefix("/*") {
            let Some(nested) = depth.checked_add(1) else {
                break;
            };
            depth = nested;
            rest = next;
        } else if let Some(next) = rest.strip_prefix("*/") {
            depth -= 1;
            rest = next;
            if depth == 0 {
                scanner.comment(input.len() - rest.len(), doc);
                return;
            }
        } else {
            rest = &rest[ch.len_utf8()..];
        }
    }
    scanner.lexed.incomplete = true;
    scanner.comment(input.len(), doc);
}

const KEYWORDS: &[&str] = &[
    "Any",
    "Protocol",
    "Self",
    "Type",
    "_",
    "actor",
    "any",
    "as",
    "associatedtype",
    "async",
    "await",
    "borrowing",
    "break",
    "case",
    "catch",
    "class",
    "consuming",
    "continue",
    "convenience",
    "copy",
    "default",
    "defer",
    "deinit",
    "didSet",
    "distributed",
    "do",
    "dynamic",
    "each",
    "else",
    "enum",
    "extension",
    "fallthrough",
    "fileprivate",
    "final",
    "for",
    "func",
    "get",
    "guard",
    "if",
    "import",
    "in",
    "indirect",
    "infix",
    "init",
    "inout",
    "internal",
    "is",
    "isolated",
    "lazy",
    "let",
    "macro",
    "mutating",
    "nonisolated",
    "nonmutating",
    "open",
    "operator",
    "optional",
    "override",
    "package",
    "postfix",
    "precedencegroup",
    "prefix",
    "private",
    "protocol",
    "public",
    "repeat",
    "required",
    "rethrows",
    "return",
    "self",
    "set",
    "some",
    "static",
    "struct",
    "subscript",
    "super",
    "switch",
    "throw",
    "throws",
    "try",
    "typealias",
    "unowned",
    "var",
    "weak",
    "where",
    "while",
    "willSet",
];

pub(super) fn word_class(word: &str) -> TokenClass {
    match word {
        "true" | "false" | "nil" => TokenClass::LITERAL,
        _ => KEYWORDS
            .binary_search(&word)
            .map_or(TokenClass::IDENT, TokenClass::keyword),
    }
}
