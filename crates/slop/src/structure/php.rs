use super::{Delimiters, Language, Token, brace::Span, is, parameter_count};

pub(super) fn function<'a>(
    tokens: &[Token<'a>],
    pairs: &Delimiters,
    expression_ends: &[usize],
    start: usize,
) -> Option<Span<'a>> {
    let arrow = tokens[start].text.eq_ignore_ascii_case("fn");
    if start > 0 && matches!(tokens[start - 1].text, "use" | "->" | "?->" | "::" | "\\") {
        return None;
    }
    let mut open = start + 1 + usize::from(is(tokens, start + 1, "&"));
    let mut name = "";
    if !arrow && !is(tokens, open, "(") {
        name = tokens
            .get(open)
            .filter(|token| {
                !token.literal()
                    && token
                        .text
                        .starts_with(|ch: char| ch == '_' || ch.is_alphabetic() || !ch.is_ascii())
            })?
            .text;
        open += 1;
    }
    if !is(tokens, open, "(") {
        return None;
    }
    let close = pairs.partner(open)?;
    let mut body = close + 1;
    if tokens
        .get(body)
        .is_some_and(|token| token.text.eq_ignore_ascii_case("use"))
    {
        body = pairs.partner(body + 1)? + 1;
    }
    if is(tokens, body, ":") {
        body += 1;
        while tokens.get(body).is_some_and(|token| {
            if token.literal() {
                ["null", "false", "true"]
                    .iter()
                    .any(|literal| token.text.eq_ignore_ascii_case(literal))
            } else {
                token
                    .text
                    .starts_with(|ch: char| ch == '_' || ch.is_alphabetic() || !ch.is_ascii())
                    || matches!(token.text, "?" | "\\" | "&" | "|" | "(" | ")")
            }
        }) {
            body += 1;
        }
    }
    let (body, end) = if arrow && is(tokens, body, "=>") {
        (body + 1, expression_ends.get(body + 1)?.checked_sub(1)?)
    } else if !arrow && is(tokens, body, "{") {
        (body, pairs.partner(body)?)
    } else {
        return None;
    };
    (end >= body).then(|| Span {
        start,
        body,
        end,
        name,
        params: parameter_count(tokens, pairs, open + 1, close, Language::Php),
    })
}

/// Index the separators for non-default match arms, skipping nested groups and arrow heads.
pub(super) fn match_arms(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    spans: &[Span<'_>],
) -> Vec<bool> {
    let mut arrows = vec![false; tokens.len()];
    for span in spans {
        if span.body > 0 && is(tokens, span.body - 1, "=>") {
            arrows[span.body - 1] = true;
        }
    }
    let mut arms = vec![false; tokens.len()];
    for (index, token) in tokens.iter().enumerate() {
        if token.literal()
            || !token.text.eq_ignore_ascii_case("match")
            || !is(tokens, index + 1, "(")
            || index
                .checked_sub(1)
                .is_some_and(|prev| matches!(tokens[prev].text, "->" | "?->" | "::" | "\\"))
        {
            continue;
        }
        let Some(body) = pairs
            .partner(index + 1)
            .map(|end| end + 1)
            .filter(|&body| is(tokens, body, "{"))
        else {
            continue;
        };
        let Some(end) = pairs.partner(body) else {
            continue;
        };
        let mut at = body + 1;
        let mut pattern = true;
        let mut default = false;
        while at < end {
            let token = tokens[at];
            if !token.literal() {
                match token.text {
                    "=>" if pattern && !arrows[at] => {
                        arms[at] = !default;
                        pattern = false;
                    }
                    "," if !pattern => {
                        pattern = true;
                        default = false;
                    }
                    keyword
                        if pattern
                            && keyword.eq_ignore_ascii_case("default")
                            && (at == body + 1 || is(tokens, at - 1, ",")) =>
                    {
                        default = true
                    }
                    _ => {}
                }
            }
            at = pairs.after_group(at);
        }
    }
    arms
}
