use std::collections::BTreeSet;

use crate::evidence::{BodyShape, HandlerSite, body_shape, placeholders, python_handler};
use hookah_domain::slop::FunctionMetrics;

use super::{
    Delimiters, FunctionBody, Language, Lexed, Structure, SwallowedError, Token, is,
    parameter_count,
};

mod statements;
use statements::{Statement, statements};

pub(super) fn extract(lexed: &Lexed<'_>, pairs: &Delimiters) -> Structure {
    let tokens = &lexed.tokens;
    let statements = statements(tokens, pairs);
    let lambda_ends = lambda_ends(tokens, pairs);

    let mut scan = SuiteScan {
        lexed,
        pairs,
        statements: &statements,
        lambda_ends: &lambda_ends,
        active: Vec::new(),
        controls: Vec::new(),
        depth_controls: Vec::new(),
        protected_suites: BTreeSet::new(),
        abstract_indent: None,
        result: Structure::default(),
    };
    for (index, statement) in statements.iter().enumerate() {
        scan.visit(index, statement);
    }
    scan.result
}

struct SuiteScan<'a, 's> {
    lexed: &'a Lexed<'s>,
    pairs: &'a Delimiters,
    statements: &'a [Statement],
    lambda_ends: &'a [usize],
    active: Vec<Frame>,
    controls: Vec<usize>,
    depth_controls: Vec<usize>,
    protected_suites: BTreeSet<(usize, u32)>,
    abstract_indent: Option<u32>,
    result: Structure,
}

impl SuiteScan<'_, '_> {
    fn visit(&mut self, index: usize, statement: &Statement) {
        self.expire(index);
        let tokens = &self.lexed.tokens;
        let head = statement.start + usize::from(is(tokens, statement.start, "async"));
        let label = tokens[head..statement.end]
            .first()
            .map_or("", |token| token.text);

        let abstract_method = self.decorator(statement, head);
        let protected = self.protected_suites.remove(&(index, statement.indent));

        let start = match (label, statement.colon) {
            ("def", Some(colon)) => self.enter_function(index, head, colon, abstract_method),
            ("except", Some(colon)) if protected => {
                self.record_handler(statement, head, colon);
                statement.start
            }
            _ => statement.start,
        };
        if statement.colon.is_some() && (label == "try" || (label == "except" && protected)) {
            self.protected_suites
                .insert((statement.suite_end, statement.indent));
        }

        let depth_body = statement.colon.filter(|_| profile_control(label));

        self.measure_statement(statement, start, depth_body);
        self.record_control(index, statement, label, depth_body);
    }

    fn expire(&mut self, index: usize) {
        while self.active.last().is_some_and(|frame| frame.until == index) {
            if let Some(frame) = self.active.pop() {
                self.controls.truncate(frame.control_base);
                self.depth_controls.truncate(frame.depth_base);
            }
        }
        let base = self.active.last().map_or(0, |frame| frame.control_base);
        while self.controls[base..]
            .last()
            .is_some_and(|&end| end == index)
        {
            self.controls.pop();
        }
        let depth_base = self.active.last().map_or(0, |frame| frame.depth_base);
        while self.depth_controls[depth_base..]
            .last()
            .is_some_and(|&end| end == index)
        {
            self.depth_controls.pop();
        }
    }

    fn decorator(&mut self, statement: &Statement, head: usize) -> bool {
        let tokens = &self.lexed.tokens;
        let decorator = is(tokens, head, "@");
        let abstract_method = self.abstract_indent == Some(statement.indent);
        if !decorator || !abstract_method {
            self.abstract_indent = None;
        }
        if decorator && abstract_decorator(&tokens[head + 1..statement.end]) {
            self.abstract_indent = Some(statement.indent);
        }
        abstract_method
    }

    fn enter_function(
        &mut self,
        index: usize,
        head: usize,
        colon: usize,
        abstract_method: bool,
    ) -> usize {
        let statement = &self.statements[index];
        let tokens = &self.lexed.tokens;
        let Some(function) = function(self.lexed, self.pairs, self.statements, index, head) else {
            return statement.start;
        };
        let body_start = colon + 1;
        self.result.bodies.push(FunctionBody {
            start_line: tokens[colon].line + u32::from(body_start == statement.end),
            end_line: function.end_line,
        });
        self.active.push(Frame {
            function: self.result.functions.len(),
            until: statement.suite_end,
            control_base: self.controls.len(),
            depth_base: self.depth_controls.len(),
        });
        self.result.functions.push(function);
        self.result.add_profile();
        if !abstract_method {
            let end = self.statements[statement.suite_end - 1].end;
            if let Some(site) = placeholders::sole_body(&tokens[body_start..end], Language::Python)
            {
                self.result.placeholders.push(site);
            }
        }
        body_start
    }

    fn record_handler(&mut self, statement: &Statement, head: usize, colon: usize) {
        let tokens = &self.lexed.tokens;
        let end = self.statements[statement.suite_end - 1].end;
        let (breadth, binding) = python_handler(&tokens[head + 1..colon]);
        let shape = body_shape(&tokens[colon + 1..end], Language::Python, binding);
        self.result.handlers.push(HandlerSite {
            line: tokens[head].line,
            breadth,
            body: shape,
        });
        if shape == BodyShape::ExplicitNoop {
            self.result.swallowed.push(SwallowedError {
                line: tokens[head].line,
                message: "Exception handler ignores the error",
            });
        }
    }

    fn record_control(
        &mut self,
        index: usize,
        statement: &Statement,
        label: &str,
        depth_body: Option<usize>,
    ) {
        if depth_body.is_some() && statement.suite_end != index.saturating_add(1) {
            self.depth_controls.push(statement.suite_end);
        }
        if let Some(frame) = self.active.last()
            && statement.colon.is_some()
            && matches!(
                label,
                "if" | "elif" | "else" | "for" | "while" | "match" | "try"
            )
        {
            let depth = (self.controls.len() - frame.control_base) as u32 + 1;
            self.result.functions[frame.function].max_nesting =
                self.result.functions[frame.function].max_nesting.max(depth);
            self.controls.push(statement.suite_end);
        }
    }

    fn measure_statement(
        &mut self,
        statement: &Statement,
        start: usize,
        depth_body: Option<usize>,
    ) {
        let outer = self.active.last().map(|frame| {
            (
                frame,
                self.depth_controls.len() - frame.depth_base,
                depth_body,
            )
        });
        let tokens = &self.lexed.tokens;
        let mut lambdas = Vec::new();
        for at in start..statement.end {
            // A comma in a nested lambda's parameters can end the outer span first.
            while lambdas
                .last()
                .is_some_and(|&(_, _, end)| (end..).contains(&at))
            {
                lambdas.pop();
            }
            if is(tokens, at, "lambda")
                && let Some((function, body, end)) =
                    lambda(self.lexed, self.pairs, self.lambda_ends, at, statement.end)
            {
                self.result.bodies.push(FunctionBody {
                    start_line: tokens[body].line,
                    end_line: function.end_line,
                });
                lambdas.push((self.result.functions.len(), body, end));
                self.result.functions.push(function);
                self.result.add_profile();
            }
            if let Some(&(function, body, _)) = lambdas.last() {
                if (body..).contains(&at) && decision(tokens, at, start, None) {
                    self.result.record_decision(function, 0, tokens[at].text);
                }
            } else if let Some((frame, depth, body)) = outer
                && decision(tokens, at, statement.start, statement.colon)
            {
                let depth = depth
                    + usize::from(body.is_some_and(|colon| {
                        (colon.saturating_add(1)..statement.end).contains(&at)
                    }));
                self.result
                    .record_decision(frame.function, depth, tokens[at].text);
            }
        }
    }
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
    fn abstract_markers_and_protected_suites_expire_at_their_own_indentation() {
        let source = concat!(
            "class Reader:\n",
            "    @abc.abstractmethod\n",
            "    @staticmethod\n",
            "    def read(): raise NotImplementedError\n",
            "    def missing(): raise NotImplementedError()\n",
            "    def load(self):\n",
            "        try: self.read()\n",
            "        except IOError as err: raise err\n",
            "        except: pass\n",
            "    except: pass\n",
            "    def last(self): return 1\n",
        );
        let lexed = lex(source, Language::Python);
        let pairs = Delimiters::new(&lexed.tokens);

        let result = extract(&lexed, &pairs);
        let handlers: Vec<_> = result
            .handlers
            .iter()
            .map(|site| (site.line, site.body))
            .collect();
        let placeholders: Vec<_> = result.placeholders.iter().map(|site| site.line).collect();

        assert_eq!(
            handlers,
            [(8, BodyShape::Rethrow), (9, BodyShape::ExplicitNoop)]
        );
        assert_eq!(placeholders, [5]);
        assert_eq!(result.swallowed.len(), 1);
        assert_eq!(result.swallowed[0].line, 9);
        assert_eq!(result.functions[3].max_nesting, 0);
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
    fn lambda_decisions_exclude_defaults_and_count_the_body() {
        let lexed = lex("choose = lambda x=a or b: x and y", Language::Python);
        let pairs = Delimiters::new(&lexed.tokens);

        let result = extract(&lexed, &pairs);

        assert_functions(&result, &[("choose", 1, 1, 1, 2, 0, 1)], &[(1, 1)]);
    }

    #[test]
    fn a_nested_lambda_parameter_comma_does_not_capture_a_following_decision() {
        let source = "def wrap():\n    return (lambda: lambda a, b: a and b) or fallback\n";
        let lexed = lex(source, Language::Python);
        let pairs = Delimiters::new(&lexed.tokens);

        let result = extract(&lexed, &pairs);

        assert_functions(
            &result,
            &[
                ("wrap", 1, 2, 2, 2, 0, 0),
                ("<lambda:2>", 2, 2, 1, 1, 0, 0),
                ("<lambda:2>", 2, 2, 1, 2, 0, 2),
            ],
            &[(2, 2), (2, 2), (2, 2)],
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
