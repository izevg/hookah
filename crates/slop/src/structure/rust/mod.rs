//! Rust test items are stripped from the production token stream before analysis.

mod items;

use std::ops::Range;

use super::{Delimiters, Lexed, Token, is};
pub(crate) use items::after_item;
use items::scope_item_start;

/// Leaves source coordinates intact and returns the token offsets where a removed
/// item separates two retained runs.
pub(crate) fn exclude_test_code(lexed: &mut Lexed<'_>) -> Vec<usize> {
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

fn end_address(text: &str) -> usize {
    text.as_bytes().as_ptr_range().end.addr()
}

fn including_comments(lexed: &Lexed<'_>, range: &Range<usize>) -> Range<usize> {
    let first = &lexed.tokens[range.start];
    let last = &lexed.tokens[range.end - 1];
    let mut start = address(first.text);
    let mut end = end_address(last.text);
    let mut line = first.line;
    let prior_token_end = range
        .start
        .checked_sub(1)
        .map(|index| lexed.tokens[index].text)
        .map_or(0, end_address);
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
        if at >= next_token_start || comment.line != last.end_line {
            break;
        }
        end = end_address(comment.text);
    }
    start..end
}

/// None denotes a crate gated entirely on tests.
fn test_item_ranges(tokens: &[Token<'_>]) -> Option<Vec<Range<usize>>> {
    let pairs = Delimiters::new(tokens);
    let mut ranges = Vec::new();
    let mut braces = Vec::new();
    let mut resume = 0;
    for (at, token) in tokens.iter().enumerate() {
        if at < resume {
            continue;
        }
        if let Some(attr) = attribute(tokens, &pairs, at) {
            let first = at;
            let inner = attr.inner;
            let (mut at, test_only) = attr.sequence(tokens, &pairs);
            if !test_only {
                resume = at;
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
            debug_assert!(at > first);
            resume = at;
            continue;
        }
        if token.is("{") {
            braces.push(at);
        } else if token.is("}") {
            braces.pop();
        }
    }
    Some(merge_ranges(ranges))
}

fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(prior) = merged.last_mut().filter(|prior| range.start <= prior.end) {
            prior.end = prior.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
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
    fn sequence(mut self, tokens: &[Token<'_>], pairs: &Delimiters) -> (usize, bool) {
        let mut test_only = false;
        loop {
            test_only |= self.test_only(pairs, tokens);
            let Some(next) =
                attribute(tokens, pairs, self.end).filter(|next| next.inner == self.inner)
            else {
                return (self.end, test_only);
            };
            debug_assert!(next.end > self.end);
            self = next;
        }
    }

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

    let op @ ("all" | "any" | "not") = head.spelling() else {
        return Value::Unknown;
    };
    evaluate_children(tokens, pairs, range.start + 2..range.end - 1, depth + 1, op)
}

fn evaluate_children(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    children: Range<usize>,
    depth: usize,
    op: &str,
) -> Value {
    let mut at = children.start;
    let end = children.end;
    let mut value = match op {
        "all" => Value::True,
        "any" => Value::False,
        _ => Value::Unknown,
    };
    while at < end {
        let start = at;
        let stop = predicate_end(tokens, pairs, start, end);
        let child = predicate_value(tokens, pairs, start..stop, depth);
        at = stop + usize::from(stop < end);
        debug_assert!(at > start && at <= end);
        match (op, child) {
            ("not", _) => return negate(child, at == end),
            ("all", Value::False) | ("any", Value::True) => return child,
            (_, Value::Unknown) => value = Value::Unknown,
            _ => {}
        }
    }
    value
}

fn negate(child: Value, only_child: bool) -> Value {
    match (child, only_child) {
        (Value::True, true) => Value::False,
        (Value::False, true) => Value::True,
        _ => Value::Unknown,
    }
}

fn predicate_end(tokens: &[Token<'_>], pairs: &Delimiters, mut at: usize, end: usize) -> usize {
    while at < end && !tokens[at].is(",") {
        let next = pairs.after_group(at);
        debug_assert!(next > at && next <= end);
        at = next;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::{Language, lex};

    #[test]
    fn overlapping_and_adjacent_test_ranges_merge_without_absorbing_code_gaps() {
        let ranges = vec![12..14, 3..6, 5..8, 8..11, 4..5, 12..13];

        let merged = merge_ranges(ranges);

        assert_eq!(merged, [3..11, 12..14]);
    }

    #[test]
    fn cfg_predicates_prove_test_only_using_three_valued_logic() {
        for (source, expected) in [
            ("", Value::Unknown),
            ("test", Value::False),
            ("test = \"yes\"", Value::Unknown),
            ("unix", Value::Unknown),
            ("all()", Value::True),
            ("all(not(test), not(test))", Value::True),
            ("any(test, test)", Value::False),
            ("not(all(test, unix),)", Value::True),
            ("not(all(test, unix), test)", Value::Unknown),
            ("all(,not(test))", Value::Unknown),
            ("any()", Value::False),
            ("not()", Value::Unknown),
            ("not(test)", Value::True),
            ("not(test,)", Value::True),
            ("not(test, test)", Value::Unknown),
            ("not(unix)", Value::Unknown),
            ("not(not(test))", Value::False),
            ("other(test)", Value::Unknown),
            (r#""all"(test)"#, Value::Unknown),
            (r#"r"any"(test)"#, Value::Unknown),
            ("true(test)", Value::Unknown),
            ("all(unix, test)", Value::False),
            ("all(test, unix)", Value::False),
            ("all(unix, not(test))", Value::Unknown),
            ("any(unix, test)", Value::Unknown),
            ("any(unix, not(test))", Value::True),
            ("any(all(test, unix), test)", Value::False),
            ("all(any(not(test), unix), not(test),)", Value::True),
            (
                "all(feature = \"api\", platform(target, env), test)",
                Value::False,
            ),
            ("all(test) extra", Value::Unknown),
            ("all(test, unix) extra", Value::Unknown),
        ] {
            let lexed = lex(source, Language::Rust);
            let pairs = Delimiters::new(&lexed.tokens);
            let actual = predicate_value(&lexed.tokens, &pairs, 0..lexed.tokens.len(), 0);
            assert!(actual == expected, "{source} gave a different cfg value");
        }
    }

    #[test]
    fn cfg_predicates_limit_depth_but_still_evaluate_atomic_test() {
        for (wrappers, expected) in [(64, Value::False), (65, Value::Unknown)] {
            let source = format!("{}test{}", "all(".repeat(wrappers), ")".repeat(wrappers));
            let lexed = lex(&source, Language::Rust);
            let pairs = Delimiters::new(&lexed.tokens);
            let actual = predicate_value(&lexed.tokens, &pairs, 0..lexed.tokens.len(), 0);
            assert!(actual == expected, "{wrappers} nested predicates");
        }
    }

    #[test]
    fn rust_test_code_preserves_production_tokens_comments_and_cut_offsets() {
        let source = concat!(
            "//! Crate description.\n",
            "// Explains the leading fixture.\n",
            "#[test]\n",
            "fn leading() {}// leading fixture\n",
            "fn before() {} // keep trailing production comment\n",
            "\n",
            "// Keep detached explanation.\n",
            "\n",
            "// First fixture explanation.\n",
            "/// Second fixture explanation.\n",
            "#[allow(dead_code)]\n",
            "#[cfg(all(unix, not(not(test))))]\n",
            "fn fixture() {} /* first trailing */ /* second trailing */\n",
            "#[cfg(test)] fn adjacent() {}\n",
            "// Keep documentation for middle.\n",
            "fn middle() {}\n",
            "/* Keep this comment before the test item. */\n",
            "/*! Inner documentation remains. */\n",
            "#[cfg(test)] fn last() {} fn after() {} // keep this too\n",
            "#[test] fn trailing() {}\n",
        );
        let mut lexed = lex(source, Language::Rust);

        let cuts = exclude_test_code(&mut lexed);

        assert_eq!(cuts, [6, 12]);
        assert_eq!(
            lexed
                .tokens
                .iter()
                .filter(|token| token.ident())
                .map(|token| token.text)
                .collect::<Vec<_>>(),
            ["before", "middle", "after"],
        );
        assert_eq!(
            lexed
                .comments
                .iter()
                .map(|comment| comment.line)
                .collect::<Vec<_>>(),
            [1, 5, 7, 15, 17, 18, 19],
        );
        assert_eq!(lexed.sloc(), 3);
    }

    #[test]
    fn rust_test_attributes_gate_items_and_scopes_only_when_provably_false() {
        let source = concat!(
            "#[cfg(any(test, not(test)))] fn either() {}\n",
            "#[cfg(any(test, unix))] fn platform() {}\n",
            "#[cfg(any())] fn unrelated() {}\n",
            "#[cfg(all(test), unix)] fn malformed() {}\n",
            "#[cfg[test]] fn brackets() {}\n",
            "#[cfg(all(test)) extra] fn unmatched() {}\n",
            "#[test(extra)] fn custom() {}\n",
            "#[cfg(any(test, all(test, unix)))] fn fixture() {}\n",
            "#[allow(dead_code)] pub(crate) unsafe extern \"C\" fn native() { #![cfg(test)] }\n",
            "pub trait Hidden<T> { #![cfg(test)] fn fixture(); }\n",
            "unsafe impl Hidden<Vec<u8>> for Thing { #![cfg(test)] fn fixture() {} }\n",
            "extern \"C\" { #![cfg(test)] fn fixture(); }\n",
            "fn retained() { let _ = { #![cfg(test)] drop(0); }; }\n",
            "fn test_literal() { \"test\"; }\n",
        );
        let mut lexed = lex(source, Language::Rust);

        let cuts = exclude_test_code(&mut lexed);

        let tokens = lexed
            .tokens
            .iter()
            .map(|token| token.text)
            .collect::<Vec<_>>();
        for name in [
            "either",
            "platform",
            "unrelated",
            "malformed",
            "brackets",
            "unmatched",
            "custom",
            "retained",
            "test_literal",
        ] {
            assert!(tokens.contains(&name), "{name} was removed");
        }
        for removed in [
            "fixture",
            "dead_code",
            "native",
            "Hidden",
            "Thing",
            "extern",
            "drop",
        ] {
            assert!(!tokens.contains(&removed), "{removed} was retained");
        }
        assert_eq!(cuts.len(), 2);
    }

    #[test]
    fn crate_test_cfg_clears_tokens_comments_and_line_counts() {
        let mut lexed = lex(
            "//! crate documentation\n#![cfg(all(not(any()), test))]\nfn fixture() {}\n",
            Language::Rust,
        );

        assert!(exclude_test_code(&mut lexed).is_empty());
        assert!(lexed.tokens.is_empty());
        assert!(lexed.comments.is_empty());
        assert_eq!(lexed.sloc(), 0);
    }

    #[test]
    fn attributed_items_keep_the_next_token_after_their_rust_terminator() {
        for (source, next) in [
            ("pub(crate) use crate::{one, two}; next", "next"),
            ("pub use crate::{one, two}; next", "next"),
            ("pub(crate) use crate::{Item} pending; next", "next"),
            ("pub use crate::{Item} pending; next", "next"),
            ("use (crate::{Item}) pending; next", "next"),
            ("static X: usize = { 1 } pending; next", "next"),
            ("fn check<T: Iterator<Item = U>>() {} next", "next"),
            ("field: Type<fn()>, next", "next"),
            ("const DATA: [i32; 2] = { [1, 2] }; next", "next"),
            (
                "fn f<T>() where T: Trait<A, Vec<B>>, T: Copy {} next",
                "next",
            ),
            ("fn f<T: Trait<{1}>>() {} next", "next"),
            ("fn f() {}; next", "next"),
            ("Choice { value: 0 }, next", "next"),
            ("Choice(i32), next", "next"),
            ("field: Type<X, Y>, next", "next"),
            ("#[test] }", "}"),
            ("field: Type<X, Y> }", "}"),
            ("field: Type<X, Y> )", ")"),
            ("field: Type<X, Y> ]", "]"),
            ("field: Type<X, Y>", ""),
        ] {
            let lexed = lex(source, Language::Rust);
            let pairs = Delimiters::new(&lexed.tokens);
            let after = after_item(&lexed.tokens, &pairs, 0);
            assert_eq!(
                lexed.tokens.get(after).map_or("", |token| token.text),
                next,
                "{source}"
            );
        }
    }

    #[test]
    fn inner_test_attributes_remove_the_entire_qualified_item() {
        for item in [
            "pub mod fixtures { #![cfg(test)] }",
            "fn with_array(values: [usize; 3]) { #![cfg(test)] }",
            "impl Fixture<r#trait> for Target { #![cfg(test)] }",
            "impl Fixture<trait> for Target { #![cfg(test)] }",
            "pub(in crate::parent) unsafe mod fixtures { #![cfg(test)] }",
            "#[inline] pub(crate) default unsafe extern \"system\" fn bridge() { #![cfg(test)] }",
            "pub(in crate::tests) trait Example<T: Bound<Vec<u8>>> { #![cfg(test)] }",
            "pub const unsafe extern \"C\" fn fixture() { #![cfg(test)] }",
            "pub async fn fixture() -> fn() { #![cfg(test)] panic!() }",
            "pub auto trait Fixture { #![cfg(test)] }",
            "impl Trait<{ 1 }, Vec<Vec<u32>>, Value = usize> for Fixture { #![cfg(test)] }",
            "#[allow(dead_code)] extern \"C\" { #![cfg(test)] }",
            "impl Trait<fn() -> usize> for Fixture { #![cfg(test)] }",
        ] {
            let source = format!("fn before() {{}}\n{item}\nfn after() {{}}");
            let mut lexed = lex(&source, Language::Rust);

            let cuts = exclude_test_code(&mut lexed);

            assert_eq!(cuts, [6], "{item}");
            assert_eq!(
                lexed
                    .tokens
                    .iter()
                    .map(|token| token.text)
                    .collect::<Vec<_>>(),
                [
                    "fn", "before", "(", ")", "{", "}", "fn", "after", "(", ")", "{", "}"
                ],
                "{item}",
            );
        }
    }

    #[test]
    fn inner_test_attributes_preserve_an_expression_block_and_tolerate_unclosed_scopes() {
        let source = concat!(
            "fn first() { let replacement = { #![cfg(test)] drop(0); }; }\n",
            "fn retained() {}\n",
            "mod fixture { #![cfg(test)] fn incomplete() {\n",
        );
        let mut lexed = lex(source, Language::Rust);

        let cuts = exclude_test_code(&mut lexed);

        assert_eq!(cuts, [9]);
        assert_eq!(
            lexed
                .tokens
                .iter()
                .map(|token| token.text)
                .collect::<Vec<_>>(),
            [
                "fn",
                "first",
                "(",
                ")",
                "{",
                "let",
                "replacement",
                "=",
                "{",
                "}",
                ";",
                "}",
                "fn",
                "retained",
                "(",
                ")",
                "{",
                "}"
            ],
        );
    }

    #[test]
    fn attributes_do_not_absorb_an_adjacent_attribute_of_the_other_style() {
        let source = "#![allow(test)] #[test] fn fixture() {} fn production() {}";
        let mut lexed = lex(source, Language::Rust);

        let cuts = exclude_test_code(&mut lexed);

        assert_eq!(cuts, [8]);
        assert_eq!(
            lexed
                .tokens
                .iter()
                .map(|token| token.text)
                .collect::<Vec<_>>(),
            [
                "#",
                "!",
                "[",
                "allow",
                "(",
                "test",
                ")",
                "]",
                "fn",
                "production",
                "(",
                ")",
                "{",
                "}"
            ],
        );
    }

    #[test]
    fn rust_comment_ownership_stops_at_retained_tokens_and_blank_lines() {
        let source = concat!(
            "/* before the kept code */ fn keep() {}\n",
            "#[test]\n",
            "fn fixture() {}\n",
            "\n",
            "/* fixture comment with the next line at the end\n",
            " */\n",
            "#[cfg(test)] fn another() {}\n",
            "// comments after fixtures belong to the following item\n",
            "fn after() {}\n",
        );
        let mut lexed = lex(source, Language::Rust);

        let cuts = exclude_test_code(&mut lexed);

        assert_eq!(cuts, [6]);
        assert_eq!(
            lexed
                .comments
                .iter()
                .map(|comment| comment.line)
                .collect::<Vec<_>>(),
            [1, 8]
        );
    }

    #[test]
    fn rust_scope_headers_stop_at_assignments_and_comparisons() {
        for source in [
            "mod partial = {",
            "mod partial => {",
            "if left < right {",
            "if ready::<r#extern>() {",
            "if ready::<extern \"C\" fn()>() {",
        ] {
            let lexed = lex(source, Language::Rust);
            let pairs = Delimiters::new(&lexed.tokens);

            assert_eq!(
                scope_item_start(&lexed.tokens, &pairs, lexed.tokens.len() - 1),
                None,
                "{source}",
            );
        }
    }

    #[test]
    fn visibility_group_is_skipped_when_an_item_starts_after_attributes() {
        let lexed = lex(
            "#[test] pub(crate) use crate::{Item} pending; next",
            Language::Rust,
        );
        let pairs = Delimiters::new(&lexed.tokens);
        let Some(start) = lexed.tokens.iter().position(|token| token.is("pub")) else {
            panic!("Expected the visibility qualifier");
        };
        let after = after_item(&lexed.tokens, &pairs, start);

        assert_eq!(lexed.tokens[after].text, "next");
    }

    #[test]
    fn a_test_attribute_without_an_item_stops_at_the_scope_boundary() {
        for (source, expected, cuts) in [
            (
                "fn kept() {} #[test]",
                &["fn", "kept", "(", ")", "{", "}"][..],
                &[][..],
            ),
            (
                "mod kept { #[test] }",
                &["mod", "kept", "{", "}"][..],
                &[3][..],
            ),
        ] {
            let mut lexed = lex(source, Language::Rust);

            assert_eq!(exclude_test_code(&mut lexed), cuts, "{source}");
            assert_eq!(
                lexed
                    .tokens
                    .iter()
                    .map(|token| token.text)
                    .collect::<Vec<_>>(),
                expected,
                "{source}",
            );
        }
    }
}
