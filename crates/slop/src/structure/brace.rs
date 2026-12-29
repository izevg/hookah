use std::borrow::Cow;
use std::collections::BTreeMap;

use hookah_domain::slop::FunctionMetrics;

use crate::evidence::{
    BodyShape, HandlerBreadth, HandlerSite, body_shape, brace_handler, placeholders,
};

use super::{
    Delimiters, FunctionBody, Language, Lexed, Structure, SwallowedError, Token, angle_end, is,
    parameter_count, php,
};

pub(super) struct Span<'a> {
    pub(super) start: usize,
    pub(super) body: usize,
    pub(super) end: usize,
    pub(super) name: &'a str,
    pub(super) params: u32,
    pub(super) try_body: bool,
}

pub(super) fn extract(lexed: &Lexed<'_>, language: Language, pairs: &Delimiters) -> Structure {
    let tokens = &lexed.tokens;
    let (mut spans, fn_incomplete) = functions(tokens, language, pairs);
    spans.sort_by_key(|span| span.start);
    let php_arms = if language == Language::Php {
        php::match_arms(tokens, pairs, &spans)
    } else {
        Vec::new()
    };
    let mut spans = spans.into_iter().peekable();
    let mut result = Structure {
        incomplete: fn_incomplete,
        ..Structure::default()
    };
    let mut active: Vec<Active> = Vec::new();
    let mut controls = Vec::new();
    let mut braces = Vec::new();
    let mut brace_controls = vec![None; tokens.len()];
    let mut skip_while = vec![false; tokens.len()];
    let mut depths = Vec::new();
    let mut depth_events = BTreeMap::<usize, Vec<(usize, bool)>>::new();

    for (index, token) in tokens.iter().enumerate() {
        if let Some(events) = depth_events.remove(&index) {
            for (function, enter) in events {
                if enter {
                    depths[function] += 1;
                } else {
                    depths[function] -= 1;
                }
            }
        }
        while let Some(frame) = active.last().filter(|frame| frame.end < index) {
            controls.truncate(frame.control_base);
            active.pop();
        }
        let control_base = active.last().map_or(0, |frame| frame.control_base);
        while controls[control_base..]
            .last()
            .is_some_and(|&end| end < index)
        {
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
                result.add_profile();
                depths.push(0usize);
                if span.try_body && is(tokens, span.body, "{") {
                    brace_controls[span.body] = Some(Control::Try);
                }
                if !span.try_body
                    && is(tokens, span.body, "{")
                    && !crosses_cut(lexed, span.body, span.end)
                    && let Some(site) =
                        placeholders::sole_body(&tokens[span.body + 1..span.end], language)
                {
                    result.placeholders.push(site);
                }
                result.bodies.push(FunctionBody {
                    start_line: tokens[span.body].line,
                    end_line,
                });
            }
        }
        if token.literal() || token.directive {
            continue;
        }
        if matches!(token.spelling(), "{" | "${") {
            braces.push(index);
        }
        let current_brace = braces.last().copied();
        let current_control = current_brace.and_then(|i| brace_controls[i]);
        if token.is("}") {
            braces.pop();
        }
        let keyword = keyword(token.spelling(), language);
        let kind = control(&keyword, language);
        let member = index
            .checked_sub(1)
            .is_some_and(|prior| member_access(tokens[prior].spelling(), language));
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
        let mut verified_catch = false;
        if let Some(kind) = kind {
            let in_header = active.last().is_some_and(|frame| index < frame.body);
            if !(member || in_header) {
                trailing_while = keyword == "while" && skip_while[index];
                let catch = kind == Control::Catch;
                let handler = catch && handler_context(tokens, pairs, &brace_controls, index);
                verified_catch = handler;
                if !trailing_while
                    && let Some((body, end)) = control_body(tokens, pairs, index, kind, language)
                {
                    if (!catch || handler)
                        && let Some(frame) = active.last().filter(|frame| body <= frame.end)
                    {
                        depth_events
                            .entry(body)
                            .or_default()
                            .push((frame.function, true));
                        depth_events
                            .entry(end.min(frame.end) + 1)
                            .or_default()
                            .push((frame.function, false));
                    }
                    if handler {
                        let (breadth, binding) = brace_handler(&tokens[index + 1..body], language);
                        let shape = if crosses_cut(lexed, body, end) {
                            BodyShape::Unknown
                        } else {
                            body_shape(&tokens[body + 1..end], language, binding)
                        };
                        record_handler(&mut result, token.line, breadth, shape);
                    }
                    if is(tokens, body, "{") && (!catch || handler) {
                        brace_controls[body] = Some(kind);
                    }
                    if kind == Control::Do
                        && tokens
                            .get(end + 1)
                            .is_some_and(|token| keyword_eq(token, "while", language))
                    {
                        skip_while[end + 1] = true;
                    }
                    if !matches!(kind, Control::Catch | Control::Finally)
                        || (language == Language::Php && kind == Control::Finally)
                    {
                        nested_until = Some(end);
                    }
                } else if handler {
                    let first = index + 1;
                    let breadth = if is(tokens, first, "(") {
                        pairs
                            .partner(first)
                            .map_or(HandlerBreadth::Unknown, |close| {
                                brace_handler(&tokens[first..=close], language).0
                            })
                    } else {
                        brace_handler(&[], language).0
                    };
                    record_handler(&mut result, token.line, breadth, BodyShape::Unknown);
                }
            }
        }

        if let Some(frame) = active.last().filter(|frame| index >= frame.body) {
            let allow_decision =
                !trailing_while && (kind != Some(Control::Catch) || verified_catch);
            if allow_decision
                && decision(
                    tokens,
                    index,
                    &keyword,
                    language,
                    arm || php_arms.get(index) == Some(&true),
                )
            {
                result.record_decision(frame.function, depths[frame.function], &keyword);
            }
            if let Some(end) = nested_until {
                controls.push(end.min(frame.end));
                let function = &mut result.functions[frame.function];
                function.max_nesting = function
                    .max_nesting
                    .max((controls.len() - frame.control_base) as u32);
            }
        }
    }
    result
}

fn crosses_cut(lexed: &Lexed<'_>, start: usize, end: usize) -> bool {
    let cut = lexed.clone_cuts.partition_point(|&cut| cut <= start);
    lexed.clone_cuts.get(cut).is_some_and(|&cut| cut <= end)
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

fn handler_context(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    brace_controls: &[Option<Control>],
    index: usize,
) -> bool {
    index.checked_sub(1).is_some_and(|close| {
        is(tokens, close, "}")
            && pairs.partner(close).is_some_and(|open| {
                matches!(brace_controls[open], Some(Control::Try | Control::Catch))
            })
    })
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
    Finally,
}

fn control(text: &str, language: Language) -> Option<Control> {
    match text {
        "if" => Some(Control::Conditional),
        "elseif" if language == Language::Php => Some(Control::Conditional),
        "else" => Some(Control::Else),
        "while" | "for" | "loop" => Some(Control::Loop),
        "foreach" if language == Language::Php => Some(Control::Loop),
        "do" if language != Language::Rust => Some(Control::Do),
        "switch" if language != Language::Rust => Some(Control::Match),
        "match" if matches!(language, Language::Rust | Language::Php) => Some(Control::Match),
        "try" => Some(Control::Try),
        "catch" if language != Language::Rust => Some(Control::Catch),
        "finally" if language != Language::Rust => Some(Control::Finally),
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
        (_, Control::Else)
            if tokens
                .get(next)
                .is_some_and(|token| keyword_eq(token, "if", language)) =>
        {
            return None;
        }
        (_, Control::Else | Control::Do) => next,
        (Language::Rust, Control::Conditional | Control::Loop | Control::Match) => {
            let mut body = next;
            while tokens
                .get(body)
                .is_some_and(|token| token.literal() || !matches!(token.text, "{" | "}" | ";"))
            {
                let next = pairs.after_group(body);
                debug_assert!(next > body);
                body = next;
            }
            if !is(tokens, body, "{") {
                return None;
            }
            body
        }
        (Language::Cpp, Control::Conditional) if is(tokens, next, "consteval") => {
            let body = next + 1;
            return is(tokens, body, "{")
                .then_some(body)
                .and_then(|b| Some((b, pairs.partner(b)?)));
        }
        (Language::Cpp, Control::Conditional)
            if (is(tokens, next, "!") || is(tokens, next, "not"))
                && is(tokens, next + 1, "consteval") =>
        {
            let body = next + 2;
            return is(tokens, body, "{")
                .then_some(body)
                .and_then(|b| Some((b, pairs.partner(b)?)));
        }
        (_, Control::Conditional | Control::Loop | Control::Match) => {
            let head = if is(tokens, next, "await")
                || (language == Language::Cpp
                    && kind == Control::Conditional
                    && is(tokens, next, "constexpr"))
            {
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
        (_, Control::Try | Control::Catch | Control::Finally) => next,
    };
    if is(tokens, body, "{") {
        return Some((body, pairs.partner(body)?));
    }
    if matches!(
        kind,
        Control::Match | Control::Try | Control::Catch | Control::Finally
    ) {
        return None;
    }
    unbraced_body_end(tokens, pairs, body, language)
}

fn unbraced_body_end(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    body: usize,
    language: Language,
) -> Option<(usize, usize)> {
    let mut end = body;
    while let Some(token) = tokens.get(end) {
        if token.is(";") {
            return Some((body, end));
        }
        if token.is("}")
            || (language != Language::Php
                && end > body
                && token.line > tokens[end - 1].end_line
                && !unbraced_line_continues(tokens, pairs, end, language))
        {
            return Some((body, end - 1));
        }
        if is(tokens, end, "{") {
            return Some((body, pairs.partner(end)?));
        }
        let next = pairs.after_group(end);
        debug_assert!(next > end);
        end = next;
    }
    None
}

fn unbraced_line_continues(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    end: usize,
    language: Language,
) -> bool {
    let close = end - 1;
    let prev = &tokens[close];
    if language == Language::Java || continues_after_close(tokens, pairs, close, language) {
        return true;
    }
    let after_member_access = is_member_property(tokens, close, language);
    if is_restricted_break(prev, after_member_access) {
        return false;
    }
    let next = &tokens[end];
    (!prev.literal()
        && (is_infix_continuation(prev.spelling()) || is_prefix_continuation(prev.spelling())))
        || (!next.literal() && is_infix_continuation(next.spelling()))
        || postfix_line_continues(prev, next, after_member_access, language)
}

fn is_member_property(tokens: &[Token<'_>], index: usize, language: Language) -> bool {
    index.checked_sub(1).is_some_and(|prior| {
        member_access(tokens[prior].spelling(), language)
            || (language == Language::Node
                && tokens[prior].is("#")
                && prior
                    .checked_sub(1)
                    .is_some_and(|before| member_access(tokens[before].spelling(), language)))
    })
}

fn postfix_line_continues(
    prev: &Token<'_>,
    next: &Token<'_>,
    after_member_access: bool,
    language: Language,
) -> bool {
    let callee = prev.ident()
        || prev.literal()
        || (after_member_access && word(prev))
        || matches!(prev.spelling(), ")" | "]" | "this" | "super");
    let opener = (!next.literal() && matches!(next.spelling(), "(" | "["))
        || (language == Language::Node && next.literal() && next.text.starts_with('`'));
    callee && opener
}

fn is_restricted_break(prev: &Token<'_>, after_member_access: bool) -> bool {
    !prev.literal()
        && !after_member_access
        && matches!(prev.spelling(), "return" | "throw" | "break" | "continue")
}

fn continues_after_close(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    close: usize,
    language: Language,
) -> bool {
    let Some(open) = pairs.partner(close) else {
        return false;
    };
    if is(tokens, close, "}") && is(tokens, open, "${") {
        return true;
    }
    is(tokens, close, ")")
        && open.checked_sub(1).is_some_and(|kw| {
            matches!(
                keyword(tokens[kw].spelling(), language).as_ref(),
                "if" | "for" | "while" | "elseif" | "foreach"
            )
        })
}

fn is_prefix_continuation(text: &str) -> bool {
    const OPS: &[&str] = &[
        "=>", "!", "~", "typeof", "void", "delete", "await", "new", "of",
    ];
    OPS.contains(&text)
}

const INFIX_CONTINUATIONS: &str = concat!(
    "&& || ?? &&= ||= ??= ? : , . ?. = += -= *= /= %= **= &= |= ^= <<= >>= >>>= ",
    "== != === !== < <= > >= + - * / % ** & | ^ << >> >>> in instanceof as satisfies"
);

fn is_infix_continuation(text: &str) -> bool {
    INFIX_CONTINUATIONS.split(' ').any(|op| op == text)
}

fn keyword(text: &str, language: Language) -> Cow<'_, str> {
    if language == Language::Php && text.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(text.to_ascii_lowercase())
    } else {
        Cow::Borrowed(text)
    }
}

fn keyword_eq(token: &Token<'_>, word: &str, language: Language) -> bool {
    let text = token.spelling();
    !token.literal()
        && (text == word || (language == Language::Php && text.eq_ignore_ascii_case(word)))
}

fn member_access(text: &str, language: Language) -> bool {
    match language {
        Language::Php => matches!(text, "->" | "?->" | "::" | "\\"),
        Language::Cpp => matches!(text, "." | "->" | "->*" | ".*" | "::"),
        _ => matches!(text, "." | "?." | "::"),
    }
}

fn decision(tokens: &[Token<'_>], at: usize, text: &str, language: Language, arm: bool) -> bool {
    let previous = at.checked_sub(1).map(|prior| &tokens[prior]);
    if previous.is_some_and(|token| member_access(token.spelling(), language)) && text != "?" {
        return false;
    }
    match language {
        // Rust's try operator propagates errors and is excluded from CC.
        Language::Rust => {
            matches!(text, "if" | "for" | "while" | "loop" | "&&" | "||")
                || (arm && previous.is_some_and(|token| !token.is("_")))
        }
        Language::Cpp => matches!(
            text,
            "if" | "for" | "while" | "do" | "case" | "catch" | "&&" | "||" | "and" | "or" | "?"
        ),
        Language::Php => {
            arm || matches!(
                text,
                "if" | "elseif"
                    | "for"
                    | "foreach"
                    | "while"
                    | "do"
                    | "case"
                    | "catch"
                    | "&&"
                    | "||"
                    | "and"
                    | "or"
                    | "??"
                    | "??="
            ) || (text == "?"
                && previous.is_some_and(|token| {
                    token.literal() || token.ident() || matches!(token.text, ")" | "]" | "}")
                }))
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

fn functions<'a>(
    tokens: &'a [Token<'_>],
    language: Language,
    pairs: &Delimiters,
) -> (Vec<Span<'a>>, bool) {
    let mut found = Vec::new();
    let mut incomplete = false;
    let ends = expression_ends(tokens, language, pairs);
    // Only switch braces track whether an arm is waiting for its separator.
    let mut java_switch = Vec::new();
    let mut java_pending_switch = None;
    let mut type_alias_end = 0;
    let mut cpp_header_tails: Vec<std::ops::Range<usize>> = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.literal() || token.directive {
            continue;
        }
        let text = token.spelling();
        if language == Language::Cpp {
            cpp_header_tails.retain(|range| index < range.end);
        }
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
                    type_alias_end = ends[equals];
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
                "{" => java_switch.push((java_pending_switch == Some(index)).then_some(false)),
                "}" => {
                    java_switch.pop();
                }
                "case" | "default" => {
                    if let Some(Some(arm)) = java_switch.last_mut() {
                        *arm = true;
                    }
                }
                ":" => {
                    if let Some(Some(arm)) = java_switch.last_mut() {
                        *arm = false;
                    }
                }
                "->" => {
                    if let Some(Some(arm @ true)) = java_switch.last_mut() {
                        *arm = false;
                        continue;
                    }
                }
                _ => {}
            }
        }
        let function = match (language, keyword(text, language).as_ref()) {
            (Language::Php, "function" | "fn") => php::function(tokens, pairs, &ends, index),
            (Language::Rust, "fn") => rust_function(tokens, pairs, index),
            (Language::Rust, "|" | "||") if expression_prefix(tokens, index) => {
                rust_closure(tokens, pairs, &ends, index)
            }
            (Language::Node, "=>") | (Language::Java, "->") => {
                arrow(tokens, pairs, &ends, index, language)
            }
            (Language::Node | Language::Java, "(") => {
                method(tokens, pairs, index, language, &mut incomplete)
            }
            (Language::Cpp, "(")
                if !cpp_header_tails.iter().any(|range| range.contains(&index)) =>
            {
                let matched = method(tokens, pairs, index, language, &mut incomplete);
                if let Some(ref span) = matched
                    && let Some(close) = pairs.partner(index)
                    && span.body > close + 1
                {
                    cpp_header_tails.push((close + 1)..span.body);
                }
                matched
            }
            _ => None,
        };
        if let Some(function) = function {
            found.push(function);
        }
    }
    (found, incomplete)
}

fn expression_ends(tokens: &[Token<'_>], language: Language, pairs: &Delimiters) -> Vec<usize> {
    let mut ends = vec![tokens.len(); tokens.len() + 1];
    for index in (0..tokens.len()).rev() {
        let token = &tokens[index];
        let next_index = pairs.after_group(index);
        let asi = language == Language::Node
            && tokens.get(next_index).is_some_and(|next| {
                let previous = &tokens[next_index - 1];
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

fn rust_function<'a>(
    tokens: &'a [Token<'_>],
    pairs: &Delimiters,
    start: usize,
) -> Option<Span<'a>> {
    let name = tokens
        .get(start + 1)
        .filter(|token| word(token))?
        .spelling();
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
        try_body: false,
    })
}

fn rust_closure<'a>(
    tokens: &'a [Token<'_>],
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
            if matches!(token.text, ";" | "}" | ")" | "=>" | "=") {
                return None;
            }
            let next = pairs.after_group(close);
            debug_assert!(next > close);
            close = next;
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
        body = body_after_type(tokens, pairs, body)?;
    }
    let end = body_end(tokens, pairs, ends, body)?;
    Some(Span {
        start,
        body,
        end,
        name: assigned_name(tokens, start),
        params,
        try_body: false,
    })
}

fn method<'a>(
    tokens: &'a [Token<'_>],
    pairs: &Delimiters,
    open: usize,
    language: Language,
    incomplete: &mut bool,
) -> Option<Span<'a>> {
    let close = pairs.partner(open)?;
    let start = method_start(tokens, open)?;
    let name_token = tokens.get(start)?;
    let name = name_token.spelling();
    let prev = start.checked_sub(1).and_then(|i| tokens.get(i));
    let function_keyword = prev.is_some_and(|token| token.is("function"))
        || (prev.is_some_and(|token| token.is("*"))
            && start
                .checked_sub(2)
                .is_some_and(|prior| is(tokens, prior, "function")));
    let anonymous =
        name == "function" || (name == "*" && prev.is_some_and(|token| token.is("function")));
    if !anonymous && (!word(name_token) || is_disallowed_method_name(name, language)) {
        return None;
    }
    if !function_keyword
        && !anonymous
        && prev.is_some_and(|t| is_disallowed_method_prev(t.spelling(), language))
    {
        return None;
    }
    let body = close + 1;
    let (end_of_header, try_body) = if language == Language::Cpp {
        match cpp_body_after_params(tokens, pairs, body) {
            CppBodyOutcome::Found { body, try_body } => (body, try_body),
            CppBodyOutcome::Incomplete => {
                *incomplete = true;
                return None;
            }
            CppBodyOutcome::NotFunction => return None,
        }
    } else {
        let header_end = match tokens.get(body)?.spelling() {
            "{" => Some(body),
            "throws" if language == Language::Java => body_after_type(tokens, pairs, body),
            ":" if language == Language::Node => body_after_type(tokens, pairs, body),
            _ => None,
        }?;
        (header_end, false)
    };
    if language == Language::Node && is(tokens, end_of_header + 1, "=>") {
        return None;
    }
    let mut end = pairs.partner(end_of_header)?;
    if try_body {
        while tokens.get(end + 1).is_some_and(|t| t.is("catch")) {
            let Some((_, catch_end)) =
                control_body(tokens, pairs, end + 1, Control::Catch, language)
            else {
                break;
            };
            end = catch_end;
        }
    }
    if language != Language::Cpp
        && !function_keyword
        && !anonymous
        && body == end_of_header
        && tokens[body].line > tokens[close].line
        && prev.is_none_or(|t| matches!(t.spelling(), ";" | "}" | "{" | ")"))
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
        try_body,
    })
}

fn is_disallowed_method_name(name: &str, language: Language) -> bool {
    matches!(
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
    ) || (language == Language::Cpp
        && matches!(
            name,
            "delete"
                | "sizeof"
                | "alignof"
                | "decltype"
                | "typeid"
                | "static_assert"
                | "noexcept"
                | "requires"
                | "throw"
                | "else"
                | "co_return"
                | "co_yield"
                | "co_await"
                | "constexpr"
                | "consteval"
        ))
}

fn is_disallowed_method_prev(prev: &str, language: Language) -> bool {
    matches!(
        prev,
        "." | "?." | "new" | "@" | "=" | "return" | "=>" | "extends" | "record"
    ) || (language == Language::Cpp
        && matches!(
            prev,
            "->" | "->*" | ".*" | "delete" | "throw" | "," | "(" | "?" | "&&" | "||"
        ))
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CppTail {
    Qualifiers,
    TrailingReturn,
    Requires,
    InitList,
}

enum CppBodyOutcome {
    Found { body: usize, try_body: bool },
    Incomplete,
    NotFunction,
}

fn cpp_body_after_params(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    mut at: usize,
) -> CppBodyOutcome {
    let mut state = CppTail::Qualifiers;
    let mut expect_requires_body = false;
    let mut saw_try = false;
    while let Some(token) = tokens.get(at) {
        if token.directive {
            at += 1;
            continue;
        }
        if !token.literal() && token.spelling() == "{" {
            if state == CppTail::Requires && expect_requires_body {
                let Some(close) = pairs.partner(at) else {
                    return CppBodyOutcome::Incomplete;
                };
                at = close + 1;
                expect_requires_body = false;
                continue;
            }
            if state == CppTail::InitList {
                let Some(close) = pairs.partner(at) else {
                    return CppBodyOutcome::Incomplete;
                };
                if is(tokens, close + 1, ",") {
                    at = close + 2;
                    continue;
                }
                if is(tokens, close + 1, "{") {
                    return CppBodyOutcome::Found {
                        body: close + 1,
                        try_body: saw_try,
                    };
                }
            }
            return CppBodyOutcome::Found {
                body: at,
                try_body: saw_try,
            };
        }
        if expect_requires_body {
            if !token.literal() && token.spelling() == "(" {
                let Some(close) = pairs.partner(at) else {
                    return CppBodyOutcome::Incomplete;
                };
                at = close + 1;
                continue;
            }
            return CppBodyOutcome::Incomplete;
        }
        let Some(next) = cpp_tail_step(
            tokens,
            pairs,
            at,
            &mut state,
            &mut expect_requires_body,
            &mut saw_try,
        ) else {
            return CppBodyOutcome::NotFunction;
        };
        at = next;
    }
    if expect_requires_body {
        CppBodyOutcome::Incomplete
    } else {
        CppBodyOutcome::NotFunction
    }
}

fn cpp_tail_step(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    at: usize,
    state: &mut CppTail,
    expect_requires_body: &mut bool,
    saw_try: &mut bool,
) -> Option<usize> {
    let token = &tokens[at];
    if token.literal() {
        return matches!(state, CppTail::InitList | CppTail::Requires).then_some(at + 1);
    }
    match token.spelling() {
        ";" | "}" | ")" | "]" | "=" => None,
        ":" if *state != CppTail::TrailingReturn => {
            *state = CppTail::InitList;
            Some(at + 1)
        }
        "->" => {
            *state = CppTail::TrailingReturn;
            Some(at + 1)
        }
        "requires" => {
            if *state == CppTail::Requires {
                *expect_requires_body = true;
            } else {
                *state = CppTail::Requires;
            }
            Some(at + 1)
        }
        "try" if *state != CppTail::InitList => {
            *saw_try = true;
            *state = CppTail::Qualifiers;
            Some(at + 1)
        }
        "noexcept" | "throw" | "__attribute__" => Some(if is(tokens, at + 1, "(") {
            pairs.after_group(at + 1)
        } else {
            at + 1
        }),
        "[" => Some(pairs.after_group(at)),
        "<" if *state != CppTail::Qualifiers => angle_end(tokens, pairs, at),
        "(" => cpp_tail_paren(tokens, pairs, at, *state),
        text if *state != CppTail::Qualifiers || is_cpp_qualifier(text) => Some(at + 1),
        _ => None,
    }
}

fn cpp_tail_paren(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    at: usize,
    state: CppTail,
) -> Option<usize> {
    let allowed = matches!(state, CppTail::InitList | CppTail::Requires)
        || (state == CppTail::TrailingReturn
            && at
                .checked_sub(1)
                .is_some_and(|prev| matches!(tokens[prev].spelling(), "decltype" | "typeof")));
    allowed.then(|| pairs.after_group(at))
}

fn is_cpp_qualifier(text: &str) -> bool {
    matches!(
        text,
        "const" | "volatile" | "override" | "final" | "mutable" | "&" | "&&"
    )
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
                    let next = angle_end(tokens, pairs, at)?;
                    debug_assert!(next > at);
                    at = next;
                    continue;
                }
                ";" | "}" | ")" | "=>" | "=" => return None,
                _ => {}
            }
        }
        let next = pairs.after_group(at);
        debug_assert!(next > at);
        at = next;
    }
    None
}

fn arrow<'a>(
    tokens: &'a [Token<'_>],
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
            .find_map(|index| {
                let prior = index.checked_sub(1)?;
                (is(tokens, index, ":") && is(tokens, prior, ")")).then_some(prior)
            })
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
        try_body: false,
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

fn assigned_name<'a>(tokens: &'a [Token<'_>], start: usize) -> &'a str {
    let at = tokens[..start]
        .iter()
        .rposition(|token| !matches!(token.spelling(), "async" | "move"))
        .map_or(0, |prior| prior + 1);
    if at >= 2 && matches!(tokens[at - 1].spelling(), "=" | ":") && word(&tokens[at - 2]) {
        tokens[at - 2].spelling()
    } else {
        ""
    }
}

fn word(token: &Token<'_>) -> bool {
    !token.literal()
        && token
            .spelling()
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || matches!(c, '_' | '$'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;
    use crate::structure::tests::assert_functions;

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
