use super::{
    Delimiters, Language, Span, Token, angle_end, assigned_name, body_after_type, body_end, is,
    parameter_count, word,
};

pub(super) fn expression_prefix(tokens: &[Token<'_>], index: usize) -> bool {
    index == 0
        || matches!(
            tokens[index - 1].text,
            "=" | "(" | "[" | "{" | "," | ";" | "=>" | "return" | "move" | "async" | ":"
        )
}

pub(super) fn rust_function<'a>(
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

pub(super) fn rust_closure<'a>(
    tokens: &'a [Token<'_>],
    pairs: &Delimiters,
    ends: &[usize],
    start: usize,
) -> Option<Span<'a>> {
    let (mut body, params) = if is(tokens, start, "||") {
        (start + 1, 0)
    } else {
        let close = rust_closure_pipe_end(tokens, pairs, start)?;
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

fn rust_closure_pipe_end(tokens: &[Token<'_>], pairs: &Delimiters, start: usize) -> Option<usize> {
    let mut close = start + 1;
    while let Some(token) = tokens.get(close) {
        if token.is("|") {
            return Some(close);
        }
        if matches!(token.text, ";" | "}" | ")" | "=>" | "=") {
            return None;
        }
        let next = pairs.after_group(close);
        debug_assert!(next > close);
        close = next;
    }
    Some(close)
}
