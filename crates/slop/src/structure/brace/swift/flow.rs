use super::super::{Control, control_body};
use super::{Delimiters, Language, Token, angle_end, body_after, is};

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
        "class" | "struct" | "enum" | "extension" | "actor" | "protocol" | "defer" => {
            body_after(tokens, pairs, at + 1)
        }
        "var"
            if is(tokens, at + 2, ":")
                && !matches!(tokens[..at].last().map(|t| t.text), Some("case" | "catch")) =>
        {
            property_body(tokens, pairs, at + 3)
        }
        "while" if follows_repeat(tokens, pairs, at) => None,
        word => {
            control_body(tokens, pairs, at, control(word)?, Language::Swift).map(|(body, _)| body)
        }
    }
}

// A computed property requires a type annotation. Stop as soon as the type
// ends so a following statement can own its trailing closure.
fn property_body(tokens: &[Token<'_>], pairs: &Delimiters, start: usize) -> Option<usize> {
    let mut cursor = super::after_attributes(tokens, pairs, start);
    let mut needs_type = true;
    while let Some(token) = tokens.get(cursor) {
        match token.text {
            "{" => return Some(cursor),
            "." | "&" | "->" | "some" | "any" => needs_type = true,
            "?" | "!" | "async" | "throws" => {}
            "<" => {
                cursor = angle_end(tokens, pairs, cursor)?;
                continue;
            }
            _ if needs_type => needs_type = false,
            _ => break,
        }
        cursor = pairs.after_group(cursor);
    }
    None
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
