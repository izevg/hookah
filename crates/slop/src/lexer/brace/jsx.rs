use super::{
    BraceLexer, Language, TokenClass, comment, literal, number_len, symbol, symbol_class,
    word_class, word_len,
};

impl BraceLexer<'_> {
    pub(super) fn jsx_element(&mut self, depth: usize) {
        if self.depth_limit(depth) {
            return;
        }
        self.scanner.token(1, symbol_class("<"));
        let name = self.scanner.rest();
        let name = &name[..jsx_name_len(name)];
        if !name.is_empty() {
            self.scanner.token(name.len(), TokenClass::IDENT);
            if self.language == Language::Node && self.scanner.first() == Some(b'<') {
                self.jsx_type_args(depth);
            }
        }
        self.jsx_attributes(name, depth);
    }

    fn jsx_attributes(&mut self, name: &str, depth: usize) {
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
            debug_assert!(self.scanner.rest().len() < input.len());
        }
        self.scanner.lexed.incomplete = true;
    }

    fn jsx_type_args(&mut self, depth: usize) {
        let mut delimiters = Vec::new();
        while let Some(byte) = self.scanner.first() {
            let input = self.scanner.rest();
            if byte.is_ascii_whitespace() {
                self.scanner.advance(1);
            } else if let Some((end, closed, doc)) = comment(input, self.language) {
                self.emit_comment(end, closed, doc);
            } else if byte == b'`' {
                self.template(depth);
            } else if let Some((end, closed)) = literal(input, self.language) {
                self.emit_literal(end, closed);
            } else if byte.is_ascii_digit() {
                self.scanner.token(number_len(input), TokenClass::LITERAL);
            } else if let n @ 1.. = word_len(input) {
                let word = &input[..n];
                self.scanner.token(n, word_class(self.language, word));
            } else {
                let text = type_symbol(input, byte, &mut delimiters);
                self.scanner.token(text.len(), symbol_class(text));
            }
            debug_assert!(self.scanner.rest().len() < input.len());
            if delimiters.is_empty() {
                return;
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
            debug_assert!(self.scanner.rest().len() < input.len());
        }
        self.scanner.lexed.incomplete = true;
    }

    fn jsx_expression(&mut self, depth: usize) {
        if !self.depth_limit(depth) {
            self.scanner.token(1, symbol_class("{"));
            self.expression_start = true;
            self.code(true, depth + 1);
        }
    }
}

pub(super) fn jsx_open(input: &str) -> bool {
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
    rest[len..].starts_with('<')
        || rest[len..].starts_with(char::is_whitespace)
        || tail.starts_with("/>")
}

fn jsx_name_len(input: &str) -> usize {
    input
        .bytes()
        .take_while(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'-' | b'.' | b':')
        })
        .count()
}

fn type_symbol<'a>(input: &'a str, byte: u8, delimiters: &mut Vec<u8>) -> &'a str {
    match byte {
        b'<' => {
            delimiters.push(b'>');
            "<"
        }
        b'(' | b'{' | b'[' => {
            delimiters.push(match byte {
                b'(' => b')',
                b'{' => b'}',
                _ => b']',
            });
            &input[..1]
        }
        b'>' | b')' | b'}' | b']' if delimiters.last() == Some(&byte) => {
            delimiters.pop();
            &input[..1]
        }
        // The arrow is one token, so its '>' cannot close the type arguments.
        _ => symbol(input),
    }
}
