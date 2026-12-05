use super::{
    Language, Lexed, Scanner, TokenClass, number_len, quoted, symbol, symbol_class, word_class,
    word_len,
};

pub(super) fn lex(source: &str, language: Language, jsx: bool) -> Lexed<'_> {
    let mut lexer = BraceLexer {
        scanner: Scanner::new(source),
        language,
        jsx,
        expression_start: true,
        parens: Vec::new(),
    };
    lexer.code(None, 0);
    lexer.scanner.finish()
}

struct BraceLexer<'a> {
    scanner: Scanner<'a>,
    language: Language,
    jsx: bool,
    expression_start: bool,
    parens: Vec<bool>,
}

impl BraceLexer<'_> {
    fn code(&mut self, interpolation: Option<()>, depth: usize) {
        let mut braces = 0;
        while let Some(byte) = self.scanner.first() {
            let input = self.scanner.rest();
            if byte.is_ascii_whitespace() {
                self.scanner.advance(1);
            } else if input.starts_with("//") {
                let end = input.find('\n').unwrap_or(input.len());
                let doc = input.starts_with("//!")
                    || (input.starts_with("///") && !input.starts_with("////"));
                self.scanner.comment(end, doc);
            } else if input.starts_with("/*") {
                let (end, closed) = block_comment(input, self.language == Language::Rust);
                self.scanner.lexed.incomplete |= !closed;
                self.scanner.comment(
                    end,
                    (input.starts_with("/**") && !input.starts_with("/***"))
                        || input.starts_with("/*!"),
                );
            } else if self.language == Language::Node && byte == b'`' {
                self.template(depth);
                self.expression_start = false;
            } else if byte == b'<' && self.jsx && self.expression_start && jsx_open(input) {
                self.jsx_element(depth);
                self.expression_start = false;
            } else if let Some((end, closed)) = literal(input, self.language) {
                self.scanner.lexed.incomplete |= !closed;
                self.scanner.token(end, TokenClass::LITERAL);
                self.expression_start = false;
            } else if byte == b'/'
                && self.language == Language::Node
                && self.expression_start
                && let Some(end) = regex_len(input)
            {
                self.scanner.token(end, TokenClass::LITERAL);
                self.expression_start = false;
            } else if byte.is_ascii_digit() {
                self.scanner.token(number_len(input), TokenClass::LITERAL);
                self.expression_start = false;
            } else if let Some(end) = rust_identifier(input, self.language) {
                self.scanner.token(end, TokenClass::IDENT);
                self.expression_start = false;
            } else if let n @ 1.. = word_len(input) {
                let word = &input[..n];
                self.scanner.token(n, word_class(self.language, word));
                self.expression_start = matches!(
                    word,
                    "return"
                        | "throw"
                        | "yield"
                        | "await"
                        | "case"
                        | "typeof"
                        | "void"
                        | "delete"
                        | "in"
                        | "of"
                        | "else"
                        | "do"
                        | "instanceof"
                );
            } else {
                let text = symbol(input);
                if interpolation.is_some() {
                    match text {
                        "{" => braces += 1,
                        "}" if braces == 0 => {
                            self.scanner.token(1, symbol_class("}"));
                            return;
                        }
                        "}" => braces -= 1,
                        _ => {}
                    }
                }
                self.punctuation(text);
            }
        }
        self.scanner.lexed.incomplete |= interpolation.is_some();
    }

    fn punctuation(&mut self, text: &str) {
        let previous = self.scanner.lexed.tokens.last().map(|t| t.text);
        self.expression_start = match text {
            "(" => {
                let control = matches!(
                    previous,
                    Some("if" | "for" | "while" | "switch" | "with" | "catch")
                );
                self.parens.push(control);
                true
            }
            ")" => self.parens.pop().unwrap_or(false),
            "[" | "{" | "," | ";" | ":" | "?" | "=" | "=>" | "!" | "~" | "+" | "-" | "*" | "/"
            | "%" | "&" | "|" | "^" | "&&" | "||" | "??" | "==" | "!=" | "===" | "!==" | "<="
            | ">=" | "<" | ">" | "??=" | "||=" | "&&=" => true,
            _ => false,
        };
        self.scanner.token(text.len(), symbol_class(text));
    }

    fn template(&mut self, depth: usize) {
        if self.depth_limit(depth) {
            return;
        }
        let mut prefix = 1;
        loop {
            let input = self.scanner.rest();
            let (end, marker) = template_chunk(&input[prefix..]);
            let end = end + prefix;
            match marker {
                Some(b'`') => {
                    self.scanner.token(end + 1, TokenClass::LITERAL);
                    return;
                }
                Some(b'$') => {
                    if end > 0 {
                        self.scanner.token(end, TokenClass::LITERAL);
                    }
                    self.scanner.token(2, symbol_class("${"));
                    self.expression_start = true;
                    self.code(Some(()), depth + 1);
                    prefix = 0;
                }
                _ => {
                    if end > 0 {
                        self.scanner.token(end, TokenClass::LITERAL);
                    }
                    self.scanner.lexed.incomplete = true;
                    return;
                }
            }
        }
    }

    fn depth_limit(&mut self, depth: usize) -> bool {
        if depth < 128 {
            return false;
        }
        let end = self.scanner.rest().len();
        if end > 0 {
            self.scanner.token(end, TokenClass::LITERAL);
        }
        self.scanner.lexed.incomplete = true;
        true
    }

    fn jsx_element(&mut self, depth: usize) {
        if self.depth_limit(depth) {
            return;
        }
        self.scanner.token(1, symbol_class("<"));
        let name = self.scanner.rest();
        let name = &name[..jsx_name_len(name)];
        if !name.is_empty() {
            self.scanner.token(name.len(), TokenClass::IDENT);
        }
        while let Some(byte) = self.scanner.first() {
            let input = self.scanner.rest();
            if input.starts_with("/>") {
                self.scanner.token(2, symbol_class("/>"));
                return;
            }
            match byte {
                b'>' => {
                    self.scanner.token(1, symbol_class(">"));
                    self.jsx_children(name, depth);
                    return;
                }
                b'{' => self.jsx_expression(depth),
                b'"' | b'\'' => {
                    let quote = &input[..1];
                    let end = input[1..].find(quote).map(|offset| offset + 2);
                    self.scanner.lexed.incomplete |= end.is_none();
                    self.scanner
                        .token(end.unwrap_or(input.len()), TokenClass::LITERAL);
                }
                _ if byte.is_ascii_whitespace() => self.scanner.advance(1),
                _ => {
                    let len = jsx_name_len(input);
                    if len > 0 {
                        self.scanner.token(len, TokenClass::IDENT);
                    } else {
                        let text = symbol(input);
                        self.scanner.token(text.len(), symbol_class(text));
                    }
                }
            }
        }
        self.scanner.lexed.incomplete = true;
    }

    fn jsx_children(&mut self, name: &str, depth: usize) {
        while let Some(byte) = self.scanner.first() {
            let input = self.scanner.rest();
            if let Some(closing) = input.strip_prefix("</") {
                let len = jsx_name_len(closing);
                self.scanner.lexed.incomplete |= &closing[..len] != name;
                self.scanner.token(2, symbol_class("</"));
                if len > 0 {
                    self.scanner.token(len, TokenClass::IDENT);
                }
                let end = self.scanner.rest();
                let tail = end.trim_start_matches(char::is_whitespace);
                self.scanner.advance(end.len() - tail.len());
                if tail.starts_with('>') {
                    self.scanner.token(1, symbol_class(">"));
                } else {
                    self.scanner.lexed.incomplete = true;
                }
                return;
            }
            match byte {
                b'{' => self.jsx_expression(depth),
                b'<' if jsx_open(input) => self.jsx_element(depth + 1),
                _ => {
                    let first = input.chars().next().map_or(1, char::len_utf8);
                    let len = input[first..]
                        .find(['{', '<'])
                        .map_or(input.len(), |end| end + first);
                    if input[..len].chars().all(char::is_whitespace) {
                        self.scanner.advance(len);
                    } else {
                        self.scanner.token(len, TokenClass::LITERAL);
                    }
                }
            }
        }
        self.scanner.lexed.incomplete = true;
    }

    fn jsx_expression(&mut self, depth: usize) {
        if !self.depth_limit(depth) {
            self.scanner.token(1, symbol_class("{"));
            self.expression_start = true;
            self.code(Some(()), depth + 1);
        }
    }
}

fn jsx_open(input: &str) -> bool {
    let rest = &input[1..];
    if rest.starts_with('>') {
        return true;
    }
    if rest
        .as_bytes()
        .first()
        .is_none_or(|byte| !byte.is_ascii_alphabetic())
    {
        return false;
    }
    let len = jsx_name_len(rest);
    let tail = rest[len..].trim_start();
    if tail.starts_with("extends ") || tail.starts_with("const ") {
        return false;
    }
    if let Some(next) = tail.strip_prefix('>') {
        return !rest[..len].chars().next().is_some_and(char::is_uppercase)
            || !next.trim_start().starts_with('(');
    }
    rest[len..].starts_with(char::is_whitespace) || tail.starts_with("/>")
}

fn jsx_name_len(input: &str) -> usize {
    input
        .bytes()
        .take_while(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'-' | b'.' | b':')
        })
        .count()
}

fn template_chunk(input: &str) -> (usize, Option<u8>) {
    let mut escaped = false;
    for (index, byte) in input.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'`' || (byte == b'$' && input.as_bytes().get(index + 1) == Some(&b'{')) {
            return (index, Some(byte));
        }
    }
    (input.len(), None)
}

fn block_comment(input: &str, nested: bool) -> (usize, bool) {
    let mut depth = 1;
    let mut at = 2;
    let bytes = input.as_bytes();
    while at + 1 < bytes.len() {
        match &bytes[at..at + 2] {
            b"/*" if nested => {
                depth += 1;
                at += 2;
            }
            b"*/" => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return (at, true);
                }
            }
            _ => at += 1,
        }
    }
    (input.len(), false)
}

fn literal(input: &str, language: Language) -> Option<(usize, bool)> {
    if language == Language::Rust {
        let rest = input
            .strip_prefix('b')
            .or_else(|| input.strip_prefix('c'))
            .unwrap_or(input);
        let prefix = input.len() - rest.len();
        if let Some(raw) = rest.strip_prefix('r') {
            let hashes = raw.bytes().take_while(|&byte| byte == b'#').count();
            if raw.as_bytes().get(hashes) == Some(&b'"') {
                let content = &raw[hashes + 1..];
                for (offset, _) in content.match_indices('"') {
                    if content.as_bytes().get(offset + 1..offset + 1 + hashes)
                        == Some(&raw.as_bytes()[..hashes])
                    {
                        return Some((prefix + hashes + 2 + offset + hashes + 1, true));
                    }
                }
                return Some((input.len(), false));
            }
        }
        if rest.starts_with('\'') && !rust_char(rest) {
            return None;
        }
        return ordinary_literal(rest, language).map(|(end, closed)| (prefix + end, closed));
    }
    ordinary_literal(input, language)
}

fn ordinary_literal(input: &str, language: Language) -> Option<(usize, bool)> {
    match input.as_bytes().first()? {
        b'"' if language == Language::Java && input.starts_with("\"\"\"") => {
            Some(quoted(input, "\"\"\"", true))
        }
        b'"' => Some(quoted(input, "\"", language == Language::Rust)),
        b'\'' => Some(quoted(input, "'", false)),
        _ => None,
    }
}

fn rust_char(input: &str) -> bool {
    let content = &input[1..];
    let Some(first) = content.chars().next() else {
        return false;
    };
    first == '\\' || content[first.len_utf8()..].starts_with('\'')
}

fn rust_identifier(input: &str, language: Language) -> Option<usize> {
    if language != Language::Rust {
        return None;
    }
    let rest = input
        .strip_prefix("r#")
        .or_else(|| input.strip_prefix('\''))?;
    let n = word_len(rest);
    (n > 0).then_some(input.len() - rest.len() + n)
}

fn regex_len(input: &str) -> Option<usize> {
    let mut escaped = false;
    let mut class = false;
    for (index, byte) in input.bytes().enumerate().skip(1) {
        if matches!(byte, b'\r' | b'\n') {
            return None;
        }
        if escaped {
            escaped = false;
        } else {
            match byte {
                b'\\' => escaped = true,
                b'[' => class = true,
                b']' => class = false,
                b'/' if !class => {
                    let flags = input[index + 1..]
                        .bytes()
                        .take_while(u8::is_ascii_alphabetic)
                        .count();
                    return Some(index + 1 + flags);
                }
                _ => {}
            }
        }
    }
    None
}
