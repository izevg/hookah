use super::{Delimiters, Token, is};

pub(in crate::structure::brace) fn decisions(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
) -> Vec<bool> {
    let mut decisions = vec![false; tokens.len()];
    let mut questions = Ternaries::default();
    let mut label_end = None;
    for (at, token) in tokens.iter().enumerate() {
        if token.literal() {
            continue;
        }
        match token.spelling() {
            "switch" if is(tokens, at + 1, "{") => arms(tokens, pairs, at + 1, &mut decisions),
            "case" => label_end = mark_guard(tokens, pairs, at, &mut decisions),
            ":" if label_end == Some(at) => questions.clear_group(),
            "catch" => mark_filter(tokens, pairs, at + 1, &mut decisions),
            _ => questions.track(at, token.spelling(), &mut decisions),
        }
    }
    decisions
}

/// Match colons within the same group to exclude nullable types and conditional access.
#[derive(Default)]
struct Ternaries {
    questions: Vec<usize>,
    groups: Vec<usize>,
    base: usize,
}

impl Ternaries {
    fn clear_group(&mut self) {
        self.questions.truncate(self.base);
    }

    fn track(&mut self, at: usize, text: &str, decisions: &mut [bool]) {
        match text {
            "{" | "${" | "(" | "[" => {
                self.groups.push(self.base);
                self.base = self.questions.len();
            }
            "}" | ")" | "]" => {
                self.clear_group();
                self.base = self.groups.pop().unwrap_or(0);
            }
            "," | ";" | "=>" => self.clear_group(),
            "?" => self.questions.push(at),
            ":" => {
                if let Some(&question) = self.questions[self.base..].last() {
                    decisions[question] = true;
                    self.questions.pop();
                }
            }
            _ => {}
        }
    }
}

fn mark_filter(tokens: &[Token<'_>], pairs: &Delimiters, at: usize, decisions: &mut [bool]) {
    let head = catch_head(tokens, pairs, at);
    if is(tokens, head, "when") {
        decisions[head] = true;
    }
}

pub(in crate::structure::brace) fn catch_head(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    at: usize,
) -> usize {
    if is(tokens, at, "(") {
        pairs.after_group(at)
    } else {
        at
    }
}

fn arms(tokens: &[Token<'_>], pairs: &Delimiters, open: usize, decisions: &mut [bool]) {
    let Some(end) = pairs.partner(open) else {
        return;
    };
    let mut pattern = true;
    let mut at = open + 1;
    while let Some(token) = tokens[..end].get(at) {
        match token.text {
            "=>" if pattern => {
                decisions[at] = true;
                pattern = false;
            }
            "when" if pattern => decisions[at] = true,
            "," => pattern = true,
            _ => {}
        }
        at = pairs.after_group(at);
    }
}

/// The label colon terminates the pattern and its guard. A nullable type or
/// conditional element access in either part cannot use it as a ternary colon.
fn mark_guard(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    mut at: usize,
    decisions: &mut [bool],
) -> Option<usize> {
    while let Some(token) = tokens.get(at) {
        match token.text {
            ":" => return Some(at),
            ";" | "}" => break,
            "when" => decisions[at] = true,
            _ => {}
        }
        at = pairs.after_group(at);
    }
    None
}
