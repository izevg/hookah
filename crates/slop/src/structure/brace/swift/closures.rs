use super::{Delimiters, Language, Span, Token, is, parameter_count};

pub(super) fn span<'a>(
    tokens: &'a [Token<'_>],
    pairs: &Delimiters,
    open: usize,
    end: usize,
) -> Span<'a> {
    let mut start = open + 1;
    while tokens.get(start).is_some_and(|t| t.text.starts_with('@')) {
        start = pairs.after_group(start);
    }
    if is(tokens, start, "[") {
        start = pairs.after_group(start);
    }
    let signature = signature_end(tokens, pairs, start, end);
    let params = signature.map_or(0, |separator| {
        if is(tokens, start, "(") {
            parameter_count(
                tokens,
                pairs,
                start + 1,
                pairs.partner(start).unwrap_or(separator),
                Language::Swift,
            )
        } else {
            parameter_count(tokens, pairs, start, separator, Language::Swift)
        }
    });
    Span {
        start: open,
        body: signature.unwrap_or(open),
        end,
        name: "",
        params,
        try_body: false,
    }
}

fn signature_end(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    mut at: usize,
    end: usize,
) -> Option<usize> {
    while let Some(token) = tokens[..end].get(at) {
        match token.text {
            "in" => return Some(at),
            "for" | "return" | "=" | ";" | "{" => break,
            _ => at = pairs.after_group(at),
        }
    }
    None
}
