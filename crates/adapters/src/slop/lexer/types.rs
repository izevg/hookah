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
    const NODE: u8 = 1;
    const PYTHON: u8 = 2;
    const RUST: u8 = 4;
    const JAVA: u8 = 8;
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
        "abstract" => (17, NODE | RUST | JAVA),
        "and" => (18, PYTHON),
        "any" => (19, NODE),
        "as" => (20, NODE | PYTHON | RUST),
        "assert" => (21, NODE | PYTHON | JAVA),
        "asserts" => (22, NODE),
        "async" => (23, NODE | PYTHON | RUST),
        "await" => (24, NODE | PYTHON | RUST),
        "become" => (25, RUST),
        "bigint" => (26, NODE),
        "boolean" => (27, NODE | JAVA),
        "box" => (28, RUST),
        "break" => (29, NODE | PYTHON | RUST | JAVA),
        "byte" => (30, JAVA),
        "case" => (31, NODE | PYTHON | JAVA),
        "catch" => (32, NODE | JAVA),
        "char" => (33, JAVA),
        "class" => (34, NODE | PYTHON | JAVA),
        "const" => (35, NODE | RUST | JAVA),
        "constructor" => (36, NODE),
        "continue" => (37, NODE | PYTHON | RUST | JAVA),
        "crate" => (38, RUST),
        "debugger" => (39, NODE),
        "declare" => (40, NODE),
        "def" => (41, PYTHON),
        "default" => (42, NODE | JAVA),
        "del" => (43, PYTHON),
        "delete" => (44, NODE),
        "do" => (45, NODE | RUST | JAVA),
        "double" => (46, JAVA),
        "dyn" => (47, RUST),
        "elif" => (48, PYTHON),
        "else" => (49, NODE | PYTHON | RUST | JAVA),
        "enum" => (50, NODE | RUST | JAVA),
        "except" => (51, PYTHON),
        "export" => (52, NODE),
        "exports" => (53, JAVA),
        "extends" => (54, NODE | JAVA),
        "extern" => (55, RUST),
        "final" => (56, RUST | JAVA),
        "finally" => (57, NODE | PYTHON | JAVA),
        "float" => (58, JAVA),
        "fn" => (59, RUST),
        "for" => (60, NODE | PYTHON | RUST | JAVA),
        "from" => (61, NODE | PYTHON),
        "function" => (62, NODE),
        "gen" => (63, RUST),
        "get" => (64, NODE),
        "global" => (65, NODE | PYTHON),
        "goto" => (66, JAVA),
        "if" => (67, NODE | PYTHON | RUST | JAVA),
        "impl" => (68, RUST),
        "implements" => (69, NODE | JAVA),
        "import" => (70, NODE | PYTHON | JAVA),
        "in" => (71, NODE | PYTHON | RUST),
        "infer" => (72, NODE),
        "instanceof" => (73, NODE | JAVA),
        "int" => (74, JAVA),
        "interface" => (75, NODE | JAVA),
        "is" => (76, NODE | PYTHON),
        "keyof" => (77, NODE),
        "lambda" => (78, PYTHON),
        "let" => (79, NODE | RUST),
        "long" => (80, JAVA),
        "loop" => (81, RUST),
        "macro" => (82, RUST),
        "match" => (83, PYTHON | RUST),
        "mod" => (84, RUST),
        "module" => (85, NODE | JAVA),
        "move" => (86, RUST),
        "mut" => (87, RUST),
        "namespace" => (88, NODE),
        "native" => (89, JAVA),
        "never" => (90, NODE),
        "new" => (91, NODE | JAVA),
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
        "override" => (102, NODE | RUST),
        "package" => (103, NODE | JAVA),
        "pass" => (104, PYTHON),
        "permits" => (105, JAVA),
        "priv" => (106, RUST),
        "private" => (107, NODE | JAVA),
        "protected" => (108, NODE | JAVA),
        "provides" => (109, JAVA),
        "pub" => (110, RUST),
        "public" => (111, NODE | JAVA),
        "raise" => (112, PYTHON),
        "readonly" => (113, NODE),
        "record" => (114, JAVA),
        "ref" => (115, RUST),
        "require" => (116, NODE),
        "requires" => (117, JAVA),
        "return" => (118, NODE | PYTHON | RUST | JAVA),
        "satisfies" => (119, NODE),
        "sealed" => (120, JAVA),
        "self" => (121, RUST),
        "set" => (122, NODE),
        "short" => (123, JAVA),
        "static" => (124, NODE | RUST | JAVA),
        "strictfp" => (125, JAVA),
        "string" => (126, NODE),
        "struct" => (127, RUST),
        "super" => (128, NODE | RUST | JAVA),
        "switch" => (129, NODE | JAVA),
        "symbol" => (130, NODE),
        "synchronized" => (131, JAVA),
        "this" => (132, NODE | JAVA),
        "throw" => (133, NODE | JAVA),
        "throws" => (134, JAVA),
        "to" => (135, JAVA),
        "trait" => (136, RUST),
        "transient" => (137, JAVA),
        "transitive" => (138, JAVA),
        "try" => (139, NODE | PYTHON | RUST | JAVA),
        "type" => (140, NODE | PYTHON | RUST),
        "typeof" => (141, NODE | RUST),
        "undefined" => (142, NODE),
        "union" => (143, RUST),
        "unique" => (144, NODE),
        "unknown" => (145, NODE),
        "unsafe" => (146, RUST),
        "unsized" => (147, RUST),
        "use" => (148, RUST),
        "uses" => (149, JAVA),
        "using" => (150, NODE),
        "var" => (151, NODE | JAVA),
        "virtual" => (152, RUST),
        "void" => (153, NODE | JAVA),
        "volatile" => (154, JAVA),
        "when" => (155, JAVA),
        "where" => (156, RUST),
        "while" => (157, NODE | PYTHON | RUST | JAVA),
        "with" => (158, NODE | PYTHON | JAVA),
        "yield" => (159, NODE | PYTHON | RUST | JAVA),
        _ => return TokenClass::IDENT,
    };
    if languages & language_mask != 0 {
        TokenClass(code)
    } else {
        TokenClass::IDENT
    }
}

pub(super) fn symbol_class(text: &str) -> TokenClass {
    // ASCII operators have at most four characters. Unicode punctuation
    // is a single scalar and uses its own range.
    if text.is_ascii() {
        let code = text
            .bytes()
            .fold(0, |code, byte| (code << 7) | u32::from(byte));
        TokenClass((1 << 28) | code)
    } else {
        TokenClass((2 << 28) | text.chars().next().map_or(0, u32::from))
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
