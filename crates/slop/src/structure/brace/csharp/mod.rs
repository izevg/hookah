//! C# declarations and lambdas share the same arrow as a switch arm.
//! Identify arm separators first, then reserve arrows belonging to named members.

use super::super::parameter_count;
use super::functions::{arrow, body_end, expression_ends, method_start, word};
use super::{Delimiters, Language, Span, Token, is};

mod patterns;
pub(super) use patterns::{catch_head, decisions};

pub(super) fn functions<'a>(
    tokens: &'a [Token<'_>],
    pairs: &Delimiters,
    decisions: &[bool],
) -> Vec<Span<'a>> {
    let ends = expression_ends(tokens, Language::CSharp, pairs);
    let mut members = vec![false; tokens.len()];
    let mut spans = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        if token.literal() {
            continue;
        }
        let span = match token.text {
            "(" => method(tokens, pairs, &ends, at, decisions),
            "=>" if !decisions[at] && !members[at] => at
                .checked_sub(1)
                .and_then(|start| property(tokens, pairs, &ends, start))
                .or_else(|| arrow(tokens, pairs, &ends, at, Language::CSharp)),
            "get" | "set" | "init" => property(tokens, pairs, &ends, at),
            _ => None,
        };
        if let Some(span) = span {
            members[span.body - 1] = true;
            spans.push(span);
        }
    }
    spans
}

fn method<'a>(
    tokens: &'a [Token<'_>],
    pairs: &Delimiters,
    ends: &[usize],
    open: usize,
    decisions: &[bool],
) -> Option<Span<'a>> {
    let close = pairs.partner(open)?;
    let header = after_parameters(tokens, pairs, close + 1)?;
    if decisions.get(header) == Some(&true) {
        return None;
    }
    let (body, end) = member_body(tokens, pairs, ends, header)?;
    let (start, name) = method_name(tokens, open)?;
    Some(Span {
        start,
        name,
        body,
        end,
        params: parameter_count(tokens, pairs, open + 1, close, Language::CSharp),
        try_body: false,
    })
}

fn method_name<'a>(tokens: &'a [Token<'_>], open: usize) -> Option<(usize, &'a str)> {
    if let [.., operator, op] = &tokens[..open]
        && operator.is("operator")
    {
        return Some((open - 2, op.text));
    }
    let start = method_start(tokens, open)?;
    let name = &tokens[start];
    if !identifier(name)
        || matches!(
            name.text,
            "if" | "while"
                | "for"
                | "foreach"
                | "switch"
                | "catch"
                | "when"
                | "lock"
                | "using"
                | "fixed"
                | "checked"
                | "unchecked"
                | "new"
                | "return"
                | "async"
                | "static"
                | "base"
                | "this"
                | "throw"
                | "await"
        )
    {
        return None;
    }
    match tokens[..start].last().map(|t| t.text) {
        Some("~") => Some((start - 1, name.text)),
        Some("new" | "class" | "struct" | "record" | ":" | "." | "?.") => None,
        _ => Some((start, name.text)),
    }
}

fn identifier(token: &Token<'_>) -> bool {
    token.ident() || word(token)
}

pub(super) fn after_parens(tokens: &[Token<'_>], pairs: &Delimiters, open: usize) -> Option<usize> {
    if !is(tokens, open, "(") {
        return None;
    }
    Some(pairs.partner(open)? + 1)
}

fn after_parameters(tokens: &[Token<'_>], pairs: &Delimiters, at: usize) -> Option<usize> {
    match tokens.get(at)?.text {
        ":" if matches!(tokens.get(at + 1)?.text, "base" | "this") => {
            after_parens(tokens, pairs, at + 2)
        }
        "where" => (at..tokens.len()).find(|&i| matches!(tokens[i].text, "{" | "=>" | ";" | "}")),
        _ => Some(at),
    }
}

fn member_body(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    ends: &[usize],
    at: usize,
) -> Option<(usize, usize)> {
    let body = match tokens.get(at)?.text {
        "{" => at,
        "=>" => at + 1,
        _ => return None,
    };
    Some((body, body_end(tokens, pairs, ends, body)?))
}

fn property<'a>(
    tokens: &'a [Token<'_>],
    pairs: &Delimiters,
    ends: &[usize],
    start: usize,
) -> Option<Span<'a>> {
    let name = &tokens[start];
    let next = start + 1;
    let prior = tokens[..start].last()?.text;
    let accessor = matches!(name.text, "get" | "set" | "init")
        && matches!(
            prior,
            "{" | "}" | ";" | "]" | "private" | "protected" | "internal"
        );
    let (body, end) = if accessor && is(tokens, next, ";") {
        (next, next)
    } else {
        if !accessor && !expression_property(tokens, pairs, start) {
            return None;
        }
        member_body(tokens, pairs, ends, next)?
    };
    Some(Span {
        start,
        name: name.text,
        body,
        end,
        params: 0,
        try_body: false,
    })
}

fn expression_property(tokens: &[Token<'_>], pairs: &Delimiters, at: usize) -> bool {
    if !is(tokens, at + 1, "=>") || !identifier(&tokens[at]) {
        return false;
    }
    let prior = &tokens[at - 1];
    match prior.text {
        "return" | "async" | "static" | "throw" => false,
        ">" | ">>" | "]" | "?" => true,
        ")" => pairs.partner(at - 1).is_some_and(|open| {
            tokens[..open].last().is_none_or(|t| {
                super::decisions::control(t.text, Language::CSharp).is_none()
                    && !matches!(t.text, "using" | "lock" | "fixed")
            })
        }),
        _ => identifier(prior),
    }
}

pub(super) fn display_name(start: &str, name: &str) -> String {
    match start {
        "~" => format!("~{name}"),
        "operator" => format!("operator {name}"),
        _ => name.into(),
    }
}
