use hookah_domain::slop::FunctionMetrics;

use super::{
    Delimiters, FunctionBody, Language, Lexed, Structure, SwallowedError, Token, angle_end, is,
    parameter_count,
};

struct Span<'a> {
    start: usize,
    body: usize,
    end: usize,
    name: &'a str,
    params: u32,
}

pub(super) fn extract(lexed: &Lexed<'_>, language: Language, pairs: &Delimiters) -> Structure {
    let tokens = &lexed.tokens;
    let mut spans = functions(tokens, language, pairs);
    spans.sort_by_key(|span| span.start);
    let mut spans = spans.into_iter().peekable();
    let mut result = Structure::default();
    let mut active: Vec<Active> = Vec::new();
    let mut controls = Vec::new();
    let mut braces = Vec::new();
    let mut brace_controls = vec![None; tokens.len()];
    let mut skip_while = vec![false; tokens.len()];

    for (index, token) in tokens.iter().enumerate() {
        while active.last().is_some_and(|frame| frame.end < index) {
            if let Some(frame) = active.pop() {
                controls.truncate(frame.control_base);
            }
        }
        let control_base = active.last().map_or(0, |frame| frame.control_base);
        while controls.len() > control_base && controls.last().is_some_and(|&end| end < index) {
            controls.pop();
        }
        while spans.peek().is_some_and(|span| span.start == index) {
            if let Some(span) = spans.next() {
                let end_line = tokens[span.end].end_line;
                active.push(Active {
                    function: result.functions.len(),
                    body: span.body,
                    end: span.end,
                    control_base: controls.len(),
                });
                result.functions.push(FunctionMetrics {
                    name: if span.name.is_empty() {
                        format!("<anonymous:{}>", token.line)
                    } else {
                        span.name.into()
                    },
                    start_line: token.line,
                    end_line,
                    sloc: lexed.sloc_between(token.line, end_line),
                    cc: 1,
                    max_nesting: 0,
                    param_count: span.params,
                });
                result.bodies.push(FunctionBody {
                    start_line: tokens[span.body].line,
                    end_line,
                });
            }
        }
        if token.literal() {
            continue;
        }
        if matches!(token.text, "{" | "${") {
            braces.push(index);
        }
        let current_brace = braces.last().copied();
        let current_control = current_brace.and_then(|i| brace_controls[i]);
        if token.is("}") {
            braces.pop();
        }
        let kind = control(token.text, language);
        if kind == Some(Control::Catch) && language != Language::Rust {
            let body = pairs.after_group(index + 1);
            let body = if is(tokens, index + 1, "(") {
                body
            } else {
                index + 1
            };
            if is(tokens, body, "{") && is(tokens, body + 1, "}") {
                result.swallowed.push(SwallowedError {
                    line: token.line,
                    message: "Catch body is empty",
                });
            }
        }
        let arm =
            language == Language::Rust && token.is("=>") && current_control == Some(Control::Match);
        if arm && empty_err_arm(tokens, pairs, index) {
            result.swallowed.push(SwallowedError {
                line: token.line,
                message: "Err match arm ignores the error",
            });
        }
        let mut nested_until = None;
        let mut trailing_while = false;
        if let Some(kind) = kind {
            let member = index > 0 && matches!(tokens[index - 1].text, "." | "?." | "::");
            let is_method_name = active.last().is_some_and(|frame| frame.body > index);
            if !member && !is_method_name {
                trailing_while = token.is("while") && skip_while[index];
                if !trailing_while
                    && let Some((body, end)) = control_body(tokens, pairs, index, kind, language)
                {
                    if is(tokens, body, "{") {
                        brace_controls[body] = Some(kind);
                    }
                    if kind == Control::Do && is(tokens, end + 1, "while") {
                        skip_while[end + 1] = true;
                    }
                    if kind != Control::Catch {
                        nested_until = Some(end);
                    }
                }
            }
        }

        if let Some(frame) = active.last().filter(|frame| index >= frame.body) {
            let function = &mut result.functions[frame.function];
            if !trailing_while && decision(tokens, index, language, arm) {
                function.cc += 1;
            }
            if let Some(end) = nested_until {
                controls.push(end.min(frame.end));
                function.max_nesting = function
                    .max_nesting
                    .max((controls.len() - frame.control_base) as u32);
            }
        }
    }
    result
}

struct Active {
    function: usize,
    body: usize,
    end: usize,
    control_base: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Conditional,
    Else,
    Loop,
    Do,
    Match,
    Try,
    Catch,
}

fn control(text: &str, language: Language) -> Option<Control> {
    match text {
        "if" => Some(Control::Conditional),
        "else" => Some(Control::Else),
        "while" | "for" | "loop" => Some(Control::Loop),
        "do" if language != Language::Rust => Some(Control::Do),
        "switch" if language != Language::Rust => Some(Control::Match),
        "match" if language == Language::Rust => Some(Control::Match),
        "try" => Some(Control::Try),
        "catch" | "finally" if language != Language::Rust => Some(Control::Catch),
        _ => None,
    }
}

fn control_body(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    index: usize,
    kind: Control,
    language: Language,
) -> Option<(usize, usize)> {
    let next = index + 1;
    let body = match (language, kind) {
        (_, Control::Else) if is(tokens, next, "if") => return None,
        (_, Control::Else | Control::Do) => next,
        (Language::Rust, Control::Conditional | Control::Loop | Control::Match) => {
            let mut body = next;
            while tokens
                .get(body)
                .is_some_and(|token| token.literal() || !matches!(token.text, "{" | "}" | ";"))
            {
                body = pairs.after_group(body);
            }
            if !is(tokens, body, "{") {
                return None;
            }
            body
        }
        (_, Control::Conditional | Control::Loop | Control::Match) => {
            let head = if is(tokens, next, "await") {
                next + 1
            } else {
                next
            };
            if !is(tokens, head, "(") {
                return None;
            }
            pairs.partner(head)? + 1
        }
        (_, Control::Try | Control::Catch) if is(tokens, next, "(") => pairs.partner(next)? + 1,
        (_, Control::Try | Control::Catch) if is(tokens, next, "{") => next,
        _ => return None,
    };
    if is(tokens, body, "{") {
        return Some((body, pairs.partner(body)?));
    }
    if matches!(kind, Control::Match | Control::Try | Control::Catch) {
        return None;
    }
    let mut end = body;
    while let Some(token) = tokens.get(end) {
        if token.is(";") {
            return Some((body, end));
        }
        if token.is("}") || (end > body && token.line > tokens[end - 1].end_line) {
            return Some((body, end - 1));
        }
        if is(tokens, end, "{") {
            return Some((body, pairs.partner(end)?));
        }
        end = pairs.after_group(end);
    }
    None
}

fn decision(tokens: &[Token<'_>], at: usize, language: Language, arm: bool) -> bool {
    let text = tokens[at].text;
    if at > 0 && matches!(tokens[at - 1].text, "." | "?." | "::") && text != "?" {
        return false;
    }
    match language {
        // Rust's try operator propagates errors and is excluded from CC.
        Language::Rust => {
            matches!(text, "if" | "for" | "while" | "loop" | "&&" | "||")
                || (arm && at > 0 && !is(tokens, at - 1, "_"))
        }
        // A do-while loop contributes one decision, at its 'do' token.
        Language::Node | Language::Java => {
            matches!(
                text,
                "if" | "for"
                    | "while"
                    | "do"
                    | "case"
                    | "catch"
                    | "&&"
                    | "||"
                    | "??"
                    | "&&="
                    | "||="
                    | "??="
                    | "?"
                    | "?."
            ) && !(text == "?"
                && language == Language::Java
                && tokens
                    .get(at + 1)
                    .is_some_and(|t| matches!(t.text, "extends" | "super" | ">" | ">>" | ">>>")))
                && !(text == "?"
                    && language == Language::Node
                    && tokens
                        .get(at + 1)
                        .is_some_and(|t| matches!(t.text, ":" | ")" | "," | ";")))
        }
        _ => false,
    }
}

fn empty_err_arm(tokens: &[Token<'_>], pairs: &Delimiters, arrow: usize) -> bool {
    let Some(close) = arrow.checked_sub(1).filter(|&close| is(tokens, close, ")")) else {
        return false;
    };
    let Some(open) = pairs.partner(close).filter(|&open| open >= 1) else {
        return false;
    };
    let pattern = is(tokens, open - 1, "Err")
        && (open == 1 || matches!(tokens[open - 2].text, "{" | "," | "::"));
    let body = (is(tokens, arrow + 1, "{") && is(tokens, arrow + 2, "}"))
        || (is(tokens, arrow + 1, "(")
            && is(tokens, arrow + 2, ")")
            && tokens
                .get(arrow + 3)
                .is_some_and(|t| matches!(t.text, "," | "}")));
    pattern && body
}

fn functions<'a>(tokens: &[Token<'a>], language: Language, pairs: &Delimiters) -> Vec<Span<'a>> {
    let mut found = Vec::new();
    let ends = expression_ends(tokens, language, pairs);
    let mut java_switch = Vec::new();
    let mut java_pending_switch = None;
    let mut type_alias_end = 0;
    for (index, token) in tokens.iter().enumerate() {
        if token.literal() {
            continue;
        }
        let text = token.text;
        if language == Language::Node {
            if index < type_alias_end {
                continue;
            }
            if text == "type" && tokens.get(index + 1).is_some_and(word) {
                let next = index + 2;
                let equals = if is(tokens, next, "<") {
                    angle_end(tokens, pairs, next).unwrap_or(next)
                } else {
                    next
                };
                if is(tokens, equals, "=") {
                    type_alias_end = ends[equals + 1];
                }
            }
        }
        if language == Language::Java {
            if text == "switch"
                && let Some((body, _)) =
                    control_body(tokens, pairs, index, Control::Match, language)
            {
                java_pending_switch = Some(body);
            }
            match text {
                "{" => java_switch.push((java_pending_switch == Some(index), false)),
                "}" => {
                    java_switch.pop();
                }
                "case" | "default" if java_switch.last().is_some_and(|&(switch, _)| switch) => {
                    if let Some((_, arm)) = java_switch.last_mut() {
                        *arm = true;
                    }
                }
                ":" if java_switch.last().is_some_and(|&(switch, _)| switch) => {
                    if let Some((_, arm)) = java_switch.last_mut() {
                        *arm = false;
                    }
                }
                "->" if java_switch
                    .last()
                    .is_some_and(|&(switch, arm)| switch && arm) =>
                {
                    if let Some((_, arm)) = java_switch.last_mut() {
                        *arm = false;
                    }
                    continue;
                }
                _ => {}
            }
        }
        let function = match (language, text) {
            (Language::Rust, "fn") => rust_function(tokens, pairs, index),
            (Language::Rust, "|" | "||") if expression_prefix(tokens, index) => {
                rust_closure(tokens, pairs, &ends, index)
            }
            (Language::Node, "=>") | (Language::Java, "->") => {
                arrow(tokens, pairs, &ends, index, language)
            }
            (Language::Node | Language::Java, "(") => method(tokens, pairs, index, language),
            _ => None,
        };
        if let Some(function) = function {
            found.push(function);
        }
    }
    found
}

fn expression_ends(tokens: &[Token<'_>], language: Language, pairs: &Delimiters) -> Vec<usize> {
    let mut ends = vec![tokens.len(); tokens.len() + 1];
    for index in (0..tokens.len()).rev() {
        let token = tokens[index];
        let next_index = pairs.after_group(index);
        let asi = language == Language::Node
            && tokens.get(next_index).is_some_and(|next| {
                let previous = tokens[next_index - 1];
                next.line > previous.end_line
                    && (next.ident()
                        || matches!(
                            next.text,
                            "const" | "let" | "var" | "function" | "return" | "if"
                        ))
                    && (previous.ident()
                        || previous.literal()
                        || matches!(previous.text, ")" | "]" | "}" | "++" | "--"))
                    && !matches!(next.text, "as" | "satisfies" | "in" | "instanceof")
            });
        ends[index] = if !token.literal() && matches!(token.text, "," | ";" | ")" | "]" | "}") {
            index
        } else if asi {
            next_index
        } else {
            ends[next_index]
        };
    }
    ends
}

fn expression_prefix(tokens: &[Token<'_>], index: usize) -> bool {
    index == 0
        || matches!(
            tokens[index - 1].text,
            "=" | "(" | "[" | "{" | "," | ";" | "=>" | "return" | "move" | "async" | ":"
        )
}

fn rust_function<'a>(tokens: &[Token<'a>], pairs: &Delimiters, start: usize) -> Option<Span<'a>> {
    let name = tokens.get(start + 1).filter(|token| word(token))?.text;
    let mut open = start + 2;
    if is(tokens, open, "<") {
        open = angle_end(tokens, pairs, open)?;
    }
    if !is(tokens, open, "(") {
        return None;
    }
    let close = pairs.partner(open)?;
    let body = body_after_type(tokens, pairs, close + 1)?;
    Some(Span {
        start,
        body,
        end: pairs.partner(body)?,
        name,
        params: parameter_count(tokens, pairs, open + 1, close, Language::Rust),
    })
}

fn rust_closure<'a>(
    tokens: &[Token<'a>],
    pairs: &Delimiters,
    ends: &[usize],
    start: usize,
) -> Option<Span<'a>> {
    let (mut body, params) = if is(tokens, start, "||") {
        (start + 1, 0)
    } else {
        let mut close = start + 1;
        while let Some(token) = tokens.get(close) {
            if token.is("|") {
                break;
            }
            if !token.literal() && matches!(token.text, ";" | "}" | ")" | "=>" | "=") {
                return None;
            }
            close = pairs.after_group(close);
        }
        (
            close + 1,
            parameter_count(
                tokens,
                pairs,
                start + 1,
                close.min(tokens.len()),
                Language::Rust,
            ),
        )
    };
    if is(tokens, body, "->") {
        body = body_after_type(tokens, pairs, body + 1)?;
    }
    let end = body_end(tokens, pairs, ends, body)?;
    Some(Span {
        start,
        body,
        end,
        name: assigned_name(tokens, start),
        params,
    })
}

fn method<'a>(
    tokens: &[Token<'a>],
    pairs: &Delimiters,
    open: usize,
    language: Language,
) -> Option<Span<'a>> {
    let close = pairs.partner(open)?;
    let start = method_start(tokens, open)?;
    let name_token = tokens.get(start)?;
    let name = name_token.text;
    let prev = start.checked_sub(1).and_then(|i| tokens.get(i));
    let function_keyword = prev.is_some_and(|token| token.is("function"))
        || (prev.is_some_and(|token| token.is("*"))
            && start >= 2
            && is(tokens, start - 2, "function"));
    let anonymous =
        name == "function" || (name == "*" && prev.is_some_and(|token| token.is("function")));
    if !anonymous
        && (!word(name_token)
            || matches!(
                name,
                "if" | "while"
                    | "for"
                    | "switch"
                    | "catch"
                    | "with"
                    | "try"
                    | "synchronized"
                    | "do"
                    | "return"
                    | "new"
                    | "await"
                    | "super"
            ))
    {
        return None;
    }
    if !function_keyword
        && !anonymous
        && prev.is_some_and(|t| {
            matches!(
                t.text,
                "." | "?." | "new" | "@" | "=" | "return" | "=>" | "extends" | "record"
            )
        })
    {
        return None;
    }
    let body = close + 1;
    let end_of_header = match tokens.get(body)?.text {
        "{" => Some(body),
        "throws" if language == Language::Java => body_after_type(tokens, pairs, body + 1),
        ":" if language == Language::Node => body_after_type(tokens, pairs, body + 1),
        _ => None,
    }?;
    if language == Language::Node && is(tokens, end_of_header + 1, "=>") {
        return None;
    }
    let end = pairs.partner(end_of_header)?;
    if !function_keyword
        && !anonymous
        && body == end_of_header
        && tokens[body].line > tokens[close].line
        && prev.is_none_or(|t| matches!(t.text, ";" | "}" | "{" | ")"))
    {
        return None;
    }
    let start = start - usize::from(function_keyword);
    let name = if anonymous {
        assigned_name(tokens, start)
    } else {
        name
    };
    Some(Span {
        start,
        body: end_of_header,
        end,
        name,
        params: parameter_count(tokens, pairs, open + 1, close, language),
    })
}

fn method_start(tokens: &[Token<'_>], open: usize) -> Option<usize> {
    let previous = open.checked_sub(1)?;
    if matches!(tokens[previous].text, ">" | ">>" | ">>>") {
        generic_open(tokens, previous)?.checked_sub(1)
    } else {
        Some(previous)
    }
}

fn generic_open(tokens: &[Token<'_>], close: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for index in (0..=close).rev() {
        match tokens[index].text {
            ">" | ">>" | ">>>" => depth += tokens[index].text.len(),
            "<" => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            ";" | "{" | "}" | ")" | "=" => return None,
            _ => {}
        }
    }
    None
}

fn body_after_type(tokens: &[Token<'_>], pairs: &Delimiters, mut at: usize) -> Option<usize> {
    while let Some(token) = tokens.get(at) {
        if !token.literal() {
            match token.text {
                "{" => {
                    let after = pairs.partner(at)? + 1;
                    if is(tokens, after, "{") {
                        return Some(after);
                    }
                    if is(tokens, after, "=>") {
                        return None;
                    }
                    return Some(at);
                }
                "<" => {
                    at = angle_end(tokens, pairs, at)?;
                    continue;
                }
                ";" | "}" | ")" | "=>" | "=" => return None,
                _ => {}
            }
        }
        at = pairs.after_group(at);
    }
    None
}

fn arrow<'a>(
    tokens: &[Token<'a>],
    pairs: &Delimiters,
    ends: &[usize],
    at: usize,
    language: Language,
) -> Option<Span<'a>> {
    let previous = at.checked_sub(1)?;
    let close = if is(tokens, previous, ")") {
        Some(previous)
    } else if language == Language::Node {
        (0..previous)
            .rev()
            .take_while(|&index| !matches!(tokens[index].text, "=" | ";" | "{" | "}" | "=>"))
            .find(|&index| is(tokens, index, ":") && index > 0 && is(tokens, index - 1, ")"))
            .map(|index| index - 1)
    } else {
        None
    };
    let (start, params) = if let Some(close) = close {
        let open = pairs.partner(close)?;
        let start = open
            .checked_sub(1)
            .filter(|&prev| matches!(tokens[prev].text, ">" | ">>" | ">>>"))
            .and_then(|prev| generic_open(tokens, prev))
            .unwrap_or(open);
        (
            start,
            parameter_count(tokens, pairs, open + 1, close, language),
        )
    } else if word(tokens.get(previous)?) {
        (previous, 1)
    } else {
        return None;
    };
    let body = at + 1;
    let end = body_end(tokens, pairs, ends, body)?;
    Some(Span {
        start,
        body,
        end,
        name: assigned_name(tokens, start),
        params,
    })
}

fn body_end(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    ends: &[usize],
    body: usize,
) -> Option<usize> {
    if is(tokens, body, "{") {
        pairs.partner(body)
    } else {
        let end = ends.get(body).copied()?.checked_sub(1)?;
        (end >= body).then_some(end)
    }
}

fn assigned_name<'a>(tokens: &[Token<'a>], start: usize) -> &'a str {
    let mut at = start;
    while at > 0 && matches!(tokens[at - 1].text, "async" | "move") {
        at -= 1;
    }
    if at >= 2 && matches!(tokens[at - 1].text, "=" | ":") && word(&tokens[at - 2]) {
        tokens[at - 2].text
    } else {
        ""
    }
}

fn word(token: &Token<'_>) -> bool {
    !token.literal()
        && token
            .text
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || matches!(c, '_' | '$'))
}
