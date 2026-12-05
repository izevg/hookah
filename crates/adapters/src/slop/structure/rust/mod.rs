//! Rust test items are stripped from the production token stream before analysis.

use std::ops::Range;

use super::{Delimiters, Lexed, Token, is};

/// Leaves source coordinates intact and returns the token offsets where a removed
/// item separates two retained runs.
pub(in crate::slop) fn exclude_test_code(lexed: &mut Lexed<'_>) -> Vec<usize> {
    if !lexed.tokens.iter().any(|token| token.is("test")) {
        return Vec::new();
    }
    let Some(ranges) = test_item_ranges(&lexed.tokens) else {
        lexed.tokens.clear();
        lexed.comments.clear();
        lexed.recount_lines();
        return Vec::new();
    };
    if ranges.is_empty() {
        return Vec::new();
    }

    let mut cuts = Vec::new();
    let mut removed = 0;
    let byte_spans: Vec<_> = ranges
        .iter()
        .map(|range| {
            if range.start > 0 && range.end < lexed.tokens.len() {
                cuts.push(range.start - removed);
            }
            removed += range.len();
            including_comments(lexed, range)
        })
        .collect();

    let mut index = 0;
    let mut remaining = ranges.iter().peekable();
    lexed.tokens.retain(|_| {
        while remaining.peek().is_some_and(|range| range.end <= index) {
            remaining.next();
        }
        let keep = remaining.peek().is_none_or(|range| index < range.start);
        index += 1;
        keep
    });
    let mut remaining = byte_spans.iter().peekable();
    lexed.comments.retain(|comment| {
        let at = address(comment.text);
        while remaining.peek().is_some_and(|span| span.end <= at) {
            remaining.next();
        }
        remaining.peek().is_none_or(|span| at < span.start)
    });
    lexed.recount_lines();
    cuts
}

fn address(text: &str) -> usize {
    text.as_ptr().addr()
}

fn including_comments(lexed: &Lexed<'_>, range: &Range<usize>) -> Range<usize> {
    let first = lexed.tokens[range.start];
    let last = lexed.tokens[range.end - 1];
    let mut start = address(first.text);
    let mut end = address(last.text) + last.text.len();
    let mut line = first.line;
    let prior_token_end = range
        .start
        .checked_sub(1)
        .map(|index| lexed.tokens[index].text)
        .map_or(0, |text| address(text) + text.len());
    let next_token_start = lexed
        .tokens
        .get(range.end)
        .map_or(usize::MAX, |token| address(token.text));
    let before = lexed
        .comments
        .partition_point(|comment| address(comment.text) < start);
    for comment in lexed.comments[..before].iter().rev() {
        let at = address(comment.text);
        if at < prior_token_end
            || comment.trailing
            || comment.end_line.saturating_add(1) < line
            || comment.text.starts_with("//!")
            || comment.text.starts_with("/*!")
        {
            break;
        }
        start = at;
        line = comment.line;
    }
    let after = lexed
        .comments
        .partition_point(|comment| address(comment.text) < end);
    for comment in &lexed.comments[after..] {
        let at = address(comment.text);
        if at >= next_token_start || comment.line != last.end_line || !comment.trailing {
            break;
        }
        end = at + comment.text.len();
    }
    start..end
}

/// None denotes a crate gated entirely on tests.
fn test_item_ranges(tokens: &[Token<'_>]) -> Option<Vec<Range<usize>>> {
    let pairs = Delimiters::new(tokens);
    let mut ranges = Vec::new();
    let mut braces = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        if let Some(mut attr) = attribute(tokens, &pairs, at) {
            let first = at;
            let inner = attr.inner;
            let mut test_only = false;
            loop {
                test_only |= attr.test_only(&pairs, tokens);
                at = attr.end;
                match attribute(tokens, &pairs, at).filter(|next| next.inner == inner) {
                    Some(next) => attr = next,
                    None => break,
                }
            }
            if !test_only {
                continue;
            }
            if !inner {
                at = after_item(tokens, &pairs, at);
                ranges.push(first..at);
            } else {
                let &open = braces.last()?;
                let end = pairs.partner(open).unwrap_or(tokens.len());
                if let Some(start) = scope_item_start(tokens, &pairs, open) {
                    braces.pop();
                    at = end.saturating_add(1).min(tokens.len());
                    ranges.push(start..at);
                } else {
                    ranges.push(open + 1..end);
                    at = end;
                }
            }
            continue;
        }
        if tokens[at].is("{") {
            braces.push(at);
        } else if tokens[at].is("}") {
            braces.pop();
        }
        at += 1;
    }
    ranges.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(prior) = merged.last_mut().filter(|prior| range.start <= prior.end) {
            prior.end = prior.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    Some(merged)
}

struct Attribute {
    inner: bool,
    body: Range<usize>,
    end: usize,
}

fn attribute(tokens: &[Token<'_>], pairs: &Delimiters, start: usize) -> Option<Attribute> {
    if !is(tokens, start, "#") {
        return None;
    }
    let inner = is(tokens, start + 1, "!");
    let open = start + 1 + usize::from(inner);
    if !is(tokens, open, "[") {
        return None;
    }
    let close = pairs.partner(open)?;
    Some(Attribute {
        inner,
        body: open + 1..close,
        end: close + 1,
    })
}

impl Attribute {
    fn test_only(&self, pairs: &Delimiters, tokens: &[Token<'_>]) -> bool {
        let start = self.body.start;
        let end = self.body.end;
        if !self.inner && end == start + 1 && is(tokens, start, "test") {
            return true;
        }
        if !is(tokens, start, "cfg")
            || !is(tokens, start + 1, "(")
            || pairs.partner(start + 1) != end.checked_sub(1)
        {
            return false;
        }
        let predicate = start + 2..end - 1;
        tokens[predicate.clone()]
            .iter()
            .any(|token| token.is("test"))
            && predicate_value(tokens, pairs, predicate, 0) == Value::False
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    False,
    Unknown,
    True,
}

// Evaluate with test=false and other cfg options unknown. Only a provably
// false predicate is test-only, independent of the current target or features.
fn predicate_value(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    range: Range<usize>,
    depth: usize,
) -> Value {
    let Some(head) = tokens.get(range.start).filter(|_| !range.is_empty()) else {
        return Value::Unknown;
    };
    if range.len() == 1 && head.is("test") {
        return Value::False;
    }
    if depth >= 64
        || !is(tokens, range.start + 1, "(")
        || pairs.partner(range.start + 1) != Some(range.end - 1)
    {
        return Value::Unknown;
    }

    let all = head.is("all");
    let any = head.is("any");
    let negate = head.is("not");
    if !(all || any || negate) {
        return Value::Unknown;
    }

    let mut at = range.start + 2;
    let end = range.end - 1;
    let mut value = if all { Value::True } else { Value::False };
    while at < end {
        let start = at;
        while at < end && !tokens[at].is(",") {
            at = pairs.after_group(at);
        }
        let child = predicate_value(tokens, pairs, start..at, depth + 1);
        at += usize::from(at < end);
        if negate {
            return match (child, at == end) {
                (Value::True, true) => Value::False,
                (Value::False, true) => Value::True,
                _ => Value::Unknown,
            };
        }
        if (all && child == Value::False) || (any && child == Value::True) {
            return child;
        }
        if child == Value::Unknown {
            value = Value::Unknown;
        }
    }
    if negate { Value::Unknown } else { value }
}

fn scope_item_start(tokens: &[Token<'_>], pairs: &Delimiters, open: usize) -> Option<usize> {
    let mut at = open;
    let mut angles = 0_usize;
    let mut item = None;
    while let Some(prior) = at.checked_sub(1) {
        let token = tokens[prior];
        if token.literal() {
            at = prior;
            continue;
        }
        at = match token.text {
            ")" | "]" => pairs.partner(prior)?,
            "}" if angles > 0 => pairs.partner(prior)?,
            "{" | "}" | ";" => break,
            "=" | "=>" if angles == 0 => break,
            ">" | ">>" | ">>>" => {
                angles += token.text.len();
                prior
            }
            "<" if angles > 0 => {
                angles -= 1;
                prior
            }
            "mod" | "trait" if angles == 0 => {
                item = Some(prior);
                break;
            }
            "fn" if angles == 0 && !is(tokens, prior + 1, "(") => {
                item = Some(prior);
                break;
            }
            "impl" | "extern" if angles == 0 => {
                // These can also appear in a function signature.
                item = Some(prior);
                prior
            }
            _ => prior,
        };
    }
    let mut start = item?;

    while let Some(prior) = start.checked_sub(1) {
        let token = tokens[prior];
        if token.literal() && prior > 0 && is(tokens, prior - 1, "extern") {
            start = prior - 1;
        } else if !token.literal()
            && matches!(
                token.text,
                "pub" | "unsafe" | "async" | "const" | "extern" | "default" | "auto"
            )
        {
            start = prior;
        } else if token.is(")")
            && let Some(open) = pairs.partner(prior)
            && open > 0
            && is(tokens, open - 1, "pub")
        {
            start = open - 1;
        } else if token.is("]")
            && let Some(open) = pairs.partner(prior)
            && open > 0
            && is(tokens, open - 1, "#")
        {
            start = open - 1;
        } else {
            break;
        }
    }
    Some(start)
}

fn after_item(tokens: &[Token<'_>], pairs: &Delimiters, start: usize) -> usize {
    let mut angles = 0_usize;
    let head = if is(tokens, start, "pub") && is(tokens, start + 1, "(") {
        pairs.after_group(start + 1)
    } else {
        start + usize::from(is(tokens, start, "pub"))
    };
    let mut semicolon_item = is(tokens, head, "use");
    let mut declaration = false;
    let mut at = start;
    while let Some(token) = tokens.get(at) {
        if !token.literal() {
            match token.text {
                "}" | ")" | "]" => return at,
                ";" => return at + 1,
                "=" if angles == 0 => semicolon_item = true,
                "fn" | "mod" | "impl" | "trait" | "struct" | "enum" | "union" | "static"
                | "const" | "type" | "use" | "extern" | "let" | "macro_rules"
                    if angles == 0 =>
                {
                    declaration = true
                }
                "<" if !semicolon_item => angles += 1,
                ">" | ">>" | ">>>" => angles = angles.saturating_sub(token.text.len()),
                "{" if angles == 0 && !semicolon_item => {
                    let end = pairs.after_group(at);
                    return end + usize::from(is(tokens, end, ";") || is(tokens, end, ","));
                }
                "," if angles == 0 && !semicolon_item && !declaration => return at + 1,
                _ => {}
            }
        }
        at = pairs.after_group(at);
    }
    at
}
