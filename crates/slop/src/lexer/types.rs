#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TokenClass(u32);

impl TokenClass {
    pub const IDENT: Self = Self(1);
    pub const LITERAL: Self = Self(2);

    pub const fn keyword(index: usize) -> Self {
        Self(16 + index as u32)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Token<'a> {
    pub text: &'a str,
    pub start_byte: usize,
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

    #[cfg(test)]
    pub fn clone_code(&self) -> u32 {
        self.class.0
    }
}

#[derive(Debug)]
pub(crate) struct Comment<'a> {
    pub text: &'a str,
    pub start_byte: usize,
    pub line: u32,
    pub end_line: u32,
    pub doc: bool,
    pub trailing: bool,
}

#[derive(Default)]
pub(crate) struct Lexed<'a> {
    pub tokens: Vec<Token<'a>>,
    pub clone_cuts: Vec<usize>,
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
            if let Some(next) = previous.checked_add(1) {
                self.code_lines
                    .extend(token.line.max(next)..=token.end_line);
            }
        }
        let mut previous = 0_u32;
        self.comment_lines = 0;
        for comment in &self.comments {
            if let Some(next) = previous.checked_add(1) {
                let first = comment.line.max(next);
                if first <= comment.end_line {
                    self.comment_lines += comment.end_line - first + 1;
                }
            }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Language {
    Rust,
    Node,
    Python,
    Java,
    Php,
    Ui,
}

impl Language {
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension {
            "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs" => Some(Self::Node),
            "py" => Some(Self::Python),
            "rs" => Some(Self::Rust),
            "java" => Some(Self::Java),
            "php" | "phtml" => Some(Self::Php),
            "css" | "html" => Some(Self::Ui),
            _ => None,
        }
    }
}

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

const KEYWORDS: &[(&str, u8)] = &[
    ("Self", RUST),
    ("abstract", NODE_RUST_JAVA),
    ("and", PYTHON),
    ("any", NODE),
    ("as", NODE_PYTHON_RUST),
    ("assert", NODE_PYTHON_JAVA),
    ("asserts", NODE),
    ("async", NODE_PYTHON_RUST),
    ("await", NODE_PYTHON_RUST),
    ("become", RUST),
    ("bigint", NODE),
    ("boolean", NODE_JAVA),
    ("box", RUST),
    ("break", ALL_CODE_LANGUAGES),
    ("byte", JAVA),
    ("case", NODE_PYTHON_JAVA),
    ("catch", NODE_JAVA),
    ("char", JAVA),
    ("class", NODE_PYTHON_JAVA),
    ("const", NODE_RUST_JAVA),
    ("constructor", NODE),
    ("continue", ALL_CODE_LANGUAGES),
    ("crate", RUST),
    ("debugger", NODE),
    ("declare", NODE),
    ("def", PYTHON),
    ("default", NODE_JAVA),
    ("del", PYTHON),
    ("delete", NODE),
    ("do", NODE_RUST_JAVA),
    ("double", JAVA),
    ("dyn", RUST),
    ("elif", PYTHON),
    ("else", ALL_CODE_LANGUAGES),
    ("enum", NODE_RUST_JAVA),
    ("except", PYTHON),
    ("export", NODE),
    ("exports", JAVA),
    ("extends", NODE_JAVA),
    ("extern", RUST),
    ("final", RUST_JAVA),
    ("finally", NODE_PYTHON_JAVA),
    ("float", JAVA),
    ("fn", RUST),
    ("for", ALL_CODE_LANGUAGES),
    ("from", NODE_PYTHON),
    ("function", NODE),
    ("gen", RUST),
    ("get", NODE),
    ("global", NODE_PYTHON),
    ("goto", JAVA),
    ("if", ALL_CODE_LANGUAGES),
    ("impl", RUST),
    ("implements", NODE_JAVA),
    ("import", NODE_PYTHON_JAVA),
    ("in", NODE_PYTHON_RUST),
    ("infer", NODE),
    ("instanceof", NODE_JAVA),
    ("int", JAVA),
    ("interface", NODE_JAVA),
    ("is", NODE_PYTHON),
    ("keyof", NODE),
    ("lambda", PYTHON),
    ("let", NODE_RUST),
    ("long", JAVA),
    ("loop", RUST),
    ("macro", RUST),
    ("match", PYTHON_RUST),
    ("mod", RUST),
    ("module", NODE_JAVA),
    ("move", RUST),
    ("mut", RUST),
    ("namespace", NODE),
    ("native", JAVA),
    ("never", NODE),
    ("new", NODE_JAVA),
    ("non", JAVA),
    ("nonlocal", PYTHON),
    ("not", PYTHON),
    ("number", NODE),
    ("object", NODE),
    ("of", NODE),
    ("open", JAVA),
    ("opens", JAVA),
    ("or", PYTHON),
    ("out", NODE),
    ("override", NODE_RUST),
    ("package", NODE_JAVA),
    ("pass", PYTHON),
    ("permits", JAVA),
    ("priv", RUST),
    ("private", NODE_JAVA),
    ("protected", NODE_JAVA),
    ("provides", JAVA),
    ("pub", RUST),
    ("public", NODE_JAVA),
    ("raise", PYTHON),
    ("readonly", NODE),
    ("record", JAVA),
    ("ref", RUST),
    ("require", NODE),
    ("requires", JAVA),
    ("return", ALL_CODE_LANGUAGES),
    ("satisfies", NODE),
    ("sealed", JAVA),
    ("self", RUST),
    ("set", NODE),
    ("short", JAVA),
    ("static", NODE_RUST_JAVA),
    ("strictfp", JAVA),
    ("string", NODE),
    ("struct", RUST),
    ("super", NODE_RUST_JAVA),
    ("switch", NODE_JAVA),
    ("symbol", NODE),
    ("synchronized", JAVA),
    ("this", NODE_JAVA),
    ("throw", NODE_JAVA),
    ("throws", JAVA),
    ("to", JAVA),
    ("trait", RUST),
    ("transient", JAVA),
    ("transitive", JAVA),
    ("try", ALL_CODE_LANGUAGES),
    ("type", NODE_PYTHON_RUST),
    ("typeof", NODE_RUST),
    ("undefined", NODE),
    ("union", RUST),
    ("unique", NODE),
    ("unknown", NODE),
    ("unsafe", RUST),
    ("unsized", RUST),
    ("use", RUST),
    ("uses", JAVA),
    ("using", NODE),
    ("var", NODE_JAVA),
    ("virtual", RUST),
    ("void", NODE_JAVA),
    ("volatile", JAVA),
    ("when", JAVA),
    ("where", RUST),
    ("while", ALL_CODE_LANGUAGES),
    ("with", NODE_PYTHON_JAVA),
    ("yield", ALL_CODE_LANGUAGES),
];

pub(super) fn word_class(language: Language, word: &str) -> TokenClass {
    let language_mask = match language {
        Language::Node => NODE,
        Language::Python => PYTHON,
        Language::Rust => RUST,
        Language::Java => JAVA,
        Language::Php | Language::Ui => 0,
    };
    match (language, word) {
        (Language::Node | Language::Java, "true" | "false" | "null")
        | (Language::Rust, "true" | "false")
        | (Language::Python, "True" | "False" | "None") => return TokenClass::LITERAL,
        _ => {}
    }
    let Ok(index) = KEYWORDS.binary_search_by_key(&word, |&(keyword, _)| keyword) else {
        return TokenClass::IDENT;
    };
    if KEYWORDS[index].1 & language_mask != 0 {
        TokenClass::keyword(index)
    } else {
        TokenClass::IDENT
    }
}

pub(super) fn symbol_class(text: &str) -> TokenClass {
    const ASCII_SYMBOL_BASE: u32 = 1 << 28;
    const UNICODE_SYMBOL_BASE: u32 = 2 << 28;
    // ASCII operators have at most four characters. Unicode punctuation
    // is a single scalar and uses its own range. The packed bits do not
    // overlap, so addition combines the fields without a carry.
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
        let newlines = self.rest().as_bytes()[..n]
            .iter()
            .filter(|&&c| c == b'\n')
            .count();
        if let Some(line) = u32::try_from(newlines)
            .ok()
            .and_then(|n| self.line.checked_add(n))
        {
            self.line = line;
        } else {
            self.line = u32::MAX;
            self.lexed.incomplete = true;
        }
        self.at += n;
    }

    pub fn token(&mut self, n: usize, class: TokenClass) {
        let line = self.line;
        let start_byte = self.at;
        let text = &self.rest()[..n];
        self.advance(n);
        let end_line = self.line - u32::from(text.ends_with('\n'));
        self.lexed.tokens.push(Token {
            text,
            start_byte,
            line,
            end_line,
            indent: self.indent,
            class,
        });
    }

    pub fn comment(&mut self, n: usize, doc: bool) {
        let line = self.line;
        let start_byte = self.at;
        let trailing = self.lexed.tokens.last().is_some_and(|t| t.end_line == line);
        let text = &self.rest()[..n];
        self.advance(n);
        self.lexed.comments.push(Comment {
            text,
            start_byte,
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
            ("php phtml", Language::Php),
            ("css html", Language::Ui),
        ] {
            for extension in extensions.split_whitespace() {
                assert_eq!(Language::from_extension(extension), Some(language));
            }
        }
        assert_eq!(Language::from_extension("txt"), None);
    }

    #[test]
    fn keyword_table_is_strictly_sorted() {
        for pair in KEYWORDS.windows(2) {
            assert!(pair[0].0 < pair[1].0, "{pair:?}");
        }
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
        assert_eq!(word_class(Language::Rust, "Self"), TokenClass(16));
        assert_eq!(word_class(Language::Java, "yield"), TokenClass(159));
        assert!(!tokens[6].ident());
        assert!(tokens[6].is("if"));
        let codes = tokens[8..]
            .iter()
            .map(Token::clone_code)
            .collect::<Vec<_>>();
        assert_eq!(
            codes,
            [
                0x1000_003e,
                0x1000_1f3d,
                0x100f_9f3d,
                0x17cf_9f3d,
                0x2000_2192
            ]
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
