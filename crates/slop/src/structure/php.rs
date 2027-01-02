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
    let body = after_signature(tokens, pairs, close)?;
    let (body, end) = if arrow && is(tokens, body, "=>") {
        let body = body + 1;
        (body, expression_ends.get(body)?.checked_sub(1)?)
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
        try_body: false,
    })
}

fn after_signature(tokens: &[Token<'_>], pairs: &Delimiters, close: usize) -> Option<usize> {
    let mut body = close + 1;
    if tokens
        .get(body)
        .is_some_and(|token| token.text.eq_ignore_ascii_case("use"))
    {
        body = pairs.partner(body + 1)? + 1;
    }
    if is(tokens, body, ":") {
        body += 1;
        body += tokens
            .get(body..)
            .unwrap_or_default()
            .iter()
            .take_while(|token| {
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
            })
            .count();
    }
    Some(body)
}

/// Index the separators for non-default match arms, skipping nested groups and arrow heads.
pub(super) fn match_arms(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    spans: &[Span<'_>],
) -> Vec<bool> {
    let mut arrows = vec![false; tokens.len()];
    for span in spans {
        if let Some(arrow) = span.body.checked_sub(1)
            && is(tokens, arrow, "=>")
        {
            arrows[arrow] = true;
        }
    }
    let mut arms = vec![false; tokens.len()];
    for index in 0..tokens.len() {
        if let Some((body, end)) = match_body(tokens, pairs, index) {
            mark_separators(tokens, pairs, &arrows, &mut arms, body, end);
        }
    }
    arms
}

fn match_body(tokens: &[Token<'_>], pairs: &Delimiters, index: usize) -> Option<(usize, usize)> {
    let token = &tokens[index];
    if token.literal()
        || !token.text.eq_ignore_ascii_case("match")
        || !is(tokens, index + 1, "(")
        || index
            .checked_sub(1)
            .is_some_and(|prev| matches!(tokens[prev].text, "->" | "?->" | "::" | "\\"))
    {
        return None;
    }

    let body = pairs
        .partner(index + 1)
        .map(|end| end + 1)
        .filter(|&body| is(tokens, body, "{"))?;
    Some((body, pairs.partner(body)?))
}

fn mark_separators(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    arrows: &[bool],
    arms: &mut [bool],
    body: usize,
    end: usize,
) {
    let mut at = body + 1;
    let mut pattern = true;
    let mut default = false;
    while let Some(token) = tokens[..end].get(at) {
        if !token.literal() {
            match (token.text, pattern) {
                ("=>", true) if !arrows[at] => {
                    arms[at] = !default;
                    pattern = false;
                }
                (",", false) => {
                    pattern = true;
                    default = false;
                }
                (keyword, true) if is_default_pattern(tokens, keyword, at, body) => default = true,
                _ => {}
            }
        }
        at = pairs.after_group(at);
    }
}

fn is_default_pattern(tokens: &[Token<'_>], keyword: &str, at: usize, body: usize) -> bool {
    keyword.eq_ignore_ascii_case("default") && (at == body + 1 || is(tokens, at - 1, ","))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;
    use crate::structure::extract;

    fn arm_lines(source: &str) -> Vec<u32> {
        let lexed = lex(source, Language::Php);
        let pairs = Delimiters::new(&lexed.tokens);
        let mut spans = Vec::new();
        let mut ends = vec![lexed.tokens.len(); lexed.tokens.len() + 1];
        for index in (0..lexed.tokens.len()).rev() {
            let token = &lexed.tokens[index];
            let next_index = pairs.after_group(index);
            ends[index] = if !token.literal() && matches!(token.text, "," | ";" | ")" | "]" | "}") {
                index
            } else {
                ends[next_index]
            };
        }
        for (index, token) in lexed.tokens.iter().enumerate() {
            if !token.literal()
                && (token.text.eq_ignore_ascii_case("function")
                    || token.text.eq_ignore_ascii_case("fn"))
                && let Some(span) = function(&lexed.tokens, &pairs, &ends, index)
            {
                spans.push(span);
            }
        }
        let arms = match_arms(&lexed.tokens, &pairs, &spans);
        lexed
            .tokens
            .iter()
            .zip(arms)
            .filter_map(|(token, is_arm)| is_arm.then_some(token.line))
            .collect()
    }

    #[test]
    fn php_functions_handle_references_multiline_arrows_and_reject_non_declarations() {
        let valid = concat!(
            "<?php\n",
            "function &byRef($a) { return $a; }\n",
            "$ref = fn &($a) =>\n",
            "    $a ? 1 : 0;\n",
        );
        let result = extract(&lex(valid, Language::Php), Language::Php);
        assert_eq!(
            result
                .functions
                .iter()
                .map(|f| (
                    f.name.as_str(),
                    f.start_line,
                    f.end_line,
                    f.cc,
                    f.param_count
                ))
                .collect::<Vec<_>>(),
            [("byRef", 2, 2, 1, 1), ("<anonymous:3>", 3, 4, 2, 1)]
        );
        assert_eq!(
            result
                .bodies
                .iter()
                .map(|b| (b.start_line, b.end_line))
                .collect::<Vec<_>>(),
            [(2, 2), (4, 4)]
        );

        let rejected = concat!(
            "<?php\n",
            "$map = [$obj->fn(1) => 2, $obj?->fn(2) => 3, Foo::fn(3) => 4, \\fn(4) => 5];\n",
            "function true() {}\n",
            "function +() {}\n",
            "function $var() {}\n",
            "fn ($x) { return $x; }\n",
            "$bad = [function ($x) => 1];\n",
        );
        let result = extract(&lex(rejected, Language::Php), Language::Php);
        assert!(result.functions.is_empty(), "{:?}", result.functions);
    }

    #[test]
    fn php_match_arms_skip_arrows_non_match_blocks_and_track_default_positions() {
        let source = concat!(
            "<?php\n",
            "if ($x) { yield 1 => 2; }\n",
            "match [$x] { 'a' => 1 }\n",
            "$obj->match($x) { 'a' => 1 }\n",
            "match ($x) {\n",
            "    fn ($v) =>\n",
            "        $v => 1,\n",
            "    'c' => fn ($v) =>\n",
            "        $v,\n",
            "    default,\n",
            "        => 0,\n",
            "};\n",
            "match ($x) {\n",
            "    default => 0,\n",
            "    $obj->default => 1,\n",
            "};\n",
            "match ($x) {\n",
            "    $a => 1,\n",
            "};\n",
        );
        assert_eq!(arm_lines(source), [7, 8, 15, 18]);
    }
}
