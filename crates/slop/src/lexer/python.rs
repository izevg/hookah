use super::types::{Comment, Token};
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
        } else if byte.is_ascii_whitespace() {
            if at_line_start {
                scanner.indent = match byte {
                    b'\t' => (scanner.indent / 8 + 1) * 8,
                    0x0c => 0,
                    _ => scanner.indent + 1,
                };
            }
            scanner.advance(1);
        } else {
            at_line_start = false;
            scan_token(&mut scanner, byte);
        }
        debug_assert!(scanner.rest().len() < input.len());
    }
    separate_docstrings(&mut scanner.lexed);
    scanner.finish()
}

fn scan_token(scanner: &mut Scanner<'_>, byte: u8) {
    let input = scanner.rest();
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
    formatted_end(input, string, depth)
}

fn formatted_end(input: &str, string: StringStart, depth: usize) -> (usize, bool) {
    let rest = &input[string.prefix..];
    let multiline = string.delimiter.len() == 3;
    let bytes = rest.as_bytes();
    let mut at = string.delimiter.len();
    while at < bytes.len() {
        if bytes[at..].starts_with(string.delimiter.as_bytes()) {
            return (string.prefix + at + string.delimiter.len(), true);
        }
        let start = at;
        match bytes[at] {
            b'\n' if !multiline => return (string.prefix + at, false),
            b'\\' if matches!(bytes.get(at + 1), Some(b'\'' | b'"' | b'\\' | b'\n')) => at += 2,
            b'{' if bytes.get(at + 1) == Some(&b'{') => at += 2,
            b'{' => at += 1 + interpolation_end(&rest[at + 1..], depth + 1),
            _ => at += 1,
        }
        debug_assert!(at > start);
    }
    (input.len(), false)
}

fn interpolation_end(input: &str, depth: usize) -> usize {
    let mut braces = 0;
    let mut at = 0;
    while at < input.len() {
        let start = at;
        let rest = &input[at..];
        if let Some(string) = string_start(rest) {
            at += string_end(rest, string, depth).0;
        } else if rest.starts_with('#') {
            at += rest.find('\n').unwrap_or(rest.len());
        } else {
            match rest.as_bytes()[0] {
                b'{' => braces += 1,
                b'}' if braces == 0 => return at + 1,
                b'}' => braces -= 1,
                _ => {}
            }
            at += rest.chars().next().map_or(1, char::len_utf8);
        }
        debug_assert!(at > start);
    }
    input.len()
}

fn separate_docstrings(lexed: &mut Lexed<'_>) {
    let mut suite = Some((0, 0));
    let mut header = SuiteHeader::default();
    let mut previous_line = 0;
    let mut resume = 0;
    let mut retained = 0;
    for index in 0..lexed.tokens.len() {
        if index < resume {
            continue;
        }
        let token = &lexed.tokens[index];
        if let Some(len) = suite
            .take()
            .and_then(|suite| suite_docstring(&lexed.tokens[index..], suite))
        {
            let end = index + len;
            lexed
                .comments
                .extend(lexed.tokens[index..end].iter().map(|string| Comment {
                    text: string.text,
                    start_byte: string.start_byte,
                    line: string.line,
                    end_line: string.end_line,
                    doc: true,
                    trailing: false,
                }));
            previous_line = lexed.tokens[end - 1].end_line;
            resume = end;
            continue;
        }
        suite = header.observe(&lexed.tokens[index..], previous_line);
        previous_line = token.end_line;
        if retained != index {
            lexed.tokens.swap(retained, index);
        }
        retained += 1;
    }
    lexed.tokens.truncate(retained);
    lexed.comments.sort_by_key(|comment| comment.line);
}

#[derive(Default)]
struct SuiteHeader {
    indent: Option<u32>,
    brackets: u32,
}

impl SuiteHeader {
    fn observe(&mut self, tokens: &[Token<'_>], previous_line: u32) -> Option<(u32, u32)> {
        let token = &tokens[0];
        if previous_line < token.line && self.brackets == 0 && is_suite_header(tokens) {
            self.indent = Some(token.indent);
        }
        match token.text {
            "(" | "[" | "{" => self.brackets += 1,
            ")" | "]" | "}" => self.brackets = self.brackets.saturating_sub(1),
            ":" if self.brackets == 0 => {
                return self.indent.take().map(|indent| (token.line, indent));
            }
            _ => {}
        }

        None
    }
}

fn suite_docstring(tokens: &[Token<'_>], (line, indent): (u32, u32)) -> Option<usize> {
    let token = &tokens[0];
    if line == 0 || token.line == line || token.indent > indent {
        docstring_len(tokens)
    } else {
        None
    }
}

fn is_suite_header(tokens: &[Token<'_>]) -> bool {
    match tokens[0].text {
        "def" | "class" => true,
        "async" => tokens.get(1).is_some_and(|t| t.is("def")),
        _ => false,
    }
}

fn docstring_len(tokens: &[Token<'_>]) -> Option<usize> {
    if !docstring(tokens.first()?.text) {
        return None;
    }
    let len = 1 + tokens
        .windows(2)
        .take_while(|pair| pair[0].end_line == pair[1].line && docstring(pair[1].text))
        .count();
    let last = &tokens[len - 1];
    tokens
        .get(len)
        .is_none_or(|next| next.line > last.end_line || next.is(";"))
        .then_some(len)
}

fn docstring(text: &str) -> bool {
    string_start(text).is_some_and(|start| !start.formatted && !start.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_string(input: &str, depth: usize) -> (usize, bool) {
        let Some(start) = string_start(input) else {
            panic!("expected a string prefix in {input:?}");
        };
        string_end(input, start, depth)
    }

    fn assert_string(input: &str, expected: &str, closed: bool) {
        assert_eq!(
            parse_string(input, 0),
            (expected.len(), closed),
            "{input:?}"
        );
    }

    #[test]
    fn string_prefixes_and_delimiters_preserve_boundaries() {
        for (input, expected, closed) in [
            ("BR'bytes'!", "BR'bytes'", true),
            ("U'unicode' next", "U'unicode'", true),
            ("r'raw\\'quote' rest", "r'raw\\'quote'", true),
            (
                "Fr'''line\n{value}\nend'''!",
                "Fr'''line\n{value}\nend'''",
                true,
            ),
            ("t'Template {name}'!", "t'Template {name}'", true),
            (
                "r\"\"\"first\nsecond\"\"\";",
                "r\"\"\"first\nsecond\"\"\"",
                true,
            ),
            ("rb'oops\nnext", "rb'oops", false),
            ("b'''oops", "b'''oops", false),
            ("f'broken\nnext", "f'broken", false),
            ("f'broken", "f'broken", false),
        ] {
            assert_string(input, expected, closed);
        }
        assert!(string_start("fruit").is_none());
        assert!(string_start("rrrr'word'").is_none());
    }

    #[test]
    fn formatted_strings_skip_nested_literals_comments_and_escapes() {
        for (input, expected) in [
            (r#"f"{mapping["é"]}" rest"#, r#"f"{mapping["é"]}""#),
            (r#"F'{{raw}} \" \' \\'!"#, r#"F'{{raw}} \" \' \\'"#),
            (
                r#"f"{ {'key': {"inner": 2}}['key'] }"! "#,
                r#"f"{ {'key': {"inner": 2}}['key'] }""#,
            ),
            (
                "f'''{value # }\n+ 1}after'''!",
                "f'''{value # }\n+ 1}after'''",
            ),
            ("rf'\\\n{x}'!", "rf'\\\n{x}'"),
            ("f'{{'!", "f'{{'"),
            (r#"f"\{mapping["key"]}"!"#, r#"f"\{mapping["key"]}""#),
        ] {
            assert_string(input, expected, true);
        }
        assert_string("f'{x # }'", "f'{x # }'", false);
        assert_string("f'{x", "f'{x", false);
        assert_eq!(interpolation_end("é} trailing", 0), "é}".len());
        assert_eq!(interpolation_end("{{key}}} suffix", 0), "{{key}}}".len());
        assert_eq!(
            interpolation_end("'quoted }'} more", 0),
            "'quoted }'}".len()
        );
    }

    #[test]
    fn formatted_string_depth_limit_is_inclusive() {
        let source = "f'{2}' rest";
        assert_eq!(parse_string(source, 127), (6, true));
        assert_eq!(parse_string(source, 128), (source.len(), false));
        assert_eq!(parse_string(source, 129), (source.len(), false));
        let nested = r#"f"{f"{2}"}" rest"#;
        assert_eq!(parse_string(nested, 126), (11, true));
        assert_eq!(parse_string(nested, 127), (nested.len(), false));
    }

    #[test]
    fn indentation_uses_tab_stops_form_feed_and_physical_lines() {
        let source = concat!(
            "def example():\n",
            "         \t'a docstring'\n",
            "  \x0c \tcall (1)  # trailing\n",
            "  done\n",
            "end  # eof",
        );
        let result = lex(source);
        assert!(!result.incomplete);
        let indents: Vec<_> = result
            .tokens
            .iter()
            .map(|t| (t.text, t.line, t.indent))
            .collect();
        assert_eq!(
            indents,
            [
                ("def", 1, 0),
                ("example", 1, 0),
                ("(", 1, 0),
                (")", 1, 0),
                (":", 1, 0),
                ("call", 3, 8),
                ("(", 3, 8),
                ("1", 3, 8),
                (")", 3, 8),
                ("done", 4, 2),
                ("end", 5, 0),
            ]
        );
        let comments: Vec<_> = result
            .comments
            .iter()
            .map(|c| (c.text, c.line, c.doc, c.trailing))
            .collect();
        assert_eq!(
            comments,
            [
                ("'a docstring'", 2, true, false),
                ("# trailing", 3, false, true),
                ("# eof", 5, false, true)
            ]
        );
        assert_eq!(result.code_lines, [1, 3, 4, 5]);
        assert_eq!(result.comment_lines, 3);

        let result = lex("  \x0c x\n         \ty");
        assert_eq!(result.tokens[0].indent, 1);
        assert_eq!(result.tokens[1].indent, 16);
    }

    #[test]
    fn docstrings_follow_module_class_and_function_suite_boundaries() {
        let source = concat!(
            "# lead\n",
            "r'module ' 'docs'\n",
            "class Example:\n",
            "    '''class\n",
            "    docs''' # real\n",
            "    async def run(\n",
            "        self, value: int,\n",
            "    ) -> str:\n",
            "        'method '\n",
            "        'ordinary string later'\n",
            "def same_line(): 'one '; return 1\n",
            "def dedented():\n",
            "'not in the suite'\n",
            "def report():\n",
            "    'not docs ' + 'because concatenation is an expression'\n",
        );
        let result = lex(source);
        assert!(!result.incomplete);
        let comments: Vec<_> = result
            .comments
            .iter()
            .map(|c| (c.text, c.line, c.end_line, c.doc))
            .collect();
        assert_eq!(
            comments,
            [
                ("# lead", 1, 1, false),
                ("r'module '", 2, 2, true),
                ("'docs'", 2, 2, true),
                ("'''class\n    docs'''", 4, 5, true),
                ("# real", 5, 5, false),
                ("'method '", 9, 9, true),
                ("'one '", 11, 11, true),
            ]
        );
        let literals: Vec<_> = result
            .tokens
            .iter()
            .filter(|t| t.literal())
            .map(|t| t.text)
            .collect();
        assert_eq!(
            literals,
            [
                "'ordinary string later'",
                "1",
                "'not in the suite'",
                "'not docs '",
                "'because concatenation is an expression'"
            ]
        );
        assert_eq!(result.code_lines, [3, 6, 7, 8, 10, 11, 12, 13, 14, 15]);
        assert_eq!(result.comment_lines, 6);
        assert_eq!(lex("'one' 'two'").comments.len(), 2);
    }

    #[test]
    fn bytes_formatted_strings_and_other_headers_do_not_start_docstrings() {
        for source in [
            "B'bytes'",
            "f'{value}'",
            "t'{value}'",
            "'text' b'bytes'",
            "('parenthesized')",
            "if condition: 'ordinary'",
            "async value: 'ordinary'",
            "value; def odd(): 'ordinary'",
            "(\n    def odd\n):\n    'ordinary'",
        ] {
            let result = lex(source);
            assert!(result.comments.is_empty(), "{source:?}");
            assert!(result.tokens.iter().any(|t| t.literal()), "{source:?}");
        }
    }

    #[test]
    fn docstring_suite_starts_after_the_header_colon_outside_parameter_groups() {
        let source = concat!(
            "async def run(\n",
            "    x: dict[str, str] = {'key': 'value'},\n",
            "):\n",
            "    'one' 'two'; use(x)\n",
            "    'ordinary'\n",
            "async with lock:\n",
            "    'also ordinary'\n",
            "class Child:\n",
            "'dedented'\n",
        );

        let result = lex(source);
        let docs: Vec<_> = result
            .comments
            .iter()
            .map(|c| (c.text, c.line, c.doc))
            .collect();
        let literals: Vec<_> = result
            .tokens
            .iter()
            .filter(|t| t.literal())
            .map(|t| t.text)
            .collect();

        assert_eq!(docs, [("'one'", 4, true), ("'two'", 4, true)]);
        assert_eq!(
            literals,
            [
                "'key'",
                "'value'",
                "'ordinary'",
                "'also ordinary'",
                "'dedented'"
            ]
        );
    }

    #[test]
    fn unfinished_strings_stay_incomplete_after_later_tokens() {
        let result = lex("value = f'broken\nnext = 10.5e-2 // 3; 'ok'");
        assert!(result.incomplete);
        let literals: Vec<_> = result
            .tokens
            .iter()
            .filter(|t| t.literal())
            .map(|t| t.text)
            .collect();
        assert_eq!(literals, ["f'broken", "10.5e-2", "3", "'ok'"]);
        assert!(result.tokens.iter().any(|t| t.is("//")));
        assert_eq!(result.code_lines, [1, 2]);
        assert!(result.comments.is_empty());
    }
}
