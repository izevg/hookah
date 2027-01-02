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
    lexer.code(false, 0);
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
    fn code(&mut self, interpolation: bool, depth: usize) {
        let mut braces = 0;
        while let Some(byte) = self.scanner.first() {
            let input = self.scanner.rest();
            if byte.is_ascii_whitespace() {
                self.scanner.advance(1);
            } else if let Some((end, closed, doc)) = comment(input, self.language) {
                self.emit_comment(end, closed, doc);
            } else if self.language == Language::Node && byte == b'`' {
                self.template(depth);
                self.expression_start = false;
            } else if byte == b'<' && self.jsx && self.expression_start && jsx_open(input) {
                self.jsx_element(depth);
                self.expression_start = false;
            } else if let Some((end, closed)) = literal(input, self.language) {
                self.emit_literal(end, closed);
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
                self.word(&input[..n]);
            } else {
                let text = symbol(input);
                match (interpolation, text) {
                    (true, "{") => braces += 1,
                    (true, "}") if braces == 0 => {
                        self.scanner.token(1, symbol_class("}"));
                        return;
                    }
                    (true, "}") => braces -= 1,
                    _ => {}
                }
                self.punctuation(text);
            }
            debug_assert!(self.scanner.rest().len() < input.len());
        }
        if interpolation {
            self.scanner.lexed.incomplete = true;
        }
    }

    fn emit_comment(&mut self, end: usize, closed: bool, doc: bool) {
        self.scanner.lexed.incomplete |= !closed;
        self.scanner.comment(end, doc);
    }

    fn emit_literal(&mut self, end: usize, closed: bool) {
        self.scanner.lexed.incomplete |= !closed;
        self.scanner.token(end, TokenClass::LITERAL);
    }

    fn word(&mut self, word: &str) {
        self.scanner
            .token(word.len(), word_class(self.language, word));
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
                    self.code(true, depth + 1);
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
        self.scanner.token(end, TokenClass::LITERAL);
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
            if self.language == Language::Node && self.scanner.first() == Some(b'<') {
                self.jsx_type_args(depth);
            }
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
                let text = match byte {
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
                };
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

pub(super) fn comment(input: &str, language: Language) -> Option<(usize, bool, bool)> {
    if input.starts_with("//") {
        let end = input.find('\n').unwrap_or(input.len());
        let doc =
            input.starts_with("//!") || (input.starts_with("///") && !input.starts_with("////"));
        Some((end, true, doc))
    } else if input.starts_with("/*") {
        let (end, closed) = block_comment(input, language == Language::Rust);
        let doc =
            (input.starts_with("/**") && !input.starts_with("/***")) || input.starts_with("/*!");
        Some((end, closed, doc))
    } else {
        None
    }
}

fn block_comment(input: &str, nested: bool) -> (usize, bool) {
    let mut depth = 1;
    let mut at = 2;
    let bytes = input.as_bytes();
    while at + 1 < bytes.len() {
        let start = at;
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
        debug_assert!(at > start);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens<'a>(lexed: &Lexed<'a>) -> Vec<(&'a str, bool)> {
        lexed.tokens.iter().map(|t| (t.text, t.literal())).collect()
    }

    #[test]
    fn jsx_generic_type_arguments_preserve_tag_boundaries() {
        for source in [
            "export const X = () => <B<T> x={1} />;",
            "export const X = () => <A><B x={1} /></A>;",
            "export const X = () => <A><B<T> x={1} /></A>;",
            "export const X = () => <A><B<T>></B></A>;",
            "export const X = () => <A><B<Map<string, (v: number) => boolean>> x={1} /></A>;",
            r#"export const X = () => <B<{ key: ["<", `>`] /* > */ }> x={1} />;"#,
            "export const X = () => <B<Pick<T, keyof T> // >
> />;",
        ] {
            let result = lex(source, Language::Node, true);
            assert!(!result.incomplete, "{source}");
            assert!(result.tokens.last().is_some_and(|token| token.is(";")));
        }
        for source in [
            "export const X = () => <A><B<T",
            "<B<[x>> />",
            "<B<[1> />",
            "<B<(v: number> />",
            "<B<{key: number> />",
            "<B<'unclosed\n> />",
        ] {
            assert!(lex(source, Language::Node, true).incomplete, "{source}");
        }
    }

    #[test]
    fn jsx_generic_lexer_preserves_type_tokens_and_resumes_at_attributes() {
        let source = r#"<B<Map<string, (v: [1, '>', `>`]) => { key: number }> /* > */ > x={1} />"#;
        let result = lex(source, Language::Node, true);
        assert!(!result.incomplete);
        assert_eq!(
            tokens(&result),
            [
                ("<", false),
                ("B", false),
                ("<", false),
                ("Map", false),
                ("<", false),
                ("string", false),
                (",", false),
                ("(", false),
                ("v", false),
                (":", false),
                ("[", false),
                ("1", true),
                (",", false),
                ("'>'", true),
                (",", false),
                ("`>`", true),
                ("]", false),
                (")", false),
                ("=>", false),
                ("{", false),
                ("key", false),
                (":", false),
                ("number", false),
                ("}", false),
                (">", false),
                (">", false),
                ("x", false),
                ("=", false),
                ("{", false),
                ("1", true),
                ("}", false),
                ("/>", false),
            ]
        );
        assert_eq!(result.comments.len(), 1);
        assert_eq!(result.comments[0].text, "/* > */");
        let java = lex("<B<T> x={1} />", Language::Java, true);
        assert!(java.incomplete);
    }

    #[test]
    fn comments_preserve_documentation_flags_and_line_spans() {
        let source = concat!(
            "//! first\n",
            "/// second\n",
            "//// ordinary\n",
            "// ordinary\n",
            "let x = 1; /* outer\n  /* nested */ end */\n",
            "/** docs */ /*** ordinary */ /*! more */",
        );
        let result = lex(source, Language::Rust, false);
        assert!(!result.incomplete);
        assert_eq!(result.code_lines, [5]);
        assert_eq!(result.comment_lines, 7);
        let comments: Vec<_> = result
            .comments
            .iter()
            .map(|c| (c.text, c.line, c.end_line, c.doc, c.trailing))
            .collect();
        assert_eq!(
            comments,
            [
                ("//! first", 1, 1, true, false),
                ("/// second", 2, 2, true, false),
                ("//// ordinary", 3, 3, false, false),
                ("// ordinary", 4, 4, false, false),
                ("/* outer\n  /* nested */ end */", 5, 6, false, true),
                ("/** docs */", 7, 7, true, false),
                ("/*** ordinary */", 7, 7, false, false),
                ("/*! more */", 7, 7, true, false),
            ]
        );

        let result = lex("/* outer /* inner */ next", Language::Node, false);
        assert_eq!(result.comments[0].text, "/* outer /* inner */");
        assert_eq!(tokens(&result), [("next", false)]);
        assert!(!result.incomplete);
        for source in ["/*", "/*x", "/* outer /* nested */"] {
            let result = lex(source, Language::Rust, false);
            assert!(result.incomplete, "{source:?}");
            assert_eq!(result.comments[0].text, source);
        }
    }

    #[test]
    fn rust_literals_and_raw_identifiers_keep_prefixes_and_unicode() {
        let source = concat!(
            "r#type 'life 'é' '\\n' b'x' ",
            "r\"zero\" br#\"a\"b\"# cr##\"a\"#b\"## b\"byte\" c\"c string\" ",
            "\"first\nsecond\" r# '",
        );
        let result = lex(source, Language::Rust, false);
        assert!(!result.incomplete);
        assert_eq!(result.code_lines, [1, 2]);
        assert_eq!(
            tokens(&result),
            [
                ("r#type", false),
                ("'life", false),
                ("'é'", true),
                ("'\\n'", true),
                ("b'x'", true),
                ("r\"zero\"", true),
                ("br#\"a\"b\"#", true),
                ("cr##\"a\"#b\"##", true),
                ("b\"byte\"", true),
                ("c\"c string\"", true),
                ("\"first\nsecond\"", true),
                ("r", false),
                ("#", false),
                ("'", false),
            ]
        );
        assert!(result.tokens[0].ident());
        assert!(result.tokens[1].ident());
        for source in ["r##\"missing\"#", "br#\"missing", "\"missing"] {
            let result = lex(source, Language::Rust, false);
            assert!(result.incomplete);
            assert_eq!(tokens(&result), [(source, true)]);
        }
        let result = lex("r#type", Language::Java, false);
        assert_eq!(
            tokens(&result),
            [("r", false), ("#", false), ("type", false)]
        );
    }

    #[test]
    fn java_text_blocks_span_lines_and_unfinished_quotes_recover() {
        let result = lex(
            "\"\"\"\n// text\n\"\"\" \"line\nnext /* ok */",
            Language::Java,
            false,
        );
        assert!(result.incomplete);
        assert_eq!(
            tokens(&result),
            [
                ("\"\"\"\n// text\n\"\"\"", true),
                ("\"line", true),
                ("next", false),
            ]
        );
        assert_eq!(result.code_lines, [1, 2, 3, 4]);
        assert_eq!(result.comments.len(), 1);
        assert_eq!(result.comments[0].text, "/* ok */");
        assert_eq!(result.tokens[0].end_line, 3);
    }

    #[test]
    fn regex_requires_expression_context_and_stops_at_nonflags() {
        let result = lex(
            r"if (ok) /a\/b[//]/gi; (x) / y / z; [/(ab)/i, /c/2]",
            Language::Node,
            false,
        );
        assert!(!result.incomplete);
        assert!(result.comments.is_empty());
        let literals: Vec<_> = result
            .tokens
            .iter()
            .filter(|t| t.literal())
            .map(|t| t.text)
            .collect();
        assert_eq!(literals, [r"/a\/b[//]/gi", "/(ab)/i", "/c/", "2"]);
        assert_eq!(result.tokens.iter().filter(|t| t.is("/")).count(), 2);
        for input in ["/unfinished", "/a\nb/", "/a\rb/", "/[a/b"] {
            assert_eq!(regex_len(input), None, "{input:?}");
        }
        assert_eq!(regex_len(r"/a\[/u+"), Some(6));
        assert_eq!(regex_len(r"/[a\]/x]/g rest"), Some(10));
        assert_eq!(
            tokens(&lex("/x/", Language::Java, false)),
            [("/", false), ("x", false), ("/", false)]
        );
    }

    #[test]
    fn template_chunks_preserve_escape_and_interpolation_boundaries() {
        let source = concat!(
            "`cost $5 \\${raw} \\`tick ${",
            "{a: {b: 1}}.a",
            "}${/re/.test(x)}\nend` / 2",
        );
        let result = lex(source, Language::Node, false);
        assert!(!result.incomplete);
        assert_eq!(
            tokens(&result),
            [
                ("`cost $5 \\${raw} \\`tick ", true),
                ("${", false),
                ("{", false),
                ("a", false),
                (":", false),
                ("{", false),
                ("b", false),
                (":", false),
                ("1", true),
                ("}", false),
                ("}", false),
                (".", false),
                ("a", false),
                ("}", false),
                ("${", false),
                ("/re/", true),
                (".", false),
                ("test", false),
                ("(", false),
                ("x", false),
                (")", false),
                ("}", false),
                ("\nend`", true),
                ("/", false),
                ("2", true),
            ]
        );
        assert_eq!(result.code_lines, [1, 2]);
        for (source, last) in [
            ("`unfinished", "`unfinished"),
            ("`${x", "x"),
            ("`${x}", "}"),
            ("`${x}tail", "tail"),
        ] {
            let result = lex(source, Language::Node, false);
            assert!(result.incomplete, "{source:?}");
            assert_eq!(result.tokens.last().map(|t| t.text), Some(last));
            assert!(result.tokens.iter().all(|t| !t.text.is_empty()));
        }
    }

    #[test]
    fn jsx_children_attributes_and_closing_tags_use_exact_boundaries() {
        let source = "<><ns:panel-item data.$x='// text' value={/a/}>\n  <Leaf />é< 2{v}</ns:panel-item \n ></>";
        let result = lex(source, Language::Node, true);
        assert!(!result.incomplete);
        assert!(result.comments.is_empty());
        assert_eq!(
            tokens(&result),
            [
                ("<", false),
                (">", false),
                ("<", false),
                ("ns:panel-item", false),
                ("data.$x", false),
                ("=", false),
                ("'// text'", true),
                ("value", false),
                ("=", false),
                ("{", false),
                ("/a/", true),
                ("}", false),
                (">", false),
                ("<", false),
                ("Leaf", false),
                ("/>", false),
                ("é", true),
                ("< 2", true),
                ("{", false),
                ("v", false),
                ("}", false),
                ("</", false),
                ("ns:panel-item", false),
                (">", false),
                ("</", false),
                (">", false),
            ]
        );
        assert_eq!(result.code_lines, [1, 2, 3]);
        assert_eq!(result.tokens[23].line, 3);
    }

    #[test]
    fn jsx_reports_invalid_tags_and_recovers_after_a_mismatch() {
        for (source, last) in [
            ("<A></B>", ">"),
            ("<A></A x", "x"),
            ("<A attr=\"unfinished", "\"unfinished"),
            ("<A attr", "attr"),
            ("<A>unfinished", "unfinished"),
            ("<A>{", "{"),
            ("<A>{x", "x"),
        ] {
            let result = lex(source, Language::Node, true);
            assert!(result.incomplete, "{source:?}");
            assert_eq!(result.tokens.last().map(|t| t.text), Some(last));
        }
        let result = lex("<A></B>; <A></A>", Language::Node, true);
        assert!(result.incomplete);
        assert_eq!(result.tokens.last().map(|t| t.text), Some(">"));
    }

    #[test]
    fn jsx_disambiguates_tags_comparisons_and_ts_generics() {
        for input in ["<>", "<a>(hi)", "<Component >", "<a x", "<Leaf/>"] {
            assert!(jsx_open(input), "{input:?}");
        }
        for input in [
            "<",
            "<1",
            "<π>",
            "<T>(x)",
            "<T>   (x)",
            "<T extends X>",
            "<T const X>",
            "<A+>",
        ] {
            assert!(!jsx_open(input), "{input:?}");
        }
        let result = lex("a < b > c; <T>(x) => x", Language::Node, true);
        assert!(!result.incomplete);
        assert_eq!(result.tokens.iter().filter(|t| t.is("<")).count(), 2);
        let result = lex("<A/>", Language::Node, false);
        assert_eq!(
            tokens(&result),
            [("<", false), ("A", false), ("/", false), (">", false)]
        );
    }

    #[test]
    fn recursive_constructs_mark_the_exact_depth_limit_as_incomplete() {
        let template = |n: usize| format!("{}x{}", "`${".repeat(n), "}`".repeat(n));
        let jsx = |n: usize| format!("{}<B/>{}", "<A>".repeat(n), "</A>".repeat(n));
        for (source, jsx, incomplete) in [
            (template(128), false, false),
            (template(129), false, true),
            (jsx(127), true, false),
            (jsx(128), true, true),
            (
                format!("{}<A>{{`x`}}</A>{}", "<A>".repeat(127), "</A>".repeat(127)),
                true,
                true,
            ),
        ] {
            let result = lex(&source, Language::Node, jsx);
            assert_eq!(result.incomplete, incomplete, "{source:?}");
            assert!(result.tokens.iter().all(|t| !t.text.is_empty()));
        }
    }
}
