//! Structural extraction for brace-delimited languages (C/C++, C#, Swift, Rust, JS/TS, Java, PHP).
//!
//! For C/C++, structural navigation operates over the non-directive token sequence while retaining
//! each token's physical source line numbers and original indices, so preprocessor conditionals
//! between signatures, `try`/`catch` blocks, or control heads never break structural adjacency.

mod cpp;
mod csharp;
mod decisions;
mod functions;
mod swift;

use std::collections::BTreeMap;
use std::iter::Peekable;
use std::vec::IntoIter;

use hookah_domain::slop::FunctionMetrics;

use crate::evidence::{
    BodyShape, HandlerBreadth, HandlerSite, body_shape, brace_handler, placeholders,
};

use super::{Delimiters, FunctionBody, Language, Lexed, Structure, SwallowedError, Token, is, php};
use decisions::{
    Control, control, control_body, decision, empty_err_arm, handler_context, keyword, keyword_eq,
    member_access,
};
use functions::functions;

pub(super) struct Span<'a> {
    pub(super) start: usize,
    pub(super) body: usize,
    pub(super) end: usize,
    pub(super) name: &'a str,
    pub(super) params: u32,
    pub(super) try_body: bool,
}

pub(super) fn extract(lexed: &Lexed<'_>, language: Language, pairs: &Delimiters) -> Structure {
    if matches!(language, Language::CSharp | Language::Swift)
        && lexed.tokens.iter().any(|t| t.directive)
    {
        let code: Vec<_> = lexed
            .tokens
            .iter()
            .filter(|t| !t.directive)
            .cloned()
            .collect();
        return extract_tokens(lexed, &code, None, language, &Delimiters::new(&code));
    }
    if language == Language::Cpp {
        if lexed.tokens.iter().any(|token| token.directive) {
            let (code_tokens, orig_indices, cond_incomplete) = cpp::filter_cpp_directives(lexed);
            let code_pairs = Delimiters::new(&code_tokens);
            let mut result = extract_tokens(
                lexed,
                &code_tokens,
                Some(&orig_indices),
                language,
                &code_pairs,
            );
            result.incomplete |= cond_incomplete || code_pairs.incomplete;
            return result;
        }
        let mut result = extract_tokens(lexed, &lexed.tokens, None, language, pairs);
        result.incomplete |= pairs.incomplete;
        return result;
    }
    extract_tokens(lexed, &lexed.tokens, None, language, pairs)
}

fn extract_tokens(
    lexed: &Lexed<'_>,
    tokens: &[Token<'_>],
    orig_indices: Option<&[usize]>,
    language: Language,
    pairs: &Delimiters,
) -> Structure {
    let mut extra_decisions = Vec::new();
    let (mut spans, fn_incomplete) = if language == Language::CSharp {
        extra_decisions = csharp::decisions(tokens, pairs);
        (csharp::functions(tokens, pairs, &extra_decisions), false)
    } else if language == Language::Swift {
        (swift::functions(tokens, pairs), false)
    } else {
        functions(tokens, language, pairs)
    };
    spans.sort_by_key(|span| span.start);
    if language == Language::Php {
        extra_decisions = php::match_arms(tokens, pairs, &spans);
    }
    let mut ctx = ExtractCtx {
        lexed,
        tokens,
        orig_indices,
        language,
        pairs,
        extra_decisions,
        spans: spans.into_iter().peekable(),
        result: Structure {
            incomplete: fn_incomplete,
            ..Structure::default()
        },
        active: Vec::new(),
        controls: Vec::new(),
        braces: Vec::new(),
        brace_controls: vec![None; tokens.len()],
        skip_while: vec![false; tokens.len()],
        depths: Vec::new(),
        depth_events: BTreeMap::new(),
    };
    for (index, token) in tokens.iter().enumerate() {
        ctx.step(index, token);
    }
    ctx.result
}

struct Active {
    function: usize,
    body: usize,
    end: usize,
    control_base: usize,
}

#[derive(Default)]
struct ControlOutcome {
    nested_until: Option<usize>,
    trailing_while: bool,
    verified_catch: bool,
}

struct ExtractCtx<'a, 't> {
    lexed: &'a Lexed<'t>,
    tokens: &'a [Token<'t>],
    orig_indices: Option<&'a [usize]>,
    language: Language,
    pairs: &'a Delimiters,
    extra_decisions: Vec<bool>,
    spans: Peekable<IntoIter<Span<'a>>>,
    result: Structure,
    active: Vec<Active>,
    controls: Vec<usize>,
    braces: Vec<usize>,
    brace_controls: Vec<Option<Control>>,
    skip_while: Vec<bool>,
    depths: Vec<usize>,
    depth_events: BTreeMap<usize, Vec<(usize, bool)>>,
}

impl<'a, 't> ExtractCtx<'a, 't> {
    fn step(&mut self, index: usize, token: &Token<'t>) {
        self.apply_depth_events(index);
        self.pop_finished_frames(index);
        self.open_matching_spans(index, token);
        if token.literal() {
            return;
        }
        let current_control = self.update_brace_stack(index, token);
        let kw = keyword(token.spelling(), self.language);
        let kind = control(&kw, self.language);
        let arm = self.language == Language::Rust
            && token.is("=>")
            && current_control == Some(Control::Match);
        if arm && empty_err_arm(self.tokens, self.pairs, index) {
            self.result.swallowed.push(SwallowedError {
                line: token.line,
                message: "Err match arm ignores the error",
            });
        }
        let outcome = kind
            .map(|k| self.process_control(index, token, &kw, k))
            .unwrap_or_default();
        self.record_body_decision(index, &kw, kind, outcome, arm);
    }

    fn apply_depth_events(&mut self, index: usize) {
        if let Some(events) = self.depth_events.remove(&index) {
            for (function, enter) in events {
                if enter {
                    self.depths[function] += 1;
                } else {
                    self.depths[function] -= 1;
                }
            }
        }
    }

    fn pop_finished_frames(&mut self, index: usize) {
        while let Some(frame) = self.active.last().filter(|frame| frame.end < index) {
            self.controls.truncate(frame.control_base);
            self.active.pop();
        }
        let control_base = self.active.last().map_or(0, |frame| frame.control_base);
        while self.controls[control_base..]
            .last()
            .is_some_and(|&end| end < index)
        {
            self.controls.pop();
        }
    }

    fn open_matching_spans(&mut self, index: usize, token: &Token<'t>) {
        while self.spans.peek().is_some_and(|span| span.start == index) {
            if let Some(span) = self.spans.next() {
                self.enter_function_span(span, token);
            }
        }
    }

    fn enter_function_span(&mut self, span: Span<'a>, token: &Token<'t>) {
        let end_line = self.tokens[span.end].end_line;
        self.active.push(Active {
            function: self.result.functions.len(),
            body: span.body,
            end: span.end,
            control_base: self.controls.len(),
        });
        self.result.functions.push(FunctionMetrics {
            name: if span.name.is_empty() {
                format!("<anonymous:{}>", token.line)
            } else if self.language == Language::CSharp {
                csharp::display_name(token.text, span.name)
            } else {
                span.name.into()
            },
            start_line: token.line,
            end_line,
            sloc: self.lexed.sloc_between(token.line, end_line),
            cc: 1,
            max_nesting: 0,
            param_count: span.params,
        });
        self.result.add_profile();
        self.depths.push(0usize);
        if span.try_body && is(self.tokens, span.body, "{") {
            self.brace_controls[span.body] = Some(Control::Try);
        }
        // A Swift closure with an explicit signature starts its body after 'in'.
        let body = if is(self.tokens, span.body, "{") || self.language == Language::Swift {
            &self.tokens[span.body + 1..span.end]
        } else if self.language == Language::CSharp {
            &self.tokens[span.body..=span.end]
        } else {
            &[]
        };
        if !span.try_body
            && !self.crosses_cut(span.body, span.end)
            && let Some(site) = placeholders::sole_body(body, self.language)
        {
            self.result.placeholders.push(site);
        }
        self.result.bodies.push(FunctionBody {
            start_line: self.tokens[span.body].line,
            end_line,
        });
    }

    fn update_brace_stack(&mut self, index: usize, token: &Token<'t>) -> Option<Control> {
        if matches!(token.spelling(), "{" | "${") {
            self.braces.push(index);
        }
        let current_control = self
            .braces
            .last()
            .copied()
            .and_then(|i| self.brace_controls[i]);
        if token.is("}") {
            self.braces.pop();
        }
        current_control
    }

    fn process_control(
        &mut self,
        index: usize,
        token: &Token<'t>,
        kw: &str,
        kind: Control,
    ) -> ControlOutcome {
        let member = index
            .checked_sub(1)
            .is_some_and(|prior| member_access(self.tokens[prior].spelling(), self.language));
        let in_header = self.active.last().is_some_and(|frame| index < frame.body);
        if member || in_header {
            return ControlOutcome::default();
        }
        let trailing_while = kw == "while" && self.skip_while[index];
        let catch = kind == Control::Catch;
        let handler =
            catch && handler_context(self.tokens, self.pairs, &self.brace_controls, index);
        let mut outcome = ControlOutcome {
            nested_until: None,
            trailing_while,
            verified_catch: handler,
        };
        if !trailing_while
            && let Some((body, end)) =
                control_body(self.tokens, self.pairs, index, kind, self.language)
        {
            outcome.nested_until = self.record_control_body(index, token, kind, body, end, handler);
        } else if handler {
            self.record_incomplete_handler(index, token);
        }
        outcome
    }

    fn record_control_body(
        &mut self,
        index: usize,
        token: &Token<'t>,
        kind: Control,
        body: usize,
        end: usize,
        handler: bool,
    ) -> Option<usize> {
        let active_control = kind != Control::Catch || handler;
        if active_control {
            self.schedule_depth_span(body, end);
            if is(self.tokens, body, "{") {
                self.brace_controls[body] = Some(kind);
            }
        }
        if handler {
            self.record_verified_handler(index, token.line, body, end);
        }
        if kind == Control::Do
            && self
                .tokens
                .get(end + 1)
                .is_some_and(|tok| keyword_eq(tok, "while", self.language))
        {
            self.skip_while[end + 1] = true;
        }
        let adds_nesting = !matches!(kind, Control::Catch | Control::Finally)
            || (self.language == Language::Php && kind == Control::Finally);
        adds_nesting.then_some(end)
    }

    fn schedule_depth_span(&mut self, body: usize, end: usize) {
        if let Some(frame) = self.active.last().filter(|frame| body <= frame.end) {
            self.depth_events
                .entry(body)
                .or_default()
                .push((frame.function, true));
            self.depth_events
                .entry(end.min(frame.end) + 1)
                .or_default()
                .push((frame.function, false));
        }
    }

    fn record_verified_handler(&mut self, index: usize, line: u32, body: usize, end: usize) {
        let (breadth, binding) = brace_handler(&self.tokens[index + 1..body], self.language);
        let shape = if self.crosses_cut(body, end) {
            BodyShape::Unknown
        } else {
            body_shape(&self.tokens[body + 1..end], self.language, binding)
        };
        record_handler(&mut self.result, line, breadth, shape);
    }

    fn record_incomplete_handler(&mut self, index: usize, token: &Token<'t>) {
        let first = index + 1;
        let breadth = if is(self.tokens, first, "(") {
            self.pairs
                .partner(first)
                .map_or(HandlerBreadth::Unknown, |close| {
                    brace_handler(&self.tokens[first..=close], self.language).0
                })
        } else {
            brace_handler(&[], self.language).0
        };
        record_handler(&mut self.result, token.line, breadth, BodyShape::Unknown);
    }

    fn record_body_decision(
        &mut self,
        index: usize,
        kw: &str,
        kind: Option<Control>,
        outcome: ControlOutcome,
        arm: bool,
    ) {
        let Some(frame) = self.active.last().filter(|frame| index >= frame.body) else {
            return;
        };
        let allow_decision =
            !outcome.trailing_while && (kind != Some(Control::Catch) || outcome.verified_catch);
        if allow_decision
            && decision(
                self.tokens,
                index,
                kw,
                self.language,
                arm || self.extra_decisions.get(index) == Some(&true),
            )
        {
            self.result
                .record_decision(frame.function, self.depths[frame.function], kw);
        }
        if let Some(end) = outcome.nested_until {
            self.controls.push(end.min(frame.end));
            let function = &mut self.result.functions[frame.function];
            function.max_nesting = function
                .max_nesting
                .max((self.controls.len() - frame.control_base) as u32);
        }
    }

    fn crosses_cut(&self, start: usize, end: usize) -> bool {
        let orig_start = self.orig_indices.map_or(start, |map| map[start]);
        let orig_end = self.orig_indices.map_or(end, |map| map[end]);
        let cut = self
            .lexed
            .clone_cuts
            .partition_point(|&cut| cut <= orig_start);
        self.lexed
            .clone_cuts
            .get(cut)
            .is_some_and(|&cut| cut <= orig_end)
    }
}

fn record_handler(result: &mut Structure, line: u32, breadth: HandlerBreadth, body: BodyShape) {
    result.handlers.push(HandlerSite {
        line,
        breadth,
        body,
    });
    if body == BodyShape::Empty {
        result.swallowed.push(SwallowedError {
            line,
            message: "Catch body is empty",
        });
    }
}

#[cfg(test)]
mod tests {
    use super::decisions::{
        Control, continues_after_close, control, control_body, decision, empty_err_arm,
        is_member_property, keyword, keyword_eq, unbraced_body_end, unbraced_line_continues,
    };
    use super::functions::{body_after_type, expression_ends, generic_open};
    use super::*;
    use crate::lexer::lex;
    use crate::structure::tests::assert_functions;

    #[test]
    fn control_words_after_member_access_do_not_count_as_decisions() {
        let cases = [
            (Language::Cpp, "object->if"),
            (Language::Php, "<?php $object?->if();"),
        ];

        let decisions = cases.map(|(language, source)| {
            let lexed = lex(source, language);
            lexed
                .tokens
                .iter()
                .position(|token| token.spelling() == "if")
                .map(|at| decision(&lexed.tokens, at, "if", language, false))
        });

        assert_eq!(decisions, [Some(false), Some(false)]);
    }

    #[test]
    fn cpp_without_directives_preserves_incomplete_delimiters() {
        let lexed = lex("struct Incomplete {", Language::Cpp);
        let pairs = Delimiters::new(&lexed.tokens);

        let result = extract(&lexed, Language::Cpp, &pairs);

        assert!(result.incomplete);
    }

    #[test]
    fn cpp_unfinished_requires_expression_marks_structure_incomplete() {
        let lexed = lex(
            "template <typename T> void check() requires requires (T value)",
            Language::Cpp,
        );
        let pairs = Delimiters::new(&lexed.tokens);

        let result = extract(&lexed, Language::Cpp, &pairs);

        assert!(!lexed.incomplete && !pairs.incomplete);
        assert!(result.incomplete);
    }

    #[test]
    fn cpp_constructor_initializers_are_not_separate_function_definitions() {
        let lexed = lex(
            "Widget::Widget() : first(0), second{1} { work(); }",
            Language::Cpp,
        );
        let pairs = Delimiters::new(&lexed.tokens);

        let (spans, incomplete) = functions(&lexed.tokens, Language::Cpp, &pairs);
        let names: Vec<_> = spans.iter().map(|span| span.name).collect();

        assert!(!incomplete);
        assert_eq!(names, ["Widget"]);
    }

    #[test]
    fn cpp_member_call_before_a_brace_is_not_a_function_definition() {
        let lexed = lex("object->method() {}", Language::Cpp);
        let pairs = Delimiters::new(&lexed.tokens);

        let (spans, incomplete) = functions(&lexed.tokens, Language::Cpp, &pairs);

        assert!(!incomplete);
        assert!(spans.is_empty());
    }

    #[test]
    fn typescript_arrow_ends_at_the_next_statement_after_type_assertions() {
        let source = concat!(
            "type Mapper<T> = (value: T) => T\n",
            "const evaluate = async (value: Num): Num =>\n",
            "  value\n",
            "  satisfies Num\n",
            "const identity = value => value\n",
        );
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[
                ("evaluate", 2, 4, 3, 1, 0, 1),
                ("identity", 5, 5, 1, 1, 0, 1),
            ],
            &[(3, 4), (5, 5)],
        );
    }

    #[test]
    fn javascript_controls_count_do_while_once_and_report_empty_handlers() {
        let source = concat!(
            "const generate = function* (seed = 0) {\n",
            "  // Generate only when data is available.\n",
            "  do {\n",
            "    if (seed) yield seed;\n",
            "  } while (seed);\n",
            "  for await (const item of items) return item;\n",
            "  try {\n",
            "    if (seed) throw Error();\n",
            "  } catch (error) {}\n",
            "  const options: {flag?: boolean} = {};\n",
            "  return seed ? options?.if() ?? seed : seed;\n",
            "};\n",
        );
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("generate", 1, 12, 11, 9, 2, 1)], &[(1, 12)]);
        assert_eq!(
            result
                .swallowed
                .iter()
                .map(|error| (error.line, error.message))
                .collect::<Vec<_>>(),
            [(9, "Catch body is empty")],
        );
    }

    #[test]
    fn java_switch_arrows_are_arms_and_nested_lambdas_still_count() {
        let source = concat!(
            "class Dispatch {\n",
            "  int simulate(List<? extends E> events) throws IOException {\n",
            "    switch (events.size()) {\n",
            "      case 0 -> run();\n",
            "      default -> {\n",
            "        var apply = a -> a > 0 ? a : 0;\n",
            "        if (events.isEmpty()) return 0;\n",
            "      }\n",
            "    }\n",
            "    switch (events.size()) {\n",
            "      case 1: var adjust = a -> a; break;\n",
            "      default: break;\n",
            "    }\n",
            "    return 1;\n",
            "  }\n",
            "}\n",
        );
        let lexed = lex(source, Language::Java);
        let result = extract(&lexed, Language::Java, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[
                ("simulate", 2, 15, 14, 4, 2, 1),
                ("apply", 6, 6, 1, 2, 0, 1),
                ("adjust", 11, 11, 1, 1, 0, 1),
            ],
            &[(2, 15), (6, 6), (11, 11)],
        );
    }

    #[test]
    fn rust_closures_keep_typed_and_expression_bodies_separate_from_match_arms() {
        let source = concat!(
            "fn evaluate<T>(item: T) -> Result<(), E> {\n",
            "    let execute = move || -> Result<(), E> { try_run()?; Ok(()) };\n",
            "    let step = |value|\n",
            "        value || ready();\n",
            "    match item {\n",
            "        Result::Err(_) => {},\n",
            "        Ok(_) => { if step(true) {} },\n",
            "        _ => (),\n",
            "    }\n",
            "    execute()\n",
            "}\n",
        );
        let lexed = lex(source, Language::Rust);
        let result = extract(&lexed, Language::Rust, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[
                ("evaluate", 1, 11, 11, 4, 2, 1),
                ("execute", 2, 2, 1, 1, 0, 0),
                ("step", 3, 4, 2, 2, 0, 1),
            ],
            &[(1, 11), (2, 2), (4, 4)],
        );
        assert_eq!(
            result
                .swallowed
                .iter()
                .map(|error| (error.line, error.message))
                .collect::<Vec<_>>(),
            [(6, "Err match arm ignores the error")],
        );
    }

    #[test]
    fn control_bodies_end_at_balanced_blocks_semicolons_and_line_breaks() {
        for (language, source, kind, expected) in [
            (
                Language::Node,
                "if (ok) run(); next()",
                Control::Conditional,
                Some(("run", ";")),
            ),
            (
                Language::Node,
                "if (ok)\n run()\n next()",
                Control::Conditional,
                Some(("run", ")")),
            ),
            (
                Language::Node,
                "if (ok) }",
                Control::Conditional,
                Some(("}", ")")),
            ),
            (
                Language::Node,
                "if (ok) return { value: 0 };",
                Control::Conditional,
                Some(("return", "}")),
            ),
            (Language::Node, "if (ok) run()", Control::Conditional, None),
            (
                Language::Node,
                "if (ok) { run()",
                Control::Conditional,
                None,
            ),
            (Language::Node, "if ok {}", Control::Conditional, None),
            (Language::Node, "if (ok {}", Control::Conditional, None),
            (Language::Node, "else if (ok) {}", Control::Else, None),
            (
                Language::Node,
                "else { run(); }",
                Control::Else,
                Some(("{", "}")),
            ),
            (
                Language::Node,
                "for await (const item of items) {}",
                Control::Loop,
                Some(("{", "}")),
            ),
            (
                Language::Java,
                "try (var item = open()) {}",
                Control::Try,
                Some(("{", "}")),
            ),
            (
                Language::Java,
                "try (var item = open()) run();",
                Control::Try,
                None,
            ),
            (
                Language::Java,
                "switch (value) run();",
                Control::Match,
                None,
            ),
            (
                Language::Rust,
                "if check(call()) {}",
                Control::Conditional,
                Some(("{", "}")),
            ),
            (Language::Rust, "if check(); {}", Control::Conditional, None),
            (
                Language::Rust,
                "if check() } {}",
                Control::Conditional,
                None,
            ),
        ] {
            let lexed = lex(source, language);
            let pairs = Delimiters::new(&lexed.tokens);
            let body = control_body(&lexed.tokens, &pairs, 0, kind, language);

            assert_eq!(
                body.map(|(start, end)| (lexed.tokens[start].text, lexed.tokens[end].text)),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn a_multiline_unbraced_control_ends_at_its_body_not_its_header() {
        let lexed = lex("if (ok)\n run()\n next()", Language::Node);
        let pairs = Delimiters::new(&lexed.tokens);

        assert_eq!(
            control_body(
                &lexed.tokens,
                &pairs,
                0,
                Control::Conditional,
                Language::Node
            ),
            Some((4, 6)),
        );
    }

    #[test]
    fn a_try_resource_header_must_have_parentheses() {
        let lexed = lex("try [resource] {}", Language::Java);
        let pairs = Delimiters::new(&lexed.tokens);

        assert_eq!(
            control_body(&lexed.tokens, &pairs, 0, Control::Try, Language::Java),
            None
        );
    }

    #[test]
    fn empty_rust_error_arms_require_a_direct_pattern_and_an_entire_empty_body() {
        for (source, expected) in [
            ("Err(_) => {},", true),
            ("{ Err(_) => (), }", true),
            ("{ Err(_) => () }", true),
            ("{ Result::Err(_) => {} }", true),
            ("{ Ok(_), Err(error) => {}, }", true),
            ("{ Ok(_) | Err(_) => () }", false),
            ("{ Other(Err(_)) => {} }", false),
            ("{ _ => () }", false),
            ("{ Err(_) => () + () }", false),
            ("{ Err(_) => { report() } }", false),
            ("(value) => {}", false),
            ("Err(_) => ()", false),
            ("Err(_) =>", false),
            (") => {}", false),
            ("=> {}", false),
        ] {
            let lexed = lex(source, Language::Rust);
            let pairs = Delimiters::new(&lexed.tokens);
            let Some(arrow) = lexed.tokens.iter().position(|token| token.is("=>")) else {
                panic!("Missing arm arrow in {source}");
            };

            assert_eq!(
                empty_err_arm(&lexed.tokens, &pairs, arrow),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn decisions_exclude_members_wildcards_and_optional_parameter_markers() {
        for (language, source, decision_index, expected) in [
            (Language::Node, "if (flag)", 0, true),
            (Language::Node, "object.if()", 2, false),
            (Language::Node, "object?.if()", 2, false),
            (Language::Node, "object?.if()", 1, true),
            (Language::Node, "left ??= right", 1, true),
            (Language::Node, "field?: boolean", 1, false),
            (Language::Node, "value ? yes : no", 1, true),
            (Language::Java, "Map<? super E>", 2, false),
            (Language::Java, "Map<E, ?>", 4, false),
            (Language::Java, "flag ? yes : no", 1, true),
            (Language::Rust, "module::case", 2, false),
            (Language::Rust, "run()?", 3, false),
            (Language::Rust, "item && ready", 1, true),
            (Language::Python, "if flag", 0, false),
        ] {
            let lexed = lex(source, language);

            assert_eq!(
                decision(
                    &lexed.tokens,
                    decision_index,
                    lexed.tokens[decision_index].text,
                    language,
                    false
                ),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn brace_methods_need_declaration_headers_and_keep_assigned_names() {
        let source = concat!(
            "function* stream<T extends Pair<A, B>>(value: T): T { yield value; }\n",
            "const handlers = { event: async function (value) { return value; }, }\n",
            "const echo = function(value): {value: T} { return {value}; };\n",
            "const object = { $work<T>(request: T) { return request; } };\n",
            "consume(function () {});\n",
            "object.event()\n",
            "{ unrelated(); }\n",
            "new Stream()\n",
            "{ unrelated(); }\n",
        );
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[
                ("stream", 1, 1, 1, 1, 0, 1),
                ("event", 2, 2, 1, 1, 0, 1),
                ("echo", 3, 3, 1, 1, 0, 1),
                ("$work", 4, 4, 1, 1, 0, 1),
                ("<anonymous:5>", 5, 5, 1, 1, 0, 0),
            ],
            &[(1, 1), (2, 2), (3, 3), (4, 4), (5, 5)],
        );
    }

    #[test]
    fn adjacent_loops_and_else_arms_keep_separate_nesting() {
        let source = concat!(
            "function choose(flag) {\n",
            "    if (flag) run();\n",
            "    while (flag) { if (ready()) run(); }\n",
            "    if (flag) {} else { if (ready()) run(); }\n",
            "}\n",
        );
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("choose", 1, 5, 5, 6, 2, 1)], &[(1, 5)]);
    }

    #[test]
    fn top_level_rust_closure_begins_measuring_at_its_first_control() {
        let source = "|| if ready() { if enabled() { 1 } else { 0 } } else { 0 }";
        let lexed = lex(source, Language::Rust);
        let result = extract(&lexed, Language::Rust, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("<anonymous:1>", 1, 1, 1, 3, 2, 0)], &[(1, 1)]);
    }

    #[test]
    fn rust_match_in_a_const_generic_header_is_outside_the_function_body() {
        let source = "fn build() -> Array<{ match input { Err(_) => (), _ => () }; 1 }> {}";
        let lexed = lex(source, Language::Rust);
        let result = extract(&lexed, Language::Rust, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("build", 1, 1, 1, 1, 0, 0)], &[(1, 1)]);
        assert!(result.swallowed.is_empty());
    }

    #[test]
    fn control_keywords_respect_the_brace_language() {
        for (language, keyword, expected) in [
            (Language::Node, "else", Some(Control::Else)),
            (Language::Node, "elseif", None),
            (Language::Node, "foreach", None),
            (Language::Node, "try", Some(Control::Try)),
            (Language::Node, "finally", Some(Control::Finally)),
            (Language::Node, "switch", Some(Control::Match)),
            (Language::Node, "match", None),
            (Language::Php, "elseif", Some(Control::Conditional)),
            (Language::Php, "foreach", Some(Control::Loop)),
            (Language::Php, "finally", Some(Control::Finally)),
            (Language::Rust, "do", None),
            (Language::Rust, "switch", None),
            (Language::Rust, "catch", None),
            (Language::Rust, "finally", None),
            (Language::Rust, "match", Some(Control::Match)),
        ] {
            assert!(
                control(keyword, language) == expected,
                "{language:?} {keyword}"
            );
        }
    }

    #[test]
    fn branching_tokens_in_template_text_stay_literal() {
        let source = "function f() { return `${first}if${second}`; }";
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("f", 1, 1, 1, 1, 0, 0)], &[(1, 1)]);
    }

    #[test]
    fn catch_and_finally_do_not_add_nesting_to_their_controls() {
        let source = concat!(
            "function handle() {\n",
            "  try {} catch (error) { if (shouldThrow) throw error; }\n",
            "  finally { if (open) close(); }\n",
            "}\n",
        );
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("handle", 1, 4, 4, 4, 1, 0)], &[(1, 4)]);
        assert!(result.swallowed.is_empty());
    }

    #[test]
    fn arrows_inside_match_arm_blocks_are_not_match_arms() {
        let source =
            "fn run() { match input { Ok(_) => { pattern! { Err(_) => () } }, Err(_) => () } }";
        let lexed = lex(source, Language::Rust);
        let result = extract(&lexed, Language::Rust, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("run", 1, 1, 1, 3, 1, 0)], &[(1, 1)]);
        assert_eq!(result.swallowed.len(), 1);
        assert_eq!(
            result.swallowed[0].message,
            "Err match arm ignores the error"
        );
    }

    #[test]
    fn javascript_asi_requires_a_line_break_and_accepts_literals_and_closed_groups() {
        for (source, end) in [
            ("(flag) return value;", 5),
            ("123\nnext();", 1),
            ("run()\nnext();", 3),
            ("value\nnext();", 1),
        ] {
            let lexed = lex(source, Language::Node);
            let pairs = Delimiters::new(&lexed.tokens);

            assert_eq!(
                expression_ends(&lexed.tokens, Language::Node, &pairs)[0],
                end,
                "{source}"
            );
        }
    }

    #[test]
    fn partial_type_alias_requires_an_identifier_before_its_assignment() {
        let source = "type 0 = (input) => input;";
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("<anonymous:1>", 1, 1, 1, 1, 0, 1)], &[(1, 1)]);
    }

    #[test]
    fn java_switch_returns_to_arm_context_after_a_nested_block() {
        let source = concat!(
            "int route(Tag tag) {\n",
            "  return switch (tag) {\n",
            "    case START -> { yield 1; }\n",
            "    case STOP -> 0;\n",
            "    default -> 2;\n",
            "  };\n",
            "}\n",
        );
        let lexed = lex(source, Language::Java);
        let result = extract(&lexed, Language::Java, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("route", 1, 7, 7, 3, 1, 1)], &[(1, 7)]);
    }

    #[test]
    fn an_empty_spaced_rust_closure_has_no_parameters() {
        let source = "let compute = | | -> (bool, usize) { (true, 1) };";
        let lexed = lex(source, Language::Rust);
        let result = extract(&lexed, Language::Rust, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("compute", 1, 1, 1, 1, 0, 0)], &[(1, 1)]);
    }

    #[test]
    fn generator_functions_and_methods_use_their_own_header_start() {
        let source = concat!(
            "function *\n",
            "    stream(value) { yield value; }\n",
            "class Machine {\n",
            "    *\n",
            "    step(value) { yield value; }\n",
            "}\n",
        );
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[("stream", 1, 2, 2, 1, 0, 1), ("step", 5, 5, 1, 1, 0, 1)],
            &[(2, 2), (5, 5)],
        );
    }

    #[test]
    fn method_return_headers_are_language_specific() {
        for (language, source) in [
            (Language::Node, "function bad() throws Trouble {}"),
            (Language::Java, "Answer bad(): Answer {}"),
            (Language::Node, "function bad() { => fragment }"),
        ] {
            let lexed = lex(source, language);
            let result = extract(&lexed, language, &Delimiters::new(&lexed.tokens));

            assert_functions(&result, &[], &[]);
        }
    }

    #[test]
    fn a_call_before_a_new_block_does_not_become_a_method() {
        let source = concat!(
            "probe()\n",
            "{ unrelated(); }\n",
            "function run()\n",
            "{ return 1; }\n",
            "const saved = function()\n",
            "{ return 2; };\n",
            "class Sample {\n",
            "    read()\n",
            "    : Result { return 3; }\n",
            "    quick() {}\n",
            "}\n",
        );
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[
                ("run", 3, 4, 2, 1, 0, 0),
                ("saved", 5, 6, 2, 1, 0, 0),
                ("read", 8, 9, 2, 1, 0, 0),
                ("quick", 10, 10, 1, 1, 0, 0),
            ],
            &[(4, 4), (6, 6), (9, 9), (10, 10)],
        );
    }

    #[test]
    fn malformed_type_headers_cannot_cross_statement_boundaries() {
        let lexed = lex("A < T; R >", Language::Node);
        assert_eq!(generic_open(&lexed.tokens, 5), None);

        for source in [
            "Result; other {}",
            "Result = value {}",
            "Result => value {}",
            "Result) {}",
            "Result} {}",
        ] {
            let lexed = lex(source, Language::Node);
            let pairs = Delimiters::new(&lexed.tokens);
            assert_eq!(body_after_type(&lexed.tokens, &pairs, 0), None, "{source}");
        }
    }

    #[test]
    fn object_return_type_does_not_start_the_function_body() {
        let source = concat!(
            "const measure = function (seed): { result: number }\n",
            "{\n",
            "  return { result: seed ? 1 : 0 };\n",
            "};\n",
        );
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("measure", 1, 4, 4, 2, 0, 1)], &[(2, 4)]);
    }

    #[test]
    fn a_ternary_colon_does_not_start_an_arrow_return_type() {
        let source = "const result = choose ? true : value => value;";
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("<anonymous:1>", 1, 1, 1, 1, 0, 1)], &[(1, 1)]);
    }

    #[test]
    fn expression_functions_include_decisions_at_their_last_token() {
        let source = "const read = () => model?.;\nconst next = () => fallback;\n";
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[("read", 1, 1, 1, 2, 0, 0), ("next", 2, 2, 1, 1, 0, 0)],
            &[(1, 1), (2, 2)],
        );
    }

    #[test]
    fn an_unbraced_control_includes_a_nested_header_at_its_last_token() {
        let source = concat!(
            "function run(ok) {\n",
            "  if (ok) while\n",
            "    (ready()) work();\n",
            "}\n",
        );
        let lexed = lex(source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("run", 1, 4, 4, 3, 2, 1)], &[(1, 4)]);
    }

    #[test]
    fn php_keywords_are_case_insensitive_unlike_other_brace_languages() {
        assert_eq!(keyword("IF", Language::Php), "if");
        assert_eq!(keyword("IF", Language::Node), "IF");

        let php = lex("<?php WHILE other", Language::Php);
        assert!(keyword_eq(&php.tokens[0], "while", Language::Php));
        assert!(!keyword_eq(&php.tokens[1], "while", Language::Php));

        let node = lex("WHILE", Language::Node);
        assert!(!keyword_eq(&node.tokens[0], "while", Language::Node));

        let source = concat!(
            "<?php\n",
            "FUNCTION walk($items) {\n",
            "    DO { $items = next($items); } WHILE ($items);\n",
            "    IF ($items) { FOREACH ($items as $x) { return $x; } } ELSEIF ($items) { return 0; }\n",
            "    TRY { run(); } FINALLY { IF ($items) { done(); } }\n",
            "}\n",
        );
        let lexed = lex(source, Language::Php);
        let result = extract(&lexed, Language::Php, &Delimiters::new(&lexed.tokens));
        assert_functions(&result, &[("walk", 2, 6, 5, 6, 2, 1)], &[(2, 6)]);
    }

    fn js_decision_load(body: &str) -> (u64, u64, u64) {
        let source = format!("function f(ok, ready, flag, check, arr) {{ if (ok) {body} }}\n");
        let lexed = lex(&source, Language::Node);
        let result = extract(&lexed, Language::Node, &Delimiters::new(&lexed.tokens));
        let profile = &result.decisions[0];
        let depth0_logical = profile
            .histogram
            .get(&(0, crate::evidence::DecisionKind::Logical))
            .copied()
            .unwrap_or(0);
        let depth1_logical = profile
            .histogram
            .get(&(1, crate::evidence::DecisionKind::Logical))
            .copied()
            .unwrap_or(0);
        (profile.load.unwrap_or(0), depth0_logical, depth1_logical)
    }

    #[test]
    fn unbraced_js_call_continuation_preserves_depth_across_newline() {
        let inline = js_decision_load("return check(ready && flag);");
        let wrapped = js_decision_load("return check\n(ready && flag);");

        assert_eq!(inline, (3, 0, 1));
        assert_eq!(wrapped, inline);
    }

    #[test]
    fn unbraced_js_subscript_continuation_preserves_depth_across_newline() {
        let inline = js_decision_load("return arr[ready && flag];");
        let wrapped = js_decision_load("return arr\n[ready && flag];");

        assert_eq!(inline, (3, 0, 1));
        assert_eq!(wrapped, inline);
    }

    #[test]
    fn unbraced_js_restricted_return_terminates_before_next_line_unary_plus() {
        let explicit = js_decision_load("return;\n +ready && check();");
        let implicit = js_decision_load("return\n +ready && check();");

        assert_eq!(explicit, (2, 1, 0));
        assert_eq!(implicit, explicit);
    }

    #[test]
    fn unbraced_js_postfix_increment_terminates_before_next_line_paren() {
        let explicit = js_decision_load("ready++;\n(flag && check());");
        let implicit = js_decision_load("ready++\n(flag && check());");

        assert_eq!(explicit, (2, 1, 0));
        assert_eq!(implicit, explicit);
    }

    #[test]
    fn unbraced_js_postfix_decrement_terminates_before_next_line_bracket() {
        let explicit = js_decision_load("ready--;\n[flag && check()];");
        let implicit = js_decision_load("ready--\n[flag && check()];");

        assert_eq!(explicit, (2, 1, 0));
        assert_eq!(implicit, explicit);
    }

    #[test]
    fn unbraced_js_tagged_template_continuation_preserves_depth_across_newline() {
        let inline = js_decision_load("return check`y` && flag;");
        let wrapped = js_decision_load("return check\n`y` && flag;");

        assert_eq!(inline, (3, 0, 1));
        assert_eq!(wrapped, inline);
    }

    #[test]
    fn unbraced_js_keyword_member_call_preserves_depth_across_newline() {
        let inline = js_decision_load("return arr.get(ready && flag);");
        let wrapped = js_decision_load("return arr.get\n(ready && flag);");

        assert_eq!(inline, (3, 0, 1));
        assert_eq!(wrapped, inline);
    }

    #[test]
    fn unbraced_js_keyword_member_subscript_preserves_depth_across_newline() {
        let inline = js_decision_load("return arr.default[ready && flag];");
        let wrapped = js_decision_load("return arr.default\n[ready && flag];");

        assert_eq!(inline, (3, 0, 1));
        assert_eq!(wrapped, inline);
    }

    #[test]
    fn unbraced_js_optional_keyword_member_call_preserves_depth_across_newline() {
        let inline = js_decision_load("return arr?.default(ready && flag);");
        let wrapped = js_decision_load("return arr?.default\n(ready && flag);");

        assert_eq!(inline, (5, 0, 1));
        assert_eq!(wrapped, inline);
    }

    #[test]
    fn unbraced_js_keyword_member_tagged_template_preserves_depth_across_newline() {
        let inline = js_decision_load("return arr.default`y` && flag;");
        let wrapped = js_decision_load("return arr.default\n`y` && flag;");

        assert_eq!(inline, (3, 0, 1));
        assert_eq!(wrapped, inline);
    }

    #[test]
    fn newline_before_the_first_else_body_token_does_not_end_the_body() {
        let lexed = lex("else\nrun();", Language::Node);
        let pairs = Delimiters::new(&lexed.tokens);

        let body = unbraced_body_end(&lexed.tokens, &pairs, 1, Language::Node);

        assert_eq!(body, Some((1, 4)));
    }

    #[test]
    fn java_return_can_continue_after_a_newline() {
        let lexed = lex("return\nvalue;", Language::Java);
        let pairs = Delimiters::new(&lexed.tokens);

        let body = unbraced_body_end(&lexed.tokens, &pairs, 0, Language::Java);

        assert_eq!(body, Some((0, 2)));
    }

    #[test]
    fn javascript_prefix_operator_continues_on_the_next_line() {
        let lexed = lex("typeof\nvalue", Language::Node);
        let pairs = Delimiters::new(&lexed.tokens);

        assert!(unbraced_line_continues(
            &lexed.tokens,
            &pairs,
            1,
            Language::Node
        ));
    }

    #[test]
    fn javascript_callee_alone_does_not_continue_into_a_new_statement() {
        let lexed = lex("value\nother()", Language::Node);
        let pairs = Delimiters::new(&lexed.tokens);

        assert!(!unbraced_line_continues(
            &lexed.tokens,
            &pairs,
            1,
            Language::Node
        ));
    }

    #[test]
    fn javascript_statement_keyword_cannot_be_called_across_a_newline() {
        let lexed = lex("debugger\n(ready && flag);", Language::Node);
        let pairs = Delimiters::new(&lexed.tokens);

        let continues = unbraced_line_continues(&lexed.tokens, &pairs, 1, Language::Node);

        assert!(!continues);
    }

    #[test]
    fn javascript_string_literal_does_not_continue_the_previous_expression() {
        let lexed = lex("value\n\"label\";", Language::Node);
        let pairs = Delimiters::new(&lexed.tokens);

        let continues = unbraced_line_continues(&lexed.tokens, &pairs, 1, Language::Node);

        assert!(!continues);
    }

    #[test]
    fn private_field_name_requires_member_access_before_the_hash() {
        let access = lex("receiver.#return", Language::Node);
        let declaration = lex("class Widget { #return; }", Language::Node);

        assert!(is_member_property(&access.tokens, 3, Language::Node));
        assert!(!is_member_property(&declaration.tokens, 4, Language::Node));
    }

    #[test]
    fn javascript_control_head_continues_to_the_unbraced_body() {
        let lexed = lex("if (ready)\nrun()", Language::Node);
        let pairs = Delimiters::new(&lexed.tokens);

        assert!(unbraced_line_continues(
            &lexed.tokens,
            &pairs,
            4,
            Language::Node
        ));
    }

    #[test]
    fn javascript_object_close_is_not_a_template_interpolation() {
        let lexed = lex("({ value: 1 })", Language::Node);
        let pairs = Delimiters::new(&lexed.tokens);

        assert!(!continues_after_close(
            &lexed.tokens,
            &pairs,
            5,
            Language::Node
        ));
    }
}
