use super::super::{Control, control_body};
use super::{Delimiters, Language, Token, body_after, is};

pub(in crate::structure::brace) fn control(text: &str) -> Option<Control> {
    match text {
        "if" => Some(Control::Conditional),
        "else" => Some(Control::Else),
        "for" | "while" => Some(Control::Loop),
        "repeat" => Some(Control::Do),
        "do" => Some(Control::Try),
        "catch" => Some(Control::Catch),
        "switch" => Some(Control::Match),
        _ => None,
    }
}

pub(super) fn block(tokens: &[Token<'_>], pairs: &Delimiters, at: usize) -> Option<usize> {
    match tokens[at].text {
        "class" | "struct" | "enum" | "extension" | "actor" | "protocol" | "defer" | "var" => {
            body_after(tokens, pairs, at + 1)
        }
        "while" if follows_repeat(tokens, pairs, at) => None,
        word => {
            control_body(tokens, pairs, at, control(word)?, Language::Swift).map(|(body, _)| body)
        }
    }
}

fn follows_repeat(tokens: &[Token<'_>], pairs: &Delimiters, at: usize) -> bool {
    at.checked_sub(1)
        .filter(|&close| is(tokens, close, "}"))
        .and_then(|close| pairs.partner(close))
        .and_then(|open| open.checked_sub(1))
        .is_some_and(|prior| is(tokens, prior, "repeat"))
}

pub(in crate::structure::brace) fn decision(before: &[Token<'_>], token: &Token<'_>) -> bool {
    match token.text {
        "if" | "guard" | "for" | "while" | "repeat" | "catch" | "&&" | "||" | "??" => true,
        "case" => !matches!(
            before.last().map(|t| t.text),
            Some("if" | "guard" | "for" | "while")
        ),
        "where" => before
            .iter()
            .rev()
            .take_while(|t| !matches!(t.text, "{" | "}" | ";" | ":"))
            .any(|t| matches!(t.text, "case" | "catch" | "for")),
        // Swift requires whitespace before an infix question mark. Postfix
        // optionals, including try? and as?, are adjacent to their operand.
        "?" => before
            .last()
            .is_some_and(|prev| prev.start_byte + prev.text.len() < token.start_byte),
        _ => false,
    }
}
