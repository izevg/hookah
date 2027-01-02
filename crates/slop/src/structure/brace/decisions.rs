//! Control-flow body discovery, handler context, unbraced continuations, and decision detection
//! for brace-delimited languages.

use std::borrow::Cow;

use super::super::{Delimiters, Language, Token, is};
use super::cpp::cpp_consteval_body;
use super::functions::word;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Control {
    Conditional,
    Else,
    Loop,
    Do,
    Match,
    Try,
    Catch,
    Finally,
}

pub(super) fn control(text: &str, language: Language) -> Option<Control> {
    if language == Language::Swift {
        return super::swift::control(text);
    }
    match (text, language) {
        ("if", _) | ("elseif", Language::Php) => Some(Control::Conditional),
        ("else", _) => Some(Control::Else),
        ("while" | "for" | "loop", _) | ("foreach", Language::Php | Language::CSharp) => {
            Some(Control::Loop)
        }
        ("match", Language::Rust | Language::Php) => Some(Control::Match),
        ("try", _) => Some(Control::Try),
        (_, Language::Rust) => None,
        _ => statement_control(text),
    }
}

fn statement_control(text: &str) -> Option<Control> {
    match text {
        "do" => Some(Control::Do),
        "switch" => Some(Control::Match),
        "catch" => Some(Control::Catch),
        "finally" => Some(Control::Finally),
        _ => None,
    }
}

pub(super) fn handler_context(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    brace_controls: &[Option<Control>],
    index: usize,
) -> bool {
    index.checked_sub(1).is_some_and(|close| {
        is(tokens, close, "}")
            && pairs.partner(close).is_some_and(|open| {
                matches!(brace_controls[open], Some(Control::Try | Control::Catch))
            })
    })
}

pub(super) fn control_body(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    index: usize,
    kind: Control,
    language: Language,
) -> Option<(usize, usize)> {
    let next = index + 1;
    if language == Language::Cpp
        && kind == Control::Conditional
        && let Some(consteval_span) = cpp_consteval_body(tokens, pairs, next)
    {
        return Some(consteval_span);
    }
    let body = control_body_start(tokens, pairs, next, kind, language)?;
    if is(tokens, body, "{") {
        return Some((body, pairs.partner(body)?));
    }
    if matches!(
        kind,
        Control::Match | Control::Try | Control::Catch | Control::Finally
    ) {
        return None;
    }
    unbraced_body_end(tokens, pairs, body, language)
}

fn control_body_start(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    next: usize,
    kind: Control,
    language: Language,
) -> Option<usize> {
    match (language, kind) {
        (_, Control::Else)
            if tokens
                .get(next)
                .is_some_and(|token| keyword_eq(token, "if", language)) =>
        {
            None
        }
        (_, Control::Else | Control::Do) => Some(next),
        (Language::Swift, _)
        | (Language::Rust, Control::Conditional | Control::Loop | Control::Match) => {
            brace_body_start(tokens, pairs, next)
        }
        (Language::CSharp, Control::Match) if is(tokens, next, "{") => Some(next),
        (Language::CSharp, Control::Catch) => csharp_catch_body(tokens, pairs, next),
        (_, Control::Conditional | Control::Loop | Control::Match) => {
            paren_control_body_start(tokens, pairs, next, kind, language)
        }
        (_, Control::Try | Control::Catch | Control::Finally) => {
            handler_body_start(tokens, pairs, next, kind)
        }
    }
}

fn csharp_catch_body(tokens: &[Token<'_>], pairs: &Delimiters, next: usize) -> Option<usize> {
    let head = super::csharp::catch_head(tokens, pairs, next);
    if is(tokens, head, "when") {
        super::csharp::after_parens(tokens, pairs, head + 1)
    } else {
        Some(head)
    }
}

fn handler_body_start(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    next: usize,
    kind: Control,
) -> Option<usize> {
    if matches!(kind, Control::Try | Control::Catch) && is(tokens, next, "(") {
        Some(pairs.partner(next)? + 1)
    } else {
        Some(next)
    }
}

fn brace_body_start(tokens: &[Token<'_>], pairs: &Delimiters, mut body: usize) -> Option<usize> {
    while tokens
        .get(body)
        .is_some_and(|token| token.literal() || !matches!(token.text, "{" | "}" | ";"))
    {
        let next = pairs.after_group(body);
        debug_assert!(next > body);
        body = next;
    }
    is(tokens, body, "{").then_some(body)
}

fn paren_control_body_start(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    next: usize,
    kind: Control,
    language: Language,
) -> Option<usize> {
    let skip_modifier = is(tokens, next, "await")
        || (language == Language::Cpp
            && kind == Control::Conditional
            && is(tokens, next, "constexpr"));
    let head = next + usize::from(skip_modifier);
    is(tokens, head, "(")
        .then(|| pairs.partner(head).map(|close| close + 1))
        .flatten()
}

pub(super) fn unbraced_body_end(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    body: usize,
    language: Language,
) -> Option<(usize, usize)> {
    let mut end = body;
    while let Some(token) = tokens.get(end) {
        if token.is(";") {
            return Some((body, end));
        }
        if token.is("}")
            || (!matches!(language, Language::Php | Language::CSharp)
                && end > body
                && token.line > tokens[end - 1].end_line
                && !unbraced_line_continues(tokens, pairs, end, language))
        {
            return Some((body, end - 1));
        }
        if is(tokens, end, "{") {
            return Some((body, pairs.partner(end)?));
        }
        let next = pairs.after_group(end);
        debug_assert!(next > end);
        end = next;
    }
    None
}

pub(super) fn unbraced_line_continues(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    end: usize,
    language: Language,
) -> bool {
    let close = end - 1;
    let prev = &tokens[close];
    if language == Language::Java || continues_after_close(tokens, pairs, close, language) {
        return true;
    }
    let after_member_access = is_member_property(tokens, close, language);
    if is_restricted_break(prev, after_member_access) {
        return false;
    }
    let next = &tokens[end];
    (!prev.literal()
        && (is_infix_continuation(prev.spelling()) || is_prefix_continuation(prev.spelling())))
        || (!next.literal() && is_infix_continuation(next.spelling()))
        || postfix_line_continues(prev, next, after_member_access, language)
}

pub(super) fn is_member_property(tokens: &[Token<'_>], index: usize, language: Language) -> bool {
    index.checked_sub(1).is_some_and(|prior| {
        member_access(tokens[prior].spelling(), language)
            || (language == Language::Node
                && tokens[prior].is("#")
                && prior
                    .checked_sub(1)
                    .is_some_and(|before| member_access(tokens[before].spelling(), language)))
    })
}

fn postfix_line_continues(
    prev: &Token<'_>,
    next: &Token<'_>,
    after_member_access: bool,
    language: Language,
) -> bool {
    let callee = prev.ident()
        || prev.literal()
        || (after_member_access && word(prev))
        || matches!(prev.spelling(), ")" | "]" | "this" | "super");
    let opener = (!next.literal() && matches!(next.spelling(), "(" | "["))
        || (language == Language::Node && next.literal() && next.text.starts_with('`'));
    callee && opener
}

fn is_restricted_break(prev: &Token<'_>, after_member_access: bool) -> bool {
    !prev.literal()
        && !after_member_access
        && matches!(prev.spelling(), "return" | "throw" | "break" | "continue")
}

pub(super) fn continues_after_close(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    close: usize,
    language: Language,
) -> bool {
    let Some(open) = pairs.partner(close) else {
        return false;
    };
    if is(tokens, close, "}") && is(tokens, open, "${") {
        return true;
    }
    is(tokens, close, ")")
        && open.checked_sub(1).is_some_and(|kw| {
            matches!(
                keyword(tokens[kw].spelling(), language).as_ref(),
                "if" | "for" | "while" | "elseif" | "foreach"
            )
        })
}

fn is_prefix_continuation(text: &str) -> bool {
    const OPS: &[&str] = &[
        "=>", "!", "~", "typeof", "void", "delete", "await", "new", "of",
    ];
    OPS.contains(&text)
}

const INFIX_CONTINUATIONS: &str = concat!(
    "&& || ?? &&= ||= ??= ? : , . ?. = += -= *= /= %= **= &= |= ^= <<= >>= >>>= ",
    "== != === !== < <= > >= + - * / % ** & | ^ << >> >>> in instanceof as satisfies"
);

fn is_infix_continuation(text: &str) -> bool {
    INFIX_CONTINUATIONS.split(' ').any(|op| op == text)
}

pub(super) fn keyword(text: &str, language: Language) -> Cow<'_, str> {
    if language == Language::Php && text.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(text.to_ascii_lowercase())
    } else {
        Cow::Borrowed(text)
    }
}

pub(super) fn keyword_eq(token: &Token<'_>, word: &str, language: Language) -> bool {
    let text = token.spelling();
    !token.literal()
        && (text == word || (language == Language::Php && text.eq_ignore_ascii_case(word)))
}

pub(super) fn member_access(text: &str, language: Language) -> bool {
    match language {
        Language::Php => matches!(text, "->" | "?->" | "::" | "\\"),
        Language::Cpp => matches!(text, "." | "->" | "->*" | ".*" | "::"),
        _ => matches!(text, "." | "?." | "::"),
    }
}

pub(super) fn decision(
    tokens: &[Token<'_>],
    at: usize,
    text: &str,
    language: Language,
    arm: bool,
) -> bool {
    let previous = at.checked_sub(1).map(|prior| &tokens[prior]);
    if previous.is_some_and(|token| member_access(token.spelling(), language)) && text != "?" {
        return false;
    }
    match language {
        Language::Rust => rust_decision(text, arm, previous),
        Language::Cpp => matches!(
            text,
            "if" | "for" | "while" | "do" | "case" | "catch" | "&&" | "||" | "and" | "or" | "?"
        ),
        Language::Swift => super::swift::decision(&tokens[..at], &tokens[at]),
        Language::CSharp => csharp_decision(&tokens[..at], text, arm),
        Language::Php => php_decision(text, arm, previous),
        // A do-while loop contributes one decision, at its 'do' token.
        Language::Node | Language::Java => node_java_decision(tokens, at, text, language),
        _ => false,
    }
}

fn rust_decision(text: &str, arm: bool, previous: Option<&Token<'_>>) -> bool {
    // Rust's try operator propagates errors and is excluded from CC.
    matches!(text, "if" | "for" | "while" | "loop" | "&&" | "||")
        || (arm && previous.is_some_and(|token| !token.is("_")))
}

fn csharp_decision(before: &[Token<'_>], text: &str, marked: bool) -> bool {
    match text {
        // Only a standalone discard is unconditional. A typed discard still tests the type.
        "=>" => {
            marked
                && !matches!(before, [.., boundary, name]
            if name.is("_") && matches!(boundary.text, "{" | ","))
        }
        "when" | "?" => marked,
        "if" | "for" | "foreach" | "while" | "do" | "case" | "catch" | "&&" | "||" | "??"
        | "??=" => true,
        _ => false,
    }
}

fn php_decision(text: &str, arm: bool, previous: Option<&Token<'_>>) -> bool {
    arm || matches!(
        text,
        "if" | "elseif"
            | "for"
            | "foreach"
            | "while"
            | "do"
            | "case"
            | "catch"
            | "&&"
            | "||"
            | "and"
            | "or"
            | "??"
            | "??="
    ) || (text == "?"
        && previous.is_some_and(|token| {
            token.literal() || token.ident() || matches!(token.text, ")" | "]" | "}")
        }))
}

fn node_java_decision(tokens: &[Token<'_>], at: usize, text: &str, language: Language) -> bool {
    let is_decision_tok = matches!(
        text,
        "if" | "for"
            | "while"
            | "do"
            | "case"
            | "catch"
            | "&&"
            | "||"
            | "??"
            | "&&="
            | "||="
            | "??="
            | "?"
            | "?."
    );
    if !is_decision_tok {
        return false;
    }
    if text != "?" {
        return true;
    }
    let next = tokens.get(at + 1);
    match language {
        Language::Java => {
            !next.is_some_and(|t| matches!(t.text, "extends" | "super" | ">" | ">>" | ">>>"))
        }
        Language::Node => !next.is_some_and(|t| matches!(t.text, ":" | ")" | "," | ";")),
        _ => true,
    }
}

pub(super) fn empty_err_arm(tokens: &[Token<'_>], pairs: &Delimiters, arrow: usize) -> bool {
    let Some(close) = arrow.checked_sub(1).filter(|&close| is(tokens, close, ")")) else {
        return false;
    };
    let Some(open) = pairs.partner(close).filter(|&open| open >= 1) else {
        return false;
    };
    let pattern = is(tokens, open - 1, "Err")
        && (open == 1 || matches!(tokens[open - 2].text, "{" | "," | "::"));
    let body = (is(tokens, arrow + 1, "{") && is(tokens, arrow + 2, "}"))
        || (is(tokens, arrow + 1, "(")
            && is(tokens, arrow + 2, ")")
            && tokens
                .get(arrow + 3)
                .is_some_and(|t| matches!(t.text, "," | "}")));
    pattern && body
}
