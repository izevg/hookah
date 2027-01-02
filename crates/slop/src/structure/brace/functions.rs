//! Function, method, closure, and arrow span discovery for brace-delimited languages.

mod methods;
mod rust;

use std::ops::Range;

use super::super::{Delimiters, Language, Token, angle_end, is, parameter_count, php};
use super::Span;
use super::decisions::{Control, control_body, keyword};
use methods::method;
pub(super) use methods::{generic_open, method_start};
use rust::{expression_prefix, rust_closure, rust_function};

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
            "case" | "default" | ":" => {
                if let Some(Some(arm)) = self.java_switch.last_mut() {
                    *arm = text != ":";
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
    } else if word(&tokens[previous]) || tokens[previous].ident() {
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
