use std::collections::BTreeSet;

use crate::evidence::{BodyShape, HandlerSite, body_shape, placeholders, python_handler};
use hookah_domain::slop::FunctionMetrics;

use super::{
    Delimiters, FunctionBody, Language, Lexed, Structure, SwallowedError, Token, is,
    parameter_count,
};

struct Statement {
    start: usize,
    end: usize,
    indent: u32,
    colon: Option<usize>,
    suite_end: usize,
}

pub(super) fn extract(lexed: &Lexed<'_>, pairs: &Delimiters) -> Structure {
    let tokens = &lexed.tokens;
    let statements = statements(tokens, pairs);
    let lambda_ends = lambda_ends(tokens, pairs);
    let mut active: Vec<Frame> = Vec::new();
    let mut controls: Vec<usize> = Vec::new();
    let mut depth_controls: Vec<usize> = Vec::new();
    let mut protected_suites = BTreeSet::new();
    let mut abstract_indent = None;
    let mut result = Structure::default();

    for (index, statement) in statements.iter().enumerate() {
        while active.last().is_some_and(|frame| frame.until <= index) {
            if let Some(frame) = active.pop() {
                controls.truncate(frame.control_base);
                depth_controls.truncate(frame.depth_base);
            }
        }
        let base = active.last().map_or(0, |frame| frame.control_base);
        while controls[base..].last().is_some_and(|&end| end <= index) {
            controls.pop();
        }
        let depth_base = active.last().map_or(0, |frame| frame.depth_base);
        while depth_controls[depth_base..]
            .last()
            .is_some_and(|&end| end <= index)
        {
            depth_controls.pop();
        }
        let head = statement.start + usize::from(is(tokens, statement.start, "async"));
        let label = tokens[head..statement.end]
            .first()
            .map_or("", |token| token.text);
        let mut start = statement.start;
        let decorator = is(tokens, head, "@");
        let abstract_method = abstract_indent == Some(statement.indent);
        if !decorator || !abstract_method {
            abstract_indent = None;
        }
        if decorator && abstract_decorator(&tokens[head + 1..statement.end]) {
            abstract_indent = Some(statement.indent);
        }
        let protected = protected_suites.remove(&(index, statement.indent));
        if label == "def"
            && let Some(colon) = statement.colon
        {
            if let Some(function) = function(lexed, pairs, &statements, index, head) {
                let body_start = colon + 1;
                result.bodies.push(FunctionBody {
                    start_line: tokens[colon].line + u32::from(body_start == statement.end),
                    end_line: function.end_line,
                });
                active.push(Frame {
                    function: result.functions.len(),
                    until: statement.suite_end,
                    control_base: controls.len(),
                    depth_base: depth_controls.len(),
                });
                result.functions.push(function);
                result.add_profile();
                start = body_start;
                if !abstract_method {
                    let end = statements[statement.suite_end - 1].end;
                    if let Some(site) =
                        placeholders::sole_body(&tokens[body_start..end], Language::Python)
                    {
                        result.placeholders.push(site);
                    }
                }
            }
        } else if label == "except"
            && protected
            && let Some(colon) = statement.colon
        {
            let end = statements[statement.suite_end - 1].end;
            let (breadth, binding) = python_handler(&tokens[head + 1..colon]);
            let shape = body_shape(&tokens[colon + 1..end], Language::Python, binding);
            result.handlers.push(HandlerSite {
                line: tokens[head].line,
                breadth,
                body: shape,
            });
            if shape == BodyShape::ExplicitNoop {
                result.swallowed.push(SwallowedError {
                    line: tokens[head].line,
                    message: "Exception handler ignores the error",
                });
            }
        }
        if statement.colon.is_some() && (label == "try" || (label == "except" && protected)) {
            protected_suites.insert((statement.suite_end, statement.indent));
        }

        let depth_body = statement.colon.filter(|_| profile_control(label));
        measure_statement(
            lexed,
            pairs,
            &lambda_ends,
            statement,
            start,
            active
                .last()
                .map(|frame| (frame, depth_controls.len() - frame.depth_base, depth_body)),
            &mut result,
        );
        if depth_body.is_some() && statement.suite_end != index.saturating_add(1) {
            depth_controls.push(statement.suite_end);
        }
        if let Some(frame) = active.last()
            && statement.colon.is_some()
            && matches!(
                label,
                "if" | "elif" | "else" | "for" | "while" | "match" | "try"
            )
        {
            let depth = (controls.len() - frame.control_base) as u32 + 1;
            result.functions[frame.function].max_nesting =
                result.functions[frame.function].max_nesting.max(depth);
            controls.push(statement.suite_end);
        }
    }
    result
}

fn profile_control(label: &str) -> bool {
    matches!(
        label,
        "if" | "elif"
            | "else"
            | "for"
            | "while"
            | "match"
            | "case"
            | "try"
            | "except"
            | "finally"
            | "with"
    )
}

fn abstract_decorator(tokens: &[Token<'_>]) -> bool {
    tokens.last().is_some_and(|name| {
        matches!(
            name.text,
            "abstractmethod" | "abstractclassmethod" | "abstractstaticmethod" | "abstractproperty"
        )
    }) && (tokens.len() == 1
        || matches!(tokens, [module, dot, _] if module.is("abc") && dot.is(".")))
}

fn measure_statement(
    lexed: &Lexed<'_>,
    pairs: &Delimiters,
    lambda_ends: &[usize],
    statement: &Statement,
    start: usize,
    outer: Option<(&Frame, usize, Option<usize>)>,
    result: &mut Structure,
) {
    let tokens = &lexed.tokens;
    let mut lambdas = Vec::new();
    for at in start..statement.end {
        while lambdas.last().is_some_and(|&(_, _, end)| end <= at) {
            lambdas.pop();
        }
        if is(tokens, at, "lambda")
            && let Some((function, body, end)) =
                lambda(lexed, pairs, lambda_ends, at, statement.end)
        {
            result.bodies.push(FunctionBody {
                start_line: tokens[body].line,
                end_line: function.end_line,
            });
            lambdas.push((result.functions.len(), body, end));
            result.functions.push(function);
            result.add_profile();
        }
        if let Some(&(function, body, _)) = lambdas.last() {
            if at >= body && decision(tokens, at, start, None) {
                result.record_decision(function, 0, tokens[at].text);
            }
        } else if let Some((frame, depth, body)) = outer
            && decision(tokens, at, statement.start, statement.colon)
        {
            let depth =
                depth
                    + usize::from(body.is_some_and(|colon| {
                        (colon.saturating_add(1)..statement.end).contains(&at)
                    }));
            result.record_decision(frame.function, depth, tokens[at].text);
        }
    }
}

fn lambda_ends(tokens: &[Token<'_>], pairs: &Delimiters) -> Vec<usize> {
    let mut ends = vec![tokens.len(); tokens.len() + 1];
    for (at, token) in tokens.iter().enumerate().rev() {
        ends[at] = if !token.literal() && matches!(token.text, "," | ";" | ")" | "]" | "}") {
            at
        } else {
            ends[pairs.after_group(at)]
        };
    }
    ends
}

struct Frame {
    function: usize,
    until: usize,
    control_base: usize,
    depth_base: usize,
}

fn statements(tokens: &[Token<'_>], pairs: &Delimiters) -> Vec<Statement> {
    let mut statements = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut start = 0;
    while start < tokens.len() {
        let mut end = start;
        let mut colon = None;
        let mut lambda_headers = 0_u32;
        let indent = tokens[start].indent;
        while end < tokens.len() {
            if is(tokens, end, "lambda") {
                lambda_headers += 1;
            } else if is(tokens, end, ":") {
                if lambda_headers > 0 {
                    lambda_headers -= 1;
                } else if colon.is_none() {
                    colon = Some(end);
                }
            }
            let next = pairs.after_group(end);
            debug_assert!(next > end);
            let continued = is(tokens, end, "\\");
            end = next;
            if !continued
                && tokens
                    .get(end)
                    .is_none_or(|next| next.line > tokens[end - 1].end_line)
            {
                break;
            }
        }

        let index = statements.len();
        while stack.last().is_some_and(|&prior| {
            let statement: &Statement = &statements[prior];
            statement.indent >= indent
        }) {
            if let Some(prior) = stack.pop() {
                statements[prior].suite_end = index;
            }
        }
        let head = start + usize::from(is(tokens, start, "async"));
        let compound = tokens.get(head).is_some_and(|token| {
            matches!(
                token.text,
                "def"
                    | "class"
                    | "if"
                    | "elif"
                    | "else"
                    | "for"
                    | "while"
                    | "try"
                    | "except"
                    | "finally"
                    | "with"
                    | "match"
                    | "case"
            )
        });
        if compound && colon == Some(end - 1) {
            stack.push(index);
        }
        statements.push(Statement {
            start,
            end,
            indent,
            colon: colon.filter(|_| compound),
            suite_end: index + 1,
        });
        debug_assert!(end > start);
        start = end;
    }
    for index in stack {
        statements[index].suite_end = statements.len();
    }
    statements
}

fn function(
    lexed: &Lexed<'_>,
    pairs: &Delimiters,
    statements: &[Statement],
    index: usize,
    def: usize,
) -> Option<FunctionMetrics> {
    let tokens = &lexed.tokens;
    let name = tokens.get(def + 1)?.text;
    let mut open = def + 2;
    if is(tokens, open, "[") {
        open = pairs.partner(open)? + 1;
    }
    let close = pairs.partner(open)?;
    let start_line = tokens[statements[index].start].line;
    let end_line = tokens[statements[statements[index].suite_end - 1].end - 1].end_line;
    Some(FunctionMetrics {
        name: name.into(),
        start_line,
        end_line,
        sloc: lexed.sloc_between(start_line, end_line),
        cc: 1,
        max_nesting: 0,
        param_count: parameter_count(tokens, pairs, open + 1, close, Language::Python),
    })
}

fn decision(tokens: &[Token<'_>], at: usize, head: usize, colon: Option<usize>) -> bool {
    let token = &tokens[at];
    if token.literal() || (at > 0 && is(tokens, at - 1, ".")) {
        return false;
    }
    match token.text {
        "if" | "elif" | "for" | "while" | "except" | "and" | "or" => true,
        "case" if at == head && colon.is_some() => {
            !(is(tokens, at + 1, "_") && colon == Some(at + 2))
        }
        _ => false,
    }
}

fn lambda(
    lexed: &Lexed<'_>,
    pairs: &Delimiters,
    ends: &[usize],
    start: usize,
    limit: usize,
) -> Option<(FunctionMetrics, usize, usize)> {
    let tokens = &lexed.tokens;
    let header = &tokens[..limit];
    let mut colon = start + 1;
    let mut nested = 0_u32;
    while colon < limit {
        let token = &header[colon];
        if token.is("lambda") {
            nested += 1;
        } else if token.is(":") {
            if nested == 0 {
                break;
            }
            nested -= 1;
        }
        let next = pairs.after_group(colon);
        debug_assert!(next > colon);
        colon = next;
    }
    let body = colon + 1;
    let end = ends.get(body).copied()?.min(limit);
    if end <= body {
        return None;
    }
    let start_line = tokens[start].line;
    let end_line = tokens[end - 1].end_line;
    let name = if start >= 2 && is(tokens, start - 1, "=") && tokens[start - 2].ident() {
        tokens[start - 2].text.into()
    } else {
        format!("<lambda:{start_line}>")
    };
    let params = parameter_count(tokens, pairs, start + 1, colon, Language::Python);
    Some((
        FunctionMetrics {
            name,
            start_line,
            end_line,
            cc: 1,
            max_nesting: 0,
            param_count: params,
            sloc: lexed.sloc_between(start_line, end_line),
        },
        body,
        end,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;
    use crate::structure::tests::assert_functions;

    #[test]
    fn async_generic_def_spans_continued_and_nested_suites() {
        let source = concat!(
            "async def read[T](cls: type, /, stream: T, *, limit=0):\n",
            "    # Reads the stream without blocking.\n",
            "    async for item in stream:\n",
            "        if item and \\\n",
            "            limit:\n",
            "            def check(a): return a if a else 0\n",
            "            while limit: limit -= 1\n",
            "    return limit\n",
            "def final(): return 0\n",
        );
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[
                ("read", 1, 8, 7, 5, 3, 2),
                ("check", 6, 6, 1, 2, 0, 1),
                ("final", 9, 9, 1, 1, 0, 0),
            ],
            &[(2, 8), (6, 6), (9, 9)],
        );
    }

    #[test]
    fn only_guarded_or_non_wildcard_cases_add_decisions() {
        let source = concat!(
            "def route(event):\n",
            "    match event:\n",
            "        case [value] if value or event:\n",
            "            return value\n",
            "        case _ if event: return event\n",
            "        case _: return 0\n",
            "    value: str = 'if and or case'\n",
        );
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("route", 1, 7, 7, 6, 1, 1)], &[(2, 7)]);
    }

    #[test]
    fn inline_python_body_adds_depth_only_to_decisions_after_the_header() {
        use crate::evidence::DecisionKind;

        let lexed = lex(
            "def choose(a, b, c):\n    if a and b: return b or c\n    return a or c\n",
            Language::Python,
        );
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        let histogram = &result.decisions[0].histogram;
        assert_eq!(histogram.get(&(0, DecisionKind::Logical)), Some(&2));
        assert_eq!(histogram.get(&(1, DecisionKind::Logical)), Some(&1));
    }

    #[test]
    fn indented_python_suite_adds_depth_until_the_dedent() {
        use crate::evidence::DecisionKind;

        let lexed = lex(
            "def choose(a, b):\n    if a:\n        return a and b\n    return a or b\n",
            Language::Python,
        );
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        let histogram = &result.decisions[0].histogram;
        assert_eq!(histogram.get(&(0, DecisionKind::Logical)), Some(&1));
        assert_eq!(histogram.get(&(1, DecisionKind::Logical)), Some(&1));
    }

    #[test]
    fn empty_handlers_include_inline_and_indented_placeholder_suites() {
        let source = concat!(
            "def handle():\n",
            "    try:\n",
            "        run()\n",
            "    except ValueError: pass;\n",
            "    except TypeError:\n",
            "        ...\n",
            "    except LookupError:\n",
            "        pass\n",
            "        raise\n",
            "    except RuntimeError: 'pass'\n",
            "    finally:\n",
            "        close()\n",
        );
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("handle", 1, 12, 12, 5, 1, 0)], &[(2, 12)]);
        assert_eq!(
            result
                .swallowed
                .iter()
                .map(|error| (error.line, error.message))
                .collect::<Vec<_>>(),
            [
                (4, "Exception handler ignores the error"),
                (5, "Exception handler ignores the error")
            ],
        );
    }

    #[test]
    fn lambda_defaults_and_expression_terminators_preserve_exact_ranges() {
        let source = concat!(
            "def use(flag):\n",
            "    outer = lambda callback=lambda: flag: callback()\n",
            "    pair = (lambda a, b: (\n",
            "        a if b else 0\n",
            "    ), lambda: flag)\n",
            "    consume(lambda: flag); return flag or outer()\n",
        );
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[
                ("use", 1, 6, 6, 2, 0, 1),
                ("outer", 2, 2, 1, 1, 0, 1),
                ("callback", 2, 2, 1, 1, 0, 0),
                ("<lambda:3>", 3, 5, 3, 2, 0, 2),
                ("<lambda:5>", 5, 5, 1, 1, 0, 0),
                ("<lambda:6>", 6, 6, 1, 1, 0, 0),
            ],
            &[(2, 6), (2, 2), (2, 2), (3, 5), (5, 5), (6, 6)],
        );
    }

    #[test]
    fn malformed_headers_do_not_hide_later_definitions() {
        let source = "def missing:\n    pass\nx = lambda:\ndef recovered(): pass\n";
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("recovered", 4, 4, 1, 1, 0, 0)], &[(4, 4)]);
    }

    #[test]
    fn same_line_lambda_leaves_later_statements_to_the_enclosing_function() {
        let source =
            "def enabled(flag):\n    use = lambda value: value; return flag and use(flag)\n";
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[("enabled", 1, 2, 2, 2, 0, 1), ("use", 2, 2, 1, 1, 0, 1)],
            &[(2, 2), (2, 2)],
        );
    }

    #[test]
    fn case_requires_a_compound_statement_and_ignores_bare_wildcards() {
        for (source, at, head, colon, expected) in [
            ("case 0:", 0, 0, Some(2), true),
            ("case _:", 0, 0, Some(2), false),
            ("case _ if x:", 0, 0, Some(4), true),
            ("case = binding", 0, 0, None, false),
            ("attribute.case:", 2, 0, Some(3), false),
            ("x: case", 2, 0, Some(1), false),
            ("obj.or", 2, 0, None, false),
        ] {
            let lexed = lex(source, Language::Python);
            assert_eq!(
                decision(&lexed.tokens, at, head, colon),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn lambda_colons_do_not_end_the_enclosing_control_header() {
        let source = concat!(
            "def process():\n",
            "    if lambda value: value:\n",
            "        while ready:\n",
            "            run()\n",
            "    return ready\n",
        );
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[
                ("process", 1, 5, 5, 3, 2, 0),
                ("<lambda:2>", 2, 2, 1, 1, 0, 1),
            ],
            &[(2, 5), (2, 2)],
        );
    }

    #[test]
    fn incomplete_trailing_continuation_keeps_the_preceding_definition() {
        let source = "def kept(): pass\npending = \\";
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("kept", 1, 1, 1, 1, 0, 0)], &[(1, 1)]);
    }

    #[test]
    fn an_inline_definition_never_owns_later_indented_statements() {
        let source = "def inline(): pass\n    unexpected = 1\ndef kept(): pass\n";
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[("inline", 1, 1, 1, 1, 0, 0), ("kept", 3, 3, 1, 1, 0, 0)],
            &[(1, 1), (3, 3)],
        );
    }

    #[test]
    fn nested_lambda_defaults_end_before_the_outer_body_begins() {
        let source = "outer = lambda callback=lambda: \\\n    ready: callback()\n";
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(
            &result,
            &[("outer", 1, 2, 2, 1, 0, 1), ("callback", 1, 2, 2, 1, 0, 0)],
            &[(2, 2), (1, 2)],
        );
    }

    #[test]
    fn an_inline_control_expires_before_the_next_statement() {
        let source = "def run(ok):\n    if ok: tick()\n    while ok:\n        tick()\n";
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("run", 1, 4, 4, 3, 1, 1)], &[(2, 4)]);
    }

    #[test]
    fn an_unfinished_lambda_stops_before_the_next_statement() {
        let source = "pending = lambda value\nready = lambda value: value\n";
        let lexed = lex(source, Language::Python);
        let result = extract(&lexed, &Delimiters::new(&lexed.tokens));

        assert_functions(&result, &[("ready", 2, 2, 1, 1, 0, 1)], &[(2, 2)]);
    }
}
