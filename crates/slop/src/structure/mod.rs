mod brace;
mod php;
mod python;
pub(super) mod rust;

use hookah_domain::slop::FunctionMetrics;

use super::lexer::{Language, Lexed, Token};
use crate::evidence::{DecisionProfile, HandlerSite, PlaceholderSite, TrackDecision, placeholders};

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
    pub decisions: Vec<DecisionProfile>,
    pub handlers: Vec<HandlerSite>,
    pub placeholders: Vec<PlaceholderSite>,
    pub incomplete: bool,
}

impl Structure {
    fn add_profile(&mut self) {
        self.decisions
            .push(DecisionProfile::new(self.functions.len() - 1));
    }

    fn record_decision(&mut self, function: usize, depth: usize, keyword: &str) {
        let cc = &mut self.functions[function].cc;
        if let Some(next) = cc.checked_add(1) {
            *cc = next;
        } else {
            self.decisions[function].complete = false;
        }
        self.decisions[function].record(depth, keyword);
    }
}

pub(super) fn extract(lexed: &Lexed<'_>, language: Language) -> Structure {
    let pairs = Delimiters::new(&lexed.tokens);
    let mut structure = match language {
        Language::Python => python::extract(lexed, &pairs),
        Language::Ui => return Structure::default(),
        _ => brace::extract(lexed, language, &pairs),
    };
    if language != Language::Cpp {
        structure.incomplete |= pairs.incomplete;
    }
    if language == Language::Rust {
        structure.placeholders = placeholders::rust_macros(&lexed.tokens, &pairs);
    }
    if structure.incomplete || lexed.incomplete {
        for profile in &mut structure.decisions {
            profile.complete = false;
        }
    }
    structure
}

pub(crate) struct Delimiters {
    links: Vec<usize>,
    incomplete: bool,
}

impl Delimiters {
    pub(crate) fn new(tokens: &[Token<'_>]) -> Self {
        let mut stack = Vec::new();
        let mut links = vec![usize::MAX; tokens.len()];
        let mut incomplete = false;
        for (index, token) in tokens.iter().enumerate() {
            if token.literal() || token.directive {
                continue;
            }
            match token.spelling() {
                "(" | "[" | "{" | "${" => stack.push(index),
                ")" | "]" | "}" => {
                    let open = stack.last().copied().filter(|&open| {
                        matches!(
                            (tokens[open].spelling(), token.spelling()),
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

    pub(crate) fn partner(&self, at: usize) -> Option<usize> {
        self.links
            .get(at)
            .copied()
            .filter(|&link| link != usize::MAX)
    }

    fn after_group(&self, at: usize) -> usize {
        self.partner(at).unwrap_or(at).max(at).saturating_add(1)
    }
}

pub(crate) fn is(tokens: &[Token<'_>], index: usize, text: &str) -> bool {
    tokens.get(index).is_some_and(|token| token.is(text))
}

fn angle_end(tokens: &[Token<'_>], pairs: &Delimiters, start: usize) -> Option<usize> {
    let mut at = start + 1;
    let mut depth = 1_usize;
    while let Some(token) = tokens.get(at) {
        if !token.literal() {
            match token.spelling() {
                "<" => depth += 1,
                ">" | ">>" | ">>>" => {
                    depth = depth.saturating_sub(token.spelling().len());
                    if depth == 0 {
                        return Some(at + 1);
                    }
                }
                ";" | "=>" | "=" | ")" | "]" | "}" => return None,
                _ => {}
            }
        }
        let next = pairs.after_group(at);
        debug_assert!(next > at);
        at = next;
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
    if language == Language::Cpp
        && matches!(tokens.get(start..end), Some([only]) if only.is("void"))
    {
        return 0;
    }
    let mut at = start;
    let mut part = start;
    let mut count = 0;
    while at <= end {
        if at == end || is(tokens, at, ",") {
            count += u32::from(counts_as_parameter(
                &tokens[part..at],
                language,
                part == start,
            ));
            part = at + 1;
        } else if !matches!(language, Language::Python | Language::Php)
            && is(tokens, at, "<")
            && let Some(next) = angle_end(tokens, pairs, at).filter(|&next| next <= end)
        {
            debug_assert!(next > at);
            at = next;
            continue;
        }
        let next = pairs.after_group(at);
        debug_assert!(next > at);
        at = next;
    }
    count
}

fn counts_as_parameter(parameter: &[Token<'_>], language: Language, first: bool) -> bool {
    let marker = language == Language::Python
        && matches!(parameter, [token] if matches!(token.text, "/" | "*"));
    !parameter.is_empty() && !marker && (!first || !is_receiver(parameter, language))
}

fn is_receiver(parameter: &[Token<'_>], language: Language) -> bool {
    match language {
        Language::Python => {
            matches!(
                parameter.first().map(|token| token.text),
                Some("self" | "cls")
            ) && (parameter.len() == 1 || is(parameter, 1, ":"))
        }
        Language::Rust => parameter
            .iter()
            .take_while(|token| !token.is(":"))
            .any(|token| token.is("self")),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    pub(super) fn assert_functions(
        result: &Structure,
        expected: &[(&str, u32, u32, u32, u32, u32, u32)],
        bodies: &[(u32, u32)],
    ) {
        assert_eq!(
            result
                .functions
                .iter()
                .map(|f| (
                    f.name.as_str(),
                    f.start_line,
                    f.end_line,
                    f.sloc,
                    f.cc,
                    f.max_nesting,
                    f.param_count,
                ))
                .collect::<Vec<_>>(),
            expected,
        );
        assert_eq!(
            result
                .bodies
                .iter()
                .map(|body| (body.start_line, body.end_line))
                .collect::<Vec<_>>(),
            bodies,
        );
    }

    #[test]
    fn delimiter_pairs_are_bidirectional_and_only_forward_groups_are_skipped() {
        let lexed = lex(r#"(["not a delimiter: ]"]{`${x}`})"#, Language::Node);
        let pairs = Delimiters::new(&lexed.tokens);
        assert!(!pairs.incomplete);
        assert!(is(&lexed.tokens, 0, "("));
        assert!(!is(&lexed.tokens, 0, ")"));
        assert!(!is(&lexed.tokens, lexed.tokens.len(), ")"));
        assert_eq!(pairs.partner(0), Some(lexed.tokens.len() - 1));
        assert_eq!(pairs.partner(1), Some(3));
        assert_eq!(pairs.partner(2), None);
        assert_eq!(pairs.partner(3), Some(1));
        assert_eq!(pairs.partner(lexed.tokens.len()), None);
        assert_eq!(pairs.after_group(1), 4);
        assert_eq!(pairs.after_group(2), 3);
        assert_eq!(pairs.after_group(3), 4);
    }

    #[test]
    fn incomplete_delimiters_preserve_functions_and_ui_ignores_structure() {
        for source in [
            "function done() {} (",
            "function done() {} ]",
            "function done() {} ([)]",
        ] {
            let lexed = lex(source, Language::Node);
            let result = extract(&lexed, Language::Node);
            assert!(result.incomplete, "{source}");
            assert_functions(&result, &[("done", 1, 1, 1, 1, 0, 0)], &[(1, 1)]);

            let ui = extract(&lexed, Language::Ui);
            assert!(!ui.incomplete, "{source}");
            assert_functions(&ui, &[], &[]);
        }
    }

    #[test]
    fn angle_groups_skip_nested_delimiters_and_stop_at_header_boundaries() {
        for (source, expected) in [
            ("<Map<A, Vec<B>>> next", Some(9)),
            ("<Wrap<A>, B> next", Some(8)),
            ("<A<\"=\", (A; B)>> next", Some(11)),
            ("<A>> next", Some(3)),
            ("<A; >", None),
            ("<A => >", None),
            ("<A = >", None),
            ("<A) >", None),
            ("<A] >", None),
            ("<A} >", None),
            ("<A", None),
        ] {
            let lexed = lex(source, Language::Node);
            let pairs = Delimiters::new(&lexed.tokens);
            assert_eq!(angle_end(&lexed.tokens, &pairs, 0), expected, "{source}");
        }
    }

    #[test]
    fn parameter_count_skips_only_receivers_markers_and_complete_generic_groups() {
        for (language, source, count) in [
            (
                Language::Python,
                "(self: T, /, a: dict[A, B], *, b=1, cls: T, **extra,)",
                4,
            ),
            (Language::Python, "(cls: T, other,)", 1),
            (Language::Python, "(other, self, cls, /, *)", 3),
            (Language::Python, "(self=0, a=1 < 2, b=3 > 0)", 3),
            (Language::Python, "(a=x < y, b: c > d)", 2),
            (Language::Php, "<?php ($a = 1 < 2, $b = 3 > 1)", 2),
            (Language::Php, "<?php ($a = 1 < 2, $b > 1)", 2),
            (
                Language::Rust,
                "(&'a mut self, value: Wrap<A, B>, x: self::X,)",
                2,
            ),
            (Language::Rust, "(self: Box<Self>, value: X)", 1),
            (Language::Node, "(a: Box<A, B>, b = () => [1, 2])", 2),
            (Language::Node, "(a: Box<A, B) >", 2),
            (Language::Node, "(,)", 0),
        ] {
            let lexed = lex(source, language);
            let pairs = Delimiters::new(&lexed.tokens);
            let Some(end) = pairs.partner(0) else {
                panic!("Missing parameter closing delimiter in {source}");
            };
            assert_eq!(
                parameter_count(&lexed.tokens, &pairs, 1, end, language),
                count,
                "{source}"
            );
        }
    }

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
        let lexed = crate::lexer::lex_jsx(source, Language::Node, true);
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

#[cfg(test)]
mod php_tests {
    use super::*;
    use crate::lexer::lex;

    #[test]
    fn php_literal_return_types_keep_function_metrics() {
        let source = r#"<?php
function load(bool $available): Foo|null { return $available ? new Foo() : null; }
class Encoder {
    public function encode(string $value): string|false { return $value ?: false; }
}
$read = function(bool $available): (A&B)|NULL { return $available ? new Both() : null; };
$count = fn (int $value): int|null => $value ?: null;
$check = fn (): TrUe => true;
"#;
        let lexed = lex(source, Language::Php);
        let result = extract(&lexed, Language::Php);
        assert!(!lexed.incomplete && !result.incomplete);
        assert_eq!(
            result
                .functions
                .iter()
                .map(|f| (f.name.as_str(), f.cc, f.param_count, f.sloc))
                .collect::<Vec<_>>(),
            [
                ("load", 2, 1, 1),
                ("encode", 2, 1, 1),
                ("<anonymous:6>", 2, 1, 1),
                ("<anonymous:7>", 2, 1, 1),
                ("<anonymous:8>", 1, 0, 1)
            ],
        );
    }

    #[test]
    fn php_methods_arrows_and_closures_have_independent_complexity() {
        let source = r#"<?php
#[Attribute('if ||')]
final class Handler {
    public function handle(#[SensitiveParameter] ?string $id = null, array $options = [1, 2], string ...$args): ?int {
        $inner = function(int $x, int $y) use ($id): int { return $x && $y ? 1 : 0; };
        $map = fn (?string $arg): int => $arg ?? ($id ? 1 : 0);
        $result = match ($id) {
            'a', 'b' => [1 => $inner(1, 2)],
            'c' => fn ($v) => $v || false,
            default => null,
        };
        do { $id = $id ??= 'x'; } while ($id && $args);
        if ($options or $args) { return 1; } elseif ($id) { return 2; }
        try { $inner(1, 2); } catch (RuntimeException) { /* ignored */ }
        return $map($id);
    }
}
"#;
        let lexed = lex(source, Language::Php);
        let result = extract(&lexed, Language::Php);
        assert!(!lexed.incomplete && !result.incomplete);
        assert_eq!(
            result
                .functions
                .iter()
                .map(|f| (f.name.as_str(), f.cc, f.param_count))
                .collect::<Vec<_>>(),
            [
                ("handle", 10, 3),
                ("<anonymous:5>", 3, 2),
                ("<anonymous:6>", 3, 1),
                ("<anonymous:9>", 2, 1)
            ],
        );
        assert_eq!(
            result.swallowed.iter().map(|e| e.line).collect::<Vec<_>>(),
            [14]
        );
    }
}
