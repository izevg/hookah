#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TokenClass(u32);

impl TokenClass {
    pub const IDENT: Self = Self(1);
    pub const LITERAL: Self = Self(2);
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Token<'a> {
    pub text: &'a str,
    pub line: u32,
    pub end_line: u32,
    pub indent: u32,
    class: TokenClass,
}

impl Token<'_> {
    pub fn is(&self, text: &str) -> bool {
        !self.literal() && self.text == text
    }

    pub fn literal(&self) -> bool {
        self.class == TokenClass::LITERAL
    }

    pub fn ident(&self) -> bool {
        self.class == TokenClass::IDENT
    }

    pub fn clone_code(&self) -> u32 {
        self.class.0
    }
}

#[derive(Debug)]
pub(crate) struct Comment<'a> {
    pub text: &'a str,
    pub line: u32,
    pub end_line: u32,
    pub doc: bool,
    pub trailing: bool,
}

#[derive(Default)]
pub(crate) struct Lexed<'a> {
    pub tokens: Vec<Token<'a>>,
    pub comments: Vec<Comment<'a>>,
    pub code_lines: Vec<u32>,
    pub comment_lines: u32,
    pub incomplete: bool,
}

impl Lexed<'_> {
    pub fn recount_lines(&mut self) {
        self.code_lines.clear();
        for token in &self.tokens {
            let previous = self.code_lines.last().copied().unwrap_or(0);
            let first = token.line.max(previous.saturating_add(1));
            self.code_lines.extend(first..=token.end_line);
        }
        let mut previous = 0_u32;
        self.comment_lines = 0;
        for comment in &self.comments {
            let first = comment.line.max(previous.saturating_add(1));
            self.comment_lines += comment.end_line.saturating_add(1).saturating_sub(first);
            previous = previous.max(comment.end_line);
        }
    }

    pub fn sloc(&self) -> u32 {
        u32::try_from(self.code_lines.len()).unwrap_or(u32::MAX)
    }

    pub fn sloc_between(&self, first: u32, last: u32) -> u32 {
        let start = self.code_lines.partition_point(|&line| line < first);
        let end = self.code_lines.partition_point(|&line| line <= last);
        u32::try_from(end.saturating_sub(start)).unwrap_or(u32::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Language {
    Node,
    Python,
    Rust,
    Java,
    Ui,
}

impl Language {
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension {
            "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs" => Some(Self::Node),
            "py" => Some(Self::Python),
            "rs" => Some(Self::Rust),
            "java" => Some(Self::Java),
            "css" | "html" => Some(Self::Ui),
            _ => None,
        }
    }
}

pub(super) fn word_class(language: Language, word: &str) -> TokenClass {
    // Each language occupies a distinct bit, so sums form composite masks.
    const NODE: u8 = 1;
    const PYTHON: u8 = 2;
    const RUST: u8 = 4;
    const JAVA: u8 = 8;
    const NODE_RUST_JAVA: u8 = NODE + RUST + JAVA;
    const NODE_PYTHON_RUST: u8 = NODE + PYTHON + RUST;
    const NODE_PYTHON_JAVA: u8 = NODE + PYTHON + JAVA;
    const NODE_JAVA: u8 = NODE + JAVA;
    const ALL_CODE_LANGUAGES: u8 = NODE + PYTHON + RUST + JAVA;
    const RUST_JAVA: u8 = RUST + JAVA;
    const NODE_PYTHON: u8 = NODE + PYTHON;
    const NODE_RUST: u8 = NODE + RUST;
    const PYTHON_RUST: u8 = PYTHON + RUST;
    let language_mask = match language {
        Language::Node => NODE,
        Language::Python => PYTHON,
        Language::Rust => RUST,
        Language::Java => JAVA,
        Language::Ui => 0,
    };
    match (language, word) {
        (Language::Node | Language::Java, "true" | "false" | "null")
        | (Language::Rust, "true" | "false")
        | (Language::Python, "True" | "False" | "None") => return TokenClass::LITERAL,
        _ => {}
    }
    let (code, languages) = match word {
        "Self" => (16, RUST),
        "abstract" => (17, NODE_RUST_JAVA),
        "and" => (18, PYTHON),
        "any" => (19, NODE),
        "as" => (20, NODE_PYTHON_RUST),
        "assert" => (21, NODE_PYTHON_JAVA),
        "asserts" => (22, NODE),
        "async" => (23, NODE_PYTHON_RUST),
        "await" => (24, NODE_PYTHON_RUST),
        "become" => (25, RUST),
        "bigint" => (26, NODE),
        "boolean" => (27, NODE_JAVA),
        "box" => (28, RUST),
        "break" => (29, ALL_CODE_LANGUAGES),
        "byte" => (30, JAVA),
        "case" => (31, NODE_PYTHON_JAVA),
        "catch" => (32, NODE_JAVA),
        "char" => (33, JAVA),
        "class" => (34, NODE_PYTHON_JAVA),
        "const" => (35, NODE_RUST_JAVA),
        "constructor" => (36, NODE),
        "continue" => (37, ALL_CODE_LANGUAGES),
        "crate" => (38, RUST),
        "debugger" => (39, NODE),
        "declare" => (40, NODE),
        "def" => (41, PYTHON),
        "default" => (42, NODE_JAVA),
        "del" => (43, PYTHON),
        "delete" => (44, NODE),
        "do" => (45, NODE_RUST_JAVA),
        "double" => (46, JAVA),
        "dyn" => (47, RUST),
        "elif" => (48, PYTHON),
        "else" => (49, ALL_CODE_LANGUAGES),
        "enum" => (50, NODE_RUST_JAVA),
        "except" => (51, PYTHON),
        "export" => (52, NODE),
        "exports" => (53, JAVA),
        "extends" => (54, NODE_JAVA),
        "extern" => (55, RUST),
        "final" => (56, RUST_JAVA),
        "finally" => (57, NODE_PYTHON_JAVA),
        "float" => (58, JAVA),
        "fn" => (59, RUST),
        "for" => (60, ALL_CODE_LANGUAGES),
        "from" => (61, NODE_PYTHON),
        "function" => (62, NODE),
        "gen" => (63, RUST),
        "get" => (64, NODE),
        "global" => (65, NODE_PYTHON),
        "goto" => (66, JAVA),
        "if" => (67, ALL_CODE_LANGUAGES),
        "impl" => (68, RUST),
        "implements" => (69, NODE_JAVA),
        "import" => (70, NODE_PYTHON_JAVA),
        "in" => (71, NODE_PYTHON_RUST),
        "infer" => (72, NODE),
        "instanceof" => (73, NODE_JAVA),
        "int" => (74, JAVA),
        "interface" => (75, NODE_JAVA),
        "is" => (76, NODE_PYTHON),
        "keyof" => (77, NODE),
        "lambda" => (78, PYTHON),
        "let" => (79, NODE_RUST),
        "long" => (80, JAVA),
        "loop" => (81, RUST),
        "macro" => (82, RUST),
        "match" => (83, PYTHON_RUST),
        "mod" => (84, RUST),
        "module" => (85, NODE_JAVA),
        "move" => (86, RUST),
        "mut" => (87, RUST),
        "namespace" => (88, NODE),
        "native" => (89, JAVA),
        "never" => (90, NODE),
        "new" => (91, NODE_JAVA),
        "non" => (92, JAVA),
        "nonlocal" => (93, PYTHON),
        "not" => (94, PYTHON),
        "number" => (95, NODE),
        "object" => (96, NODE),
        "of" => (97, NODE),
        "open" => (98, JAVA),
        "opens" => (99, JAVA),
        "or" => (100, PYTHON),
        "out" => (101, NODE),
        "override" => (102, NODE_RUST),
        "package" => (103, NODE_JAVA),
        "pass" => (104, PYTHON),
        "permits" => (105, JAVA),
        "priv" => (106, RUST),
        "private" => (107, NODE_JAVA),
        "protected" => (108, NODE_JAVA),
        "provides" => (109, JAVA),
        "pub" => (110, RUST),
        "public" => (111, NODE_JAVA),
        "raise" => (112, PYTHON),
        "readonly" => (113, NODE),
        "record" => (114, JAVA),
        "ref" => (115, RUST),
        "require" => (116, NODE),
        "requires" => (117, JAVA),
        "return" => (118, ALL_CODE_LANGUAGES),
        "satisfies" => (119, NODE),
        "sealed" => (120, JAVA),
        "self" => (121, RUST),
        "set" => (122, NODE),
        "short" => (123, JAVA),
        "static" => (124, NODE_RUST_JAVA),
        "strictfp" => (125, JAVA),
        "string" => (126, NODE),
        "struct" => (127, RUST),
        "super" => (128, NODE_RUST_JAVA),
        "switch" => (129, NODE_JAVA),
        "symbol" => (130, NODE),
        "synchronized" => (131, JAVA),
        "this" => (132, NODE_JAVA),
        "throw" => (133, NODE_JAVA),
        "throws" => (134, JAVA),
        "to" => (135, JAVA),
        "trait" => (136, RUST),
        "transient" => (137, JAVA),
        "transitive" => (138, JAVA),
        "try" => (139, ALL_CODE_LANGUAGES),
        "type" => (140, NODE_PYTHON_RUST),
        "typeof" => (141, NODE_RUST),
        "undefined" => (142, NODE),
        "union" => (143, RUST),
        "unique" => (144, NODE),
        "unknown" => (145, NODE),
        "unsafe" => (146, RUST),
        "unsized" => (147, RUST),
        "use" => (148, RUST),
        "uses" => (149, JAVA),
        "using" => (150, NODE),
        "var" => (151, NODE_JAVA),
        "virtual" => (152, RUST),
        "void" => (153, NODE_JAVA),
        "volatile" => (154, JAVA),
        "when" => (155, JAVA),
        "where" => (156, RUST),
        "while" => (157, ALL_CODE_LANGUAGES),
        "with" => (158, NODE_PYTHON_JAVA),
        "yield" => (159, ALL_CODE_LANGUAGES),
        _ => return TokenClass::IDENT,
    };
    if languages & language_mask != 0 {
        TokenClass(code)
    } else {
        TokenClass::IDENT
    }
}

pub(super) fn symbol_class(text: &str) -> TokenClass {
    const ASCII_SYMBOL_BASE: u32 = 1 << 28;
    const UNICODE_SYMBOL_BASE: u32 = 2 << 28;
    // ASCII operators have at most four characters. Unicode punctuation
    // is a single scalar and uses its own range.
    if text.is_ascii() {
        let code = text
            .bytes()
            .fold(0, |code, byte| (code << 7) + u32::from(byte));
        TokenClass(ASCII_SYMBOL_BASE + code)
    } else {
        TokenClass(UNICODE_SYMBOL_BASE + text.chars().next().map_or(0, u32::from))
    }
}

pub(super) struct Scanner<'a> {
    pub source: &'a str,
    pub at: usize,
    pub line: u32,
    pub indent: u32,
    pub lexed: Lexed<'a>,
}

impl<'a> Scanner<'a> {
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            at: 0,
            line: 1,
            indent: 0,
            lexed: Lexed::default(),
        }
    }

    pub fn rest(&self) -> &'a str {
        &self.source[self.at..]
    }

    pub fn first(&self) -> Option<u8> {
        self.rest().as_bytes().first().copied()
    }

    pub fn advance(&mut self, n: usize) {
        self.line += self.rest().as_bytes()[..n]
            .iter()
            .filter(|&&c| c == b'\n')
            .count() as u32;
        self.at += n;
    }

    pub fn token(&mut self, n: usize, class: TokenClass) {
        let line = self.line;
        let text = &self.rest()[..n];
        self.advance(n);
        let end_line = self.line - u32::from(text.ends_with('\n'));
        self.lexed.tokens.push(Token {
            text,
            line,
            end_line,
            indent: self.indent,
            class,
        });
    }

    pub fn comment(&mut self, n: usize, doc: bool) {
        let line = self.line;
        let trailing = self.lexed.tokens.last().is_some_and(|t| t.end_line == line);
        let text = &self.rest()[..n];
        self.advance(n);
        self.lexed.comments.push(Comment {
            text,
            line,
            end_line: self.line,
            doc,
            trailing,
        });
    }

    pub fn finish(mut self) -> Lexed<'a> {
        self.lexed.recount_lines();
        self.lexed
    }
}

#[cfg(test)]
mod tests {
    use super::super::lex;
    use super::*;

    #[test]
    fn extensions_select_the_language() {
        for (extensions, language) in [
            ("ts tsx js jsx mts cts mjs cjs", Language::Node),
            ("py", Language::Python),
            ("rs", Language::Rust),
            ("java", Language::Java),
            ("css html", Language::Ui),
        ] {
            for extension in extensions.split_whitespace() {
                assert_eq!(Language::from_extension(extension), Some(language));
            }
        }
        assert_eq!(Language::from_extension("txt"), None);
    }

    #[test]
    fn reserved_words_depend_on_the_language() {
        let keywords = [
            (
                Language::Node,
                concat!(
                    "abstract any as assert asserts async await bigint boolean break case catch class ",
                    "const constructor continue debugger declare default delete do else enum export ",
                    "extends finally for from function get global if implements import in infer ",
                    "instanceof interface is keyof let module namespace never new number object of out ",
                    "override package private protected public readonly require return satisfies set ",
                    "static string super switch symbol this throw try type typeof undefined unique ",
                    "unknown using var void while with yield"
                ),
            ),
            (
                Language::Python,
                concat!(
                    "and as assert async await break case class continue def del elif else except finally ",
                    "for from global if import in is lambda match nonlocal not or pass raise return ",
                    "try type while with yield"
                ),
            ),
            (
                Language::Rust,
                concat!(
                    "Self abstract as async await become box break const continue crate do dyn else ",
                    "enum extern final fn for gen if impl in let loop macro match mod move mut override ",
                    "priv pub ref return self static struct super trait try type typeof union unsafe ",
                    "unsized use virtual where while yield"
                ),
            ),
            (
                Language::Java,
                concat!(
                    "abstract assert boolean break byte case catch char class const continue default ",
                    "do double else enum exports extends final finally float for goto if implements ",
                    "import instanceof int interface long module native new non open opens package ",
                    "permits private protected provides public record requires return sealed short ",
                    "static strictfp super switch synchronized this throw throws to transient ",
                    "transitive try uses var void volatile when while with yield"
                ),
            ),
            (Language::Ui, ""),
        ];
        for (language, expected) in keywords {
            let expected = expected
                .split_whitespace()
                .collect::<std::collections::BTreeSet<_>>();
            let mut codes = std::collections::BTreeMap::new();
            for (_, words) in keywords {
                for word in words.split_whitespace() {
                    let class = word_class(language, word);
                    if expected.contains(word) {
                        assert_ne!(class, TokenClass::IDENT, "{language:?}: {word}");
                        assert_ne!(class, TokenClass::LITERAL, "{language:?}: {word}");
                        if let Some(other) = codes.insert(class.0, word) {
                            assert_eq!(word, other, "{language:?}");
                        }
                    } else {
                        assert_eq!(class, TokenClass::IDENT, "{language:?}: {word}");
                    }
                }
            }
        }
    }

    #[test]
    fn clone_codes_distinguish_symbols_keywords_and_normalized_values() {
        let lexed = lex(
            "left right 9 true false null if else > >= >>= >>>= →",
            Language::Node,
        );
        let tokens = &lexed.tokens;
        assert!(tokens[0].ident());
        assert!(!tokens[0].literal());
        assert!(tokens[0].is("left"));
        assert!(!tokens[0].is("right"));
        assert_eq!(tokens[0].clone_code(), tokens[1].clone_code());
        for token in &tokens[2..6] {
            assert!(token.literal());
            assert!(!token.ident());
            assert!(!token.is(token.text));
            assert_eq!(token.clone_code(), tokens[2].clone_code());
        }
        assert_ne!(tokens[0].clone_code(), tokens[2].clone_code());
        assert_ne!(tokens[6].clone_code(), tokens[7].clone_code());
        assert!(!tokens[6].ident());
        assert!(tokens[6].is("if"));
        let codes = tokens[8..]
            .iter()
            .map(Token::clone_code)
            .collect::<Vec<_>>();
        assert_eq!(
            codes,
            [268435518, 268443453, 269459261, 399482685, 536879506]
        );
        assert_eq!(word_class(Language::Python, "None"), TokenClass::LITERAL);
        assert_eq!(word_class(Language::Python, "true"), TokenClass::IDENT);
        assert_eq!(word_class(Language::Rust, "true"), TokenClass::LITERAL);
        assert_eq!(word_class(Language::Rust, "null"), TokenClass::IDENT);
        assert_eq!(word_class(Language::Java, "false"), TokenClass::LITERAL);
    }

    #[test]
    fn scanner_preserves_byte_offsets_and_line_spans() {
        let mut scanner = Scanner::new("é\nnext /* a\nb */\n// last");
        scanner.indent = 3;
        assert_eq!(scanner.first(), Some(0xc3));
        scanner.token("é\n".len(), TokenClass::LITERAL);
        assert_eq!(scanner.rest(), "next /* a\nb */\n// last");
        scanner.token(4, TokenClass::IDENT);
        scanner.advance(1);
        scanner.comment("/* a\nb */".len(), false);
        scanner.advance(1);
        scanner.comment("// last".len(), true);
        assert_eq!(scanner.first(), None);
        let lexed = scanner.finish();
        let tokens: Vec<_> = lexed
            .tokens
            .iter()
            .map(|t| (t.text, t.line, t.end_line, t.indent))
            .collect();
        let comments: Vec<_> = lexed
            .comments
            .iter()
            .map(|c| (c.text, c.line, c.end_line, c.doc, c.trailing))
            .collect();
        assert_eq!(tokens, [("é\n", 1, 1, 3), ("next", 2, 2, 3)]);
        assert_eq!(
            comments,
            [
                ("/* a\nb */", 2, 3, false, true),
                ("// last", 4, 4, true, false)
            ]
        );
        assert_eq!(lexed.code_lines, [1, 2]);
        assert_eq!(lexed.comment_lines, 3);
    }

    #[test]
    fn line_counts_merge_overlaps_and_respect_inclusive_ranges() {
        let mut lexed = lex(
            "a /* first\n*/ /* second */\n\n\"four\nfive\" + z\n\nlast",
            Language::Rust,
        );
        assert_eq!(lexed.code_lines, [1, 4, 5, 7]);
        assert_eq!(lexed.comment_lines, 2);
        assert_eq!(lexed.sloc(), 4);
        for (first, last, count) in [(1, 7, 4), (2, 5, 2), (4, 4, 1), (2, 3, 0), (7, 4, 0)] {
            assert_eq!(lexed.sloc_between(first, last), count);
        }
        lexed.recount_lines();
        assert_eq!(lexed.code_lines, [1, 4, 5, 7]);
        assert_eq!(lexed.comment_lines, 2);
    }
}
