//! Function, method, closure, and arrow span discovery for brace-delimited languages.

use std::ops::Range;

use super::super::{Delimiters, Language, Token, angle_end, is, parameter_count, php};
use super::Span;
use super::cpp::{
    CppBodyOutcome, cpp_body_after_params, extend_function_try_catches,
    is_cpp_disallowed_method_name, is_cpp_disallowed_method_prev,
};
use super::decisions::{Control, control_body, keyword};

struct FunctionScanState {
    // Only switch braces track whether an arm is waiting for its separator.
    java_switch: Vec<Option<bool>>,
    java_pending_switch: Option<usize>,
    type_alias_end: usize,
    cpp_header_tails: Vec<Range<usize>>,
}

impl FunctionScanState {
    fn new() -> Self {
        Self {
            java_switch: Vec::new(),
            java_pending_switch: None,
            type_alias_end: 0,
            cpp_header_tails: Vec::new(),
        }
    }

    fn update_node_type_alias(
        &mut self,
        tokens: &[Token<'_>],
        pairs: &Delimiters,
        ends: &[usize],
        index: usize,
        text: &str,
    ) -> bool {
        if index < self.type_alias_end {
            return true;
        }
        if text == "type" && tokens.get(index + 1).is_some_and(word) {
            let next = index + 2;
            let equals = if is(tokens, next, "<") {
                angle_end(tokens, pairs, next).unwrap_or(next)
            } else {
                next
            };
            if is(tokens, equals, "=") {
                self.type_alias_end = ends[equals];
            }
        }
        false
    }

    fn update_java_switch(
        &mut self,
        tokens: &[Token<'_>],
        pairs: &Delimiters,
        index: usize,
        text: &str,
    ) -> bool {
        if text == "switch"
            && let Some((body, _)) =
                control_body(tokens, pairs, index, Control::Match, Language::Java)
        {
            self.java_pending_switch = Some(body);
        }
        match text {
            "{" => self
                .java_switch
                .push((self.java_pending_switch == Some(index)).then_some(false)),
            "}" => {
                self.java_switch.pop();
            }
            "case" | "default" => {
                if let Some(Some(arm)) = self.java_switch.last_mut() {
                    *arm = true;
                }
            }
            ":" => {
                if let Some(Some(arm)) = self.java_switch.last_mut() {
                    *arm = false;
                }
            }
            "->" => {
                if let Some(Some(arm @ true)) = self.java_switch.last_mut() {
                    *arm = false;
                    return true;
                }
            }
            _ => {}
        }
        false
    }
}

pub(super) fn functions<'a>(
    tokens: &'a [Token<'_>],
    language: Language,
    pairs: &Delimiters,
) -> (Vec<Span<'a>>, bool) {
    let mut found = Vec::new();
    let mut incomplete = false;
    let ends = expression_ends(tokens, language, pairs);
    let mut state = FunctionScanState::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.literal() {
            continue;
        }
        let text = token.spelling();
        let skip = match language {
            Language::Node => state.update_node_type_alias(tokens, pairs, &ends, index, text),
            Language::Java => state.update_java_switch(tokens, pairs, index, text),
            _ => false,
        };
        if skip {
            continue;
        }
        if let Some(function) = state.match_at(
            tokens,
            language,
            pairs,
            &ends,
            (index, text),
            &mut incomplete,
        ) {
            found.push(function);
        }
    }
    (found, incomplete)
}

impl FunctionScanState {
    fn match_at<'a>(
        &mut self,
        tokens: &'a [Token<'_>],
        language: Language,
        pairs: &Delimiters,
        ends: &[usize],
        at: (usize, &str),
        incomplete: &mut bool,
    ) -> Option<Span<'a>> {
        let (index, text) = at;
        match (language, keyword(text, language).as_ref()) {
            (Language::Php, "function" | "fn") => php::function(tokens, pairs, ends, index),
            (Language::Rust, "fn") => rust_function(tokens, pairs, index),
            (Language::Rust, "|" | "||") if expression_prefix(tokens, index) => {
                rust_closure(tokens, pairs, ends, index)
            }
            (Language::Node, "=>") | (Language::Java, "->") => {
                arrow(tokens, pairs, ends, index, language)
            }
            (Language::Node | Language::Java, "(") => {
                method(tokens, pairs, index, language, incomplete)
            }
            (Language::Cpp, "(") => self.match_cpp_method(tokens, pairs, index, incomplete),
            _ => None,
        }
    }

    fn match_cpp_method<'a>(
        &mut self,
        tokens: &'a [Token<'_>],
        pairs: &Delimiters,
        index: usize,
        incomplete: &mut bool,
    ) -> Option<Span<'a>> {
        self.expire_cpp_header_tails(index);
        if self
            .cpp_header_tails
            .iter()
            .any(|range| range.contains(&index))
        {
            return None;
        }
        let matched = method(tokens, pairs, index, Language::Cpp, incomplete);
        if let Some(ref span) = matched
            && let Some(close) = pairs.partner(index)
        {
            let tail = (close + 1)..span.body;
            if !tail.is_empty() {
                self.cpp_header_tails.push(tail);
            }
        }
        matched
    }

    fn expire_cpp_header_tails(&mut self, index: usize) {
        self.cpp_header_tails.retain(|range| index < range.end);
    }
}

pub(super) fn expression_ends(
    tokens: &[Token<'_>],
    language: Language,
    pairs: &Delimiters,
) -> Vec<usize> {
    let mut ends = vec![tokens.len(); tokens.len() + 1];
    for index in (0..tokens.len()).rev() {
        let token = &tokens[index];
        let next_index = pairs.after_group(index);
        let asi = language == Language::Node && is_node_asi_boundary(tokens, next_index);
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

fn is_node_asi_boundary(tokens: &[Token<'_>], next_index: usize) -> bool {
    tokens.get(next_index).is_some_and(|next| {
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
    })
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

fn method<'a>(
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
        && !prefix.function_keyword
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

pub(super) fn method_start(tokens: &[Token<'_>], open: usize) -> Option<usize> {
    let previous = open.checked_sub(1)?;
    if matches!(tokens[previous].text, ">" | ">>" | ">>>") {
        generic_open(tokens, previous)?.checked_sub(1)
    } else {
        Some(previous)
    }
}

pub(super) fn generic_open(tokens: &[Token<'_>], close: usize) -> Option<usize> {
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

pub(super) fn body_after_type(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    mut at: usize,
) -> Option<usize> {
    while let Some(token) = tokens.get(at) {
        if !token.literal() {
            match token.text {
                "{" => {
                    let after = pairs.partner(at)? + 1;
                    if is(tokens, after, "{") {
                        return Some(after);
                    }
                    return (!is(tokens, after, "=>")).then_some(at);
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

pub(super) fn arrow<'a>(
    tokens: &'a [Token<'_>],
    pairs: &Delimiters,
    ends: &[usize],
    at: usize,
    language: Language,
) -> Option<Span<'a>> {
    let previous = at.checked_sub(1)?;
    let close = arrow_param_close(tokens, previous, language);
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
    } else if word(tokens.get(previous)?)
        || (language == Language::CSharp && tokens[previous].ident())
    {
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

fn arrow_param_close(tokens: &[Token<'_>], previous: usize, language: Language) -> Option<usize> {
    if is(tokens, previous, ")") {
        return Some(previous);
    }
    if language != Language::Node {
        return None;
    }
    (0..previous)
        .rev()
        .take_while(|&index| !matches!(tokens[index].text, "=" | ";" | "{" | "}" | "=>"))
        .find_map(|index| {
            let prior = index.checked_sub(1)?;
            (is(tokens, index, ":") && is(tokens, prior, ")")).then_some(prior)
        })
}

pub(super) fn body_end(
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

pub(super) fn word(token: &Token<'_>) -> bool {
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

    #[test]
    fn cpp_method_header_tail_covers_only_tokens_between_parameters_and_body() {
        let lexed = lex("Widget() : value(0) {}", Language::Cpp);
        let tokens = &lexed.tokens;
        let pairs = Delimiters::new(tokens);
        let mut state = FunctionScanState::new();
        let mut incomplete = false;
        let expected_tail = 3..8;

        let body = state
            .match_cpp_method(tokens, &pairs, 1, &mut incomplete)
            .map(|span| span.body);

        assert_eq!(body, Some(expected_tail.end));
        assert_eq!(
            state.cpp_header_tails.as_slice(),
            std::slice::from_ref(&expected_tail)
        );
    }

    #[test]
    fn cpp_header_tail_expires_at_its_exclusive_end() {
        let ending_tail = 3..8;
        let active_tail = 7..10;
        let index = ending_tail.end;
        let mut state = FunctionScanState {
            cpp_header_tails: vec![ending_tail, active_tail.clone()],
            ..FunctionScanState::new()
        };

        state.expire_cpp_header_tails(index);

        assert_eq!(
            state.cpp_header_tails.as_slice(),
            std::slice::from_ref(&active_tail)
        );
    }
}
