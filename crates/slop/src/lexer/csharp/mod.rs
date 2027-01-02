//! C# strings alternate literal chunks with ordinary code inside interpolation holes.

use super::{
    Language, Lexed, Scanner, TokenClass, brace, number_len, quoted, symbol, symbol_class, word_len,
};

mod strings;
#[cfg(test)]
mod tests;

pub(super) fn lex(source: &str) -> Lexed<'_> {
    let mut scanner = Scanner::new(source);
    code(&mut scanner, 0, 0);
    scanner.finish()
}

fn code(scanner: &mut Scanner<'_>, braces: usize, depth: usize) {
    let mut groups = 0usize;
    // Every token consumes at least one byte, including inside nested holes.
    for _ in scanner.rest().bytes() {
        let Some(byte) = scanner.first() else { break };
        let input = scanner.rest();
        if byte.is_ascii_whitespace() {
            scanner.advance(1);
            continue;
        }
        if braces != 0 && groups == 0 && strings::close_hole(scanner, braces) {
            return;
        }
        match byte {
            b'(' | b'[' | b'{' => groups += 1,
            b')' | b']' | b'}' => groups = groups.saturating_sub(1),
            _ => {}
        }
        token(scanner, byte, depth);
        debug_assert!(scanner.rest().len() < input.len());
    }
}

fn token(scanner: &mut Scanner<'_>, byte: u8, depth: usize) {
    let input = scanner.rest();
    match byte {
        b'#' => {
            let line = input.lines().next().unwrap_or(input);
            scanner.token_with_logical(line.len(), symbol_class("#"), None, true);
        }
        b'/' if let Some((len, closed, doc)) = brace::comment(input, Language::CSharp) => {
            scanner.lexed.incomplete |= !closed;
            scanner.comment(len, doc);
        }
        b'\'' => {
            let (len, closed) = quoted(input, "'", false);
            scanner.lexed.incomplete |= !closed;
            scanner.token(len, TokenClass::LITERAL);
        }
        b'"' | b'$' | b'@' if strings::scan(scanner, depth) => {}
        b'@' => scanner.token(1 + word_len(&input[1..]), TokenClass::IDENT),
        b'0'..=b'9' => scanner.token(number_len(input), TokenClass::LITERAL),
        _ => word_or_symbol(scanner, input),
    }
}

fn word_or_symbol(scanner: &mut Scanner<'_>, input: &str) {
    let len = word_len(input);
    if len == 0 {
        let op = symbol(input);
        scanner.token(op.len(), symbol_class(op));
    } else {
        scanner.token(len, super::word_class(Language::CSharp, &input[..len]));
    }
}

const KEYWORDS: &[&str] = &[
    "abstract",
    "add",
    "alias",
    "allows",
    "and",
    "as",
    "ascending",
    "async",
    "await",
    "base",
    "bool",
    "break",
    "by",
    "byte",
    "case",
    "catch",
    "char",
    "checked",
    "class",
    "const",
    "continue",
    "decimal",
    "default",
    "delegate",
    "descending",
    "do",
    "double",
    "dynamic",
    "else",
    "enum",
    "equals",
    "event",
    "explicit",
    "extension",
    "extern",
    "field",
    "file",
    "finally",
    "fixed",
    "float",
    "for",
    "foreach",
    "from",
    "get",
    "global",
    "goto",
    "group",
    "if",
    "implicit",
    "in",
    "init",
    "int",
    "interface",
    "internal",
    "into",
    "is",
    "join",
    "let",
    "lock",
    "long",
    "managed",
    "nameof",
    "namespace",
    "new",
    "nint",
    "not",
    "notnull",
    "nuint",
    "object",
    "on",
    "operator",
    "or",
    "orderby",
    "out",
    "override",
    "params",
    "partial",
    "private",
    "protected",
    "public",
    "readonly",
    "record",
    "ref",
    "remove",
    "required",
    "return",
    "sbyte",
    "scoped",
    "sealed",
    "select",
    "set",
    "short",
    "sizeof",
    "stackalloc",
    "static",
    "string",
    "struct",
    "switch",
    "this",
    "throw",
    "try",
    "typeof",
    "uint",
    "ulong",
    "unchecked",
    "unmanaged",
    "unsafe",
    "ushort",
    "using",
    "value",
    "var",
    "virtual",
    "void",
    "volatile",
    "when",
    "where",
    "while",
    "with",
    "yield",
];

pub(super) fn word_class(word: &str) -> TokenClass {
    match word {
        "true" | "false" | "null" => TokenClass::LITERAL,
        _ => KEYWORDS
            .binary_search(&word)
            .map_or(TokenClass::IDENT, TokenClass::keyword),
    }
}
