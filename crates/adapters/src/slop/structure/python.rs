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
    let mut result = Structure::default();

    for (index, statement) in statements.iter().enumerate() {
        while active.last().is_some_and(|frame| frame.until <= index) {
            if let Some(frame) = active.pop() {
                controls.truncate(frame.control_base);
            }
        }
        let base = active.last().map_or(0, |frame| frame.control_base);
        while controls.len() > base && controls.last().is_some_and(|&end| end <= index) {
            controls.pop();
        }
        let head = statement.start + usize::from(is(tokens, statement.start, "async"));
        let label = tokens[head.min(statement.end - 1)].text;
        let mut start = statement.start;
        if label == "def"
            && let Some(colon) = statement.colon
        {
            if let Some(function) = function(lexed, pairs, &statements, index, head) {
                result.bodies.push(FunctionBody {
                    start_line: tokens[colon].line + u32::from(colon + 1 == statement.end),
                    end_line: function.end_line,
                });
                active.push(Frame {
                    function: result.functions.len(),
                    until: statement.suite_end,
                    control_base: controls.len(),
                });
                result.functions.push(function);
                start = colon + 1;
            }
        } else if label == "except"
            && let Some(colon) = statement.colon
        {
            let end = statements[statement.suite_end - 1].end;
            let mut body = &tokens[colon + 1..end];
            if body.last().is_some_and(|t| t.is(";")) {
                body = &body[..body.len() - 1];
            }
            if body.len() == 1 && matches!(body[0].text, "pass" | "...") {
                result.swallowed.push(SwallowedError {
                    line: tokens[head].line,
                    message: "Exception handler ignores the error",
                });
            }
        }

        measure_statement(
            lexed,
            pairs,
            &lambda_ends,
            statement,
            start,
            active.last(),
            &mut result,
        );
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
            if statement.suite_end > index + 1 {
                controls.push(statement.suite_end);
            }
        }
    }
    result
}

fn measure_statement(
    lexed: &Lexed<'_>,
    pairs: &Delimiters,
    lambda_ends: &[usize],
    statement: &Statement,
    start: usize,
    outer: Option<&Frame>,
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
        }
        if let Some(&(function, body, _)) = lambdas.last() {
            if at >= body && decision(tokens, at, start, None) {
                result.functions[function].cc += 1;
            }
        } else if let Some(frame) = outer
            && decision(tokens, at, statement.start, statement.colon)
        {
            result.functions[frame.function].cc += 1;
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
            !token.literal()
                && matches!(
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
    let token = tokens[at];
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
    let mut colon = start + 1;
    let mut nested = 0_u32;
    while colon < limit {
        if is(tokens, colon, "lambda") {
            nested += 1;
        } else if is(tokens, colon, ":") {
            if nested == 0 {
                break;
            }
            nested -= 1;
        }
        colon = pairs.after_group(colon);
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
