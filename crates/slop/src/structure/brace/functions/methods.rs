use super::super::cpp::{
    CppBodyOutcome, cpp_body_after_params, extend_function_try_catches,
    is_cpp_disallowed_method_name, is_cpp_disallowed_method_prev,
};
use super::{
    Delimiters, Language, Span, Token, assigned_name, body_after_type, is, parameter_count, word,
};

struct MethodPrefix<'a> {
    start: usize,
    name: &'a str,
    prev: Option<&'a Token<'a>>,
    function_keyword: bool,
    anonymous: bool,
}

fn parse_method_prefix<'a>(
    tokens: &'a [Token<'_>],
    open: usize,
    language: Language,
) -> Option<MethodPrefix<'a>> {
    let start = method_start(tokens, open)?;
    let name_token = tokens.get(start)?;
    let name = name_token.spelling();
    let prev = start.checked_sub(1).and_then(|i| tokens.get(i));
    let function_keyword = has_function_keyword(tokens, start, prev);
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
    Some(MethodPrefix {
        start,
        name,
        prev,
        function_keyword,
        anonymous,
    })
}

fn resolve_method_body(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    body: usize,
    language: Language,
    incomplete: &mut bool,
) -> Option<(usize, bool)> {
    if language == Language::Cpp {
        return match cpp_body_after_params(tokens, pairs, body) {
            CppBodyOutcome::Found { body, try_body } => Some((body, try_body)),
            CppBodyOutcome::Incomplete => {
                *incomplete = true;
                None
            }
            CppBodyOutcome::NotFunction => None,
        };
    }
    let header_end = match tokens.get(body)?.spelling() {
        "{" => Some(body),
        "throws" if language == Language::Java => body_after_type(tokens, pairs, body),
        ":" if language == Language::Node => body_after_type(tokens, pairs, body),
        _ => None,
    }?;
    Some((header_end, false))
}

pub(super) fn method<'a>(
    tokens: &'a [Token<'_>],
    pairs: &Delimiters,
    open: usize,
    language: Language,
    incomplete: &mut bool,
) -> Option<Span<'a>> {
    let close = pairs.partner(open)?;
    let prefix = parse_method_prefix(tokens, open, language)?;
    let body = close + 1;
    let (end_of_header, try_body) = resolve_method_body(tokens, pairs, body, language, incomplete)?;
    if language == Language::Node && is(tokens, end_of_header + 1, "=>") {
        return None;
    }
    let mut end = pairs.partner(end_of_header)?;
    if try_body {
        end = extend_function_try_catches(tokens, pairs, end);
    }
    if is_detached_call_block(tokens, &prefix, language, close, body, end_of_header) {
        return None;
    }
    let start = prefix.start - usize::from(prefix.function_keyword);
    let name = if prefix.anonymous {
        assigned_name(tokens, start)
    } else {
        prefix.name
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

fn is_detached_call_block(
    tokens: &[Token<'_>],
    prefix: &MethodPrefix<'_>,
    language: Language,
    close: usize,
    body: usize,
    end_of_header: usize,
) -> bool {
    language != Language::Cpp
        && !prefix.anonymous
        && body == end_of_header
        && tokens[body].line > tokens[close].line
        && prefix
            .prev
            .is_none_or(|t| matches!(t.spelling(), ";" | "}" | "{" | ")"))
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
    ) || (language == Language::Cpp && is_cpp_disallowed_method_name(name))
}

fn is_disallowed_method_prev(prev: &str, language: Language) -> bool {
    matches!(
        prev,
        "." | "?." | "new" | "@" | "=" | "return" | "=>" | "extends" | "record"
    ) || (language == Language::Cpp && is_cpp_disallowed_method_prev(prev))
}

pub(in crate::structure::brace) fn method_start(
    tokens: &[Token<'_>],
    open: usize,
) -> Option<usize> {
    let previous = open.checked_sub(1)?;
    if matches!(tokens[previous].text, ">" | ">>" | ">>>") {
        generic_open(tokens, previous)?.checked_sub(1)
    } else {
        Some(previous)
    }
}

pub(in crate::structure::brace) fn generic_open(
    tokens: &[Token<'_>],
    close: usize,
) -> Option<usize> {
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

fn has_function_keyword(tokens: &[Token<'_>], start: usize, prev: Option<&Token<'_>>) -> bool {
    prev.is_some_and(|token| token.is("function"))
        || (prev.is_some_and(|token| token.is("*"))
            && start
                .checked_sub(2)
                .is_some_and(|prior| is(tokens, prior, "function")))
}
