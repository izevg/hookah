use super::{Delimiters, Token, is};
use std::ops::ControlFlow::{self, Break, Continue};

pub(super) fn scope_item_start(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    open: usize,
) -> Option<usize> {
    let mut start = scope_keyword(tokens, pairs, open)?;
    while let Some(prior) = start.checked_sub(1) {
        let Some(next) = item_modifier(tokens, pairs, prior) else {
            break;
        };
        debug_assert!(next < start);
        start = next;
    }
    Some(start)
}

fn item_modifier(tokens: &[Token<'_>], pairs: &Delimiters, prior: usize) -> Option<usize> {
    let token = &tokens[prior];
    if token.literal() {
        return prior
            .checked_sub(1)
            .filter(|&head| is(tokens, head, "extern"));
    }
    match token.text {
        "pub" | "unsafe" | "async" | "const" | "extern" | "default" | "auto" => Some(prior),
        ")" | "]" => {
            let head = pairs.partner(prior)?.checked_sub(1)?;
            let prefix = if token.is(")") { "pub" } else { "#" };
            is(tokens, head, prefix).then_some(head)
        }
        _ => None,
    }
}

fn scope_keyword(tokens: &[Token<'_>], pairs: &Delimiters, open: usize) -> Option<usize> {
    let mut at = open;
    let mut angles = 0_usize;
    let mut item = None;
    while let Some(prior) = at.checked_sub(1) {
        let token = &tokens[prior];
        if token.literal() {
            at = prior;
            continue;
        }

        if angles == 0 {
            match token.text {
                "mod" | "trait" => return Some(prior),
                "fn" if !is(tokens, prior + 1, "(") => return Some(prior),
                // These can also appear in a function signature.
                "impl" | "extern" => item = Some(prior),
                _ => {}
            }
        }
        let Continue(next) = previous_header_token(token, prior, pairs, &mut angles) else {
            break;
        };
        let next = next?;
        debug_assert!(next < at);
        at = next;
    }
    item
}

fn previous_header_token(
    token: &Token<'_>,
    prior: usize,
    pairs: &Delimiters,
    angles: &mut usize,
) -> ControlFlow<(), Option<usize>> {
    let next = match token.text {
        ")" | "]" => pairs.partner(prior),
        "}" if *angles > 0 => pairs.partner(prior),
        "{" | "}" | ";" => return Break(()),
        "=" | "=>" if *angles == 0 => return Break(()),
        ">" | ">>" | ">>>" => {
            *angles += token.text.len();
            Some(prior)
        }
        "<" => {
            *angles = angles.saturating_sub(1);
            Some(prior)
        }
        _ => Some(prior),
    };
    Continue(next)
}

pub(crate) fn after_item(tokens: &[Token<'_>], pairs: &Delimiters, start: usize) -> usize {
    let head = if is(tokens, start, "pub") && is(tokens, start + 1, "(") {
        pairs.after_group(start + 1)
    } else {
        start + usize::from(is(tokens, start, "pub"))
    };

    let mut item = ItemHeader {
        angles: 0,
        semicolon_item: is(tokens, head, "use"),
        declaration: false,
    };
    let mut at = start;
    while let Some(token) = tokens.get(at) {
        if !token.literal() {
            if let Some(end) = item.terminator(tokens, pairs, at) {
                return end;
            }
            item.observe(token.text);
        }
        let next = pairs.after_group(at);
        debug_assert!(next > at);
        at = next;
    }
    at
}

struct ItemHeader {
    angles: usize,
    semicolon_item: bool,
    declaration: bool,
}

impl ItemHeader {
    fn observe(&mut self, text: &str) {
        match text {
            "=" if self.angles == 0 => self.semicolon_item = true,
            "fn" | "mod" | "impl" | "trait" | "struct" | "enum" | "union" | "static" | "const"
            | "type" | "use" | "extern" | "let" | "macro_rules"
                if self.angles == 0 =>
            {
                self.declaration = true
            }
            "<" => self.angles += 1,
            ">" | ">>" | ">>>" => self.angles = self.angles.saturating_sub(text.len()),
            _ => {}
        }
    }

    fn terminator(&self, tokens: &[Token<'_>], pairs: &Delimiters, at: usize) -> Option<usize> {
        match tokens[at].text {
            "}" | ")" | "]" => Some(at),
            ";" => Some(at + 1),
            _ if self.angles != 0 || self.semicolon_item => None,
            "{" => {
                let end = pairs.after_group(at);
                Some(end + usize::from(is(tokens, end, ";") || is(tokens, end, ",")))
            }
            "," if !self.declaration => Some(at + 1),
            _ => None,
        }
    }
}
