mod brace;
mod python;
pub(super) mod rust;

use hookah_domain::slop::FunctionMetrics;

use super::lexer::{Language, Lexed, Token};

#[derive(Debug)]
pub(super) struct SwallowedError {
    pub line: u32,
    pub message: &'static str,
}

#[derive(Debug)]
pub(super) struct FunctionBody {
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Default)]
pub(super) struct Structure {
    pub functions: Vec<FunctionMetrics>,
    pub bodies: Vec<FunctionBody>,
    pub swallowed: Vec<SwallowedError>,
    pub incomplete: bool,
}

pub(super) fn extract(lexed: &Lexed<'_>, language: Language) -> Structure {
    let pairs = Delimiters::new(&lexed.tokens);
    let mut structure = match language {
        Language::Python => python::extract(lexed, &pairs),
        Language::Ui => return Structure::default(),
        _ => brace::extract(lexed, language, &pairs),
    };
    structure.incomplete |= pairs.incomplete;
    structure
}

struct Delimiters {
    links: Vec<usize>,
    incomplete: bool,
}

impl Delimiters {
    fn new(tokens: &[Token<'_>]) -> Self {
        let mut stack = Vec::new();
        let mut links = vec![usize::MAX; tokens.len()];
        let mut incomplete = false;
        for (index, token) in tokens.iter().enumerate() {
            if token.literal() {
                continue;
            }
            match token.text {
                "(" | "[" | "{" | "${" => stack.push(index),
                ")" | "]" | "}" => {
                    let open = stack.last().copied().filter(|&open| {
                        matches!(
                            (tokens[open].text, token.text),
                            ("(", ")") | ("[", "]") | ("{" | "${", "}")
                        )
                    });
                    if let Some(open) = open {
                        stack.pop();
                        links[open] = index;
                        links[index] = open;
                    } else {
                        incomplete = true;
                    }
                }
                _ => {}
            }
        }
        Self {
            links,
            incomplete: incomplete || !stack.is_empty(),
        }
    }

    fn partner(&self, at: usize) -> Option<usize> {
        self.links
            .get(at)
            .copied()
            .filter(|&link| link != usize::MAX)
    }

    fn after_group(&self, at: usize) -> usize {
        self.partner(at)
            .filter(|&link| link > at)
            .map_or(at + 1, |link| link + 1)
    }
}

fn is(tokens: &[Token<'_>], index: usize, text: &str) -> bool {
    tokens.get(index).is_some_and(|token| token.is(text))
}

fn angle_end(tokens: &[Token<'_>], pairs: &Delimiters, start: usize) -> Option<usize> {
    let mut at = start + 1;
    let mut depth = 1_usize;
    while let Some(token) = tokens.get(at) {
        if !token.literal() {
            match token.text {
                "<" => depth += 1,
                ">" | ">>" | ">>>" => {
                    depth = depth.saturating_sub(token.text.len());
                    if depth == 0 {
                        return Some(at + 1);
                    }
                }
                ";" | "=>" | "=" | ")" | "]" | "}" => return None,
                _ => {}
            }
        }
        at = pairs.after_group(at);
    }
    None
}

fn parameter_count(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    start: usize,
    end: usize,
    language: Language,
) -> u32 {
    let mut at = start;
    let mut part = start;
    let mut count = 0;
    while at <= end {
        if at == end || is(tokens, at, ",") {
            let receiver = match language {
                Language::Python => {
                    at == part + 1 && matches!(tokens[part].text, "self" | "cls")
                        || at > part + 1
                            && matches!(tokens[part].text, "self" | "cls")
                            && is(tokens, part + 1, ":")
                }
                Language::Rust => tokens[part..at]
                    .iter()
                    .take_while(|t| !t.is(":"))
                    .any(|t| t.is("self")),
                _ => false,
            };
            let marker = language == Language::Python
                && at == part + 1
                && matches!(tokens[part].text, "/" | "*");
            count += u32::from(at > part && (part != start || !receiver) && !marker);
            part = at + 1;
        } else if language != Language::Python
            && is(tokens, at, "<")
            && let Some(next) = angle_end(tokens, pairs, at).filter(|&next| next <= end)
        {
            at = next;
            continue;
        }
        at = pairs.after_group(at);
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slop::lexer::lex;

    #[test]
    fn nested_functions_have_their_own_decisions_and_nesting() {
        let fixtures = [
            (
                Language::Node,
                "function outer(a: Map<A, B>, b = [1, 2]) {\n if (a) {\n const inner = (x, y = 1) => {\n  if (x && y) { while (y) { return y; } }\n };\n } else if (b) {}\n}",
            ),
            (
                Language::Python,
                "def outer(self, a: dict[A, B], b=(1, 2)):\n    if a:\n        def inner(x, y=1):\n            if x and y:\n                while y:\n                    return y\n    elif b:\n        return b\n",
            ),
            (
                Language::Rust,
                "fn outer(&self, a: Map<A, B>, b: X) {\n if a {\n let inner = |x: X, y: Y| {\n  if x && y { while y { return y; } }\n };\n } else if b {}\n}",
            ),
            (
                Language::Java,
                "class C {\n void outer(Map<A, B> a, X b) {\n if (a) {\n var inner = (x, y) -> {\n  if (x && y) { while (y) { return y; } }\n };\n } else if (b) {}\n }\n}",
            ),
        ];
        for (language, source) in fixtures {
            let lexed = lex(source, language);
            let result = extract(&lexed, language);
            assert!(!result.incomplete, "{language:?}");
            let [outer, inner] = result.functions.as_slice() else {
                panic!("{language:?}: {:?}", result.functions);
            };
            assert_eq!(outer.name, "outer", "{language:?}");
            assert_eq!(
                (outer.cc, outer.max_nesting, outer.param_count),
                (3, 1, 2),
                "{language:?}"
            );
            assert_eq!(
                (inner.cc, inner.max_nesting, inner.param_count),
                (4, 2, 2),
                "{language:?}"
            );
            assert_eq!(outer.sloc, if language == Language::Python { 8 } else { 7 });
            assert!(inner.sloc < outer.sloc);
        }
    }

    #[test]
    fn counts_jsx_expressions_and_generic_arrow_functions() {
        let source = r#"function View(props: Props) { return <div>Don't // narrate {props.title ?? "?"}</div>; }
const evaluate = <T,>(a: T, b: T): T => { return a ? a : b; };
type Factory = (a: string) => string;
"#;
        let lexed = crate::slop::lexer::lex_jsx(source, Language::Node, true);
        let result = extract(&lexed, Language::Node);
        assert!(!result.incomplete);
        assert!(lexed.comments.is_empty());
        assert_eq!(
            result
                .functions
                .iter()
                .map(|f| (f.name.as_str(), f.cc, f.param_count))
                .collect::<Vec<_>>(),
            [("View", 2, 1), ("evaluate", 2, 2)]
        );
    }

    #[test]
    fn nested_python_lambdas_keep_their_own_decisions() {
        let source = "def outer(self, cls):\n    make = lambda a: (lambda b: a if b else 0) if a else None\n    return make(cls)\n";
        let result = extract(&lex(source, Language::Python), Language::Python);
        assert_eq!(
            result
                .functions
                .iter()
                .map(|f| (f.cc, f.param_count))
                .collect::<Vec<_>>(),
            [(1, 1), (2, 1), (2, 1)]
        );
    }

    #[test]
    fn swallowed_errors_use_actual_body_tokens() {
        for (language, source) in [
            (
                Language::Node,
                "try { run(); } catch { /* ignored */ } try {} catch (e) { throw e; }",
            ),
            (
                Language::Java,
                "try { run(); } catch (E e) {} try {} catch (E e) { throw e; }",
            ),
            (
                Language::Python,
                "try:\n    run()\nexcept Error:\n    ...\nexcept Other:\n    pass\n    raise\n",
            ),
            (
                Language::Rust,
                "match run() { Err(_) => (), Ok(()) => (), Err(e) => { report(e); } }",
            ),
        ] {
            let result = extract(&lex(source, language), language);
            assert_eq!(result.swallowed.len(), 1, "{language:?}");
        }
    }

    #[test]
    fn literals_and_nested_match_braces_do_not_contribute_decisions() {
        let source = r#"fn f(a: Result<X, E>) { let _s = "if && { }"; match a { Ok(x) => { if x { go(); } }, Err(_) => {}, _ => {} }; loop { break; } }"#;
        let result = extract(&lex(source, Language::Rust), Language::Rust);
        assert_eq!(result.functions[0].cc, 5);
        assert_eq!(result.functions[0].max_nesting, 2);
    }
}
