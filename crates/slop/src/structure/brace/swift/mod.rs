//! Reserve declaration and control bodies before interpreting remaining braces as closures.

mod closures;
mod flow;

use super::super::{angle_end, parameter_count};
use super::decisions::member_access;
use super::{Delimiters, Language, Span, Token, is};
pub(super) use flow::{control, decision};

pub(super) fn functions<'a>(tokens: &'a [Token<'_>], pairs: &Delimiters) -> Vec<Span<'a>> {
    let mut spans = Vec::new();
    let mut reserved = vec![false; tokens.len()];
    for (at, token) in tokens.iter().enumerate() {
        if tokens[..at]
            .last()
            .is_some_and(|prev| member_access(prev.text, Language::Swift))
        {
            continue;
        }
        if let Some(span) = declaration(tokens, pairs, at) {
            reserved[span.body] = true;
            spans.push(span);
        } else if let Some(body) = flow::block(tokens, pairs, at) {
            reserved[body] = true;
        } else if token.is("{")
            && !reserved[at]
            && !matches!(
                tokens.get(at + 1).map(|t| t.text),
                Some("willSet" | "didSet")
            )
            && let Some(end) = pairs.partner(at)
        {
            spans.push(closures::span(tokens, pairs, at, end));
        }
    }
    spans
}

fn declaration<'a>(tokens: &'a [Token<'_>], pairs: &Delimiters, start: usize) -> Option<Span<'a>> {
    let keyword = tokens[start].text;
    let next = start + 1;
    let (name, head, params) = match keyword {
        "func" => {
            let name = tokens.get(next)?.text;
            let (after, count) = parameters(tokens, pairs, next + 1)?;
            (name, after, count)
        }
        "init" | "subscript" => {
            let open = match tokens.get(next)?.text {
                "?" | "!" => next + 1,
                _ => next,
            };
            let (after, count) = parameters(tokens, pairs, open)?;
            (keyword, after, count)
        }
        "deinit" => (keyword, next, 0),
        "get" | "set" | "willSet" | "didSet" => {
            let (after, count) = accessor(tokens, pairs, start, next)?;
            (keyword, after, count)
        }
        _ => return None,
    };
    let body = body_after(tokens, pairs, head)?;
    Some(Span {
        start,
        body,
        end: pairs.partner(body)?,
        name,
        params,
        try_body: false,
    })
}

fn accessor(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    start: usize,
    next: usize,
) -> Option<(usize, u32)> {
    if !accessor_position(tokens, pairs, start) {
        return None;
    }
    let (after, count) = if !tokens[start].is("get") && is(tokens, next, "(") {
        parameters(tokens, pairs, next)?
    } else {
        (next, 0)
    };
    matches!(tokens.get(after)?.text, "{" | "async" | "throws").then_some((after, count))
}

fn accessor_position(tokens: &[Token<'_>], pairs: &Delimiters, start: usize) -> bool {
    match tokens[..start].last().map(|t| t.text) {
        Some("{" | "}" | "mutating" | "nonmutating") => true,
        Some(")") => pairs
            .partner(start - 1)
            .and_then(|open| tokens[..open].last())
            .is_some_and(|t| t.text.starts_with('@')),
        Some(prior) => prior.starts_with('@'),
        None => false,
    }
}

// Skip attribute arguments only when another signature component follows.
// In @Sendable (x, y) in ... the group itself is the parameter list.
fn after_attributes(tokens: &[Token<'_>], pairs: &Delimiters, mut at: usize) -> usize {
    while tokens.get(at).is_some_and(|t| t.text.starts_with('@')) {
        at = pairs.after_group(at);
        if is(tokens, at, "(") {
            let after = pairs.after_group(at);
            if tokens
                .get(after)
                .is_some_and(|t| t.ident() || matches!(t.text, "(" | "[" | "_"))
            {
                at = after;
            }
        }
    }
    at
}

fn parameters(tokens: &[Token<'_>], pairs: &Delimiters, mut open: usize) -> Option<(usize, u32)> {
    if is(tokens, open, "<") {
        open = angle_end(tokens, pairs, open)?;
    }
    if !is(tokens, open, "(") {
        return None;
    }
    let end = pairs.partner(open)?;
    let count = parameter_count(tokens, pairs, open + 1, end, Language::Swift);
    Some((end + 1, count))
}

// Protocol requirements have no body. Stop at the next declaration instead of
// claiming its braces. Skip tuple and function types as a unit.
fn body_after(tokens: &[Token<'_>], pairs: &Delimiters, mut at: usize) -> Option<usize> {
    while let Some(token) = tokens.get(at) {
        match token.text {
            "{" => return Some(at),
            ")" | "]" | "}" | ";" | "=" | "func" | "init" | "deinit" | "subscript" | "var"
            | "let" | "class" | "struct" | "enum" | "extension" | "protocol" => break,
            _ => at = pairs.after_group(at),
        }
    }
    None
}
