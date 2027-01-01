//! C++-specific header tail, `requires`-clause, function-try-block, `if consteval`, and
//! preprocessor conditional directive helpers.

mod directives;
mod expr;
mod literals;

pub(super) use directives::filter_cpp_directives;

use super::super::{Delimiters, Language, Token, angle_end, is};
use super::decisions::{Control, control_body};

#[derive(Clone, Copy, PartialEq, Eq)]
enum CppTail {
    Qualifiers,
    TrailingReturn,
    Requires,
    InitList,
}

pub(super) enum CppBodyOutcome {
    Found { body: usize, try_body: bool },
    Incomplete,
    NotFunction,
}

pub(super) fn cpp_body_after_params(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    mut at: usize,
) -> CppBodyOutcome {
    let mut state = CppTail::Qualifiers;
    let mut expect_requires_body = false;
    let mut saw_try = false;
    while let Some(token) = tokens.get(at) {
        if !token.literal() && token.spelling() == "{" {
            match cpp_brace_step(tokens, pairs, at, state, &mut expect_requires_body, saw_try) {
                BraceStep::Advance(next) => {
                    if next <= at {
                        return CppBodyOutcome::Incomplete;
                    }
                    at = next;
                    continue;
                }
                BraceStep::Finish(outcome) => return outcome,
            }
        }
        if expect_requires_body {
            let Some(close) = pairs.partner(at).filter(|_| token.is("(")) else {
                return CppBodyOutcome::Incomplete;
            };
            at = close.saturating_add(1);
            continue;
        }
        let Some(next) = cpp_tail_step(
            tokens,
            pairs,
            at,
            &mut state,
            &mut expect_requires_body,
            &mut saw_try,
        ) else {
            return CppBodyOutcome::NotFunction;
        };
        debug_assert!(next > at);
        at = next;
    }
    if expect_requires_body {
        CppBodyOutcome::Incomplete
    } else {
        CppBodyOutcome::NotFunction
    }
}

enum BraceStep {
    Advance(usize),
    Finish(CppBodyOutcome),
}

fn cpp_brace_step(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    at: usize,
    state: CppTail,
    expect_requires_body: &mut bool,
    saw_try: bool,
) -> BraceStep {
    if state == CppTail::Requires && *expect_requires_body {
        let Some(close) = pairs.partner(at) else {
            return BraceStep::Finish(CppBodyOutcome::Incomplete);
        };
        *expect_requires_body = false;
        return BraceStep::Advance(close + 1);
    }
    if state == CppTail::InitList {
        let Some(close) = pairs.partner(at) else {
            return BraceStep::Finish(CppBodyOutcome::Incomplete);
        };
        if is(tokens, close + 1, ",") {
            return BraceStep::Advance(close + 2);
        }
        if is(tokens, close + 1, "{") {
            return BraceStep::Finish(CppBodyOutcome::Found {
                body: close + 1,
                try_body: saw_try,
            });
        }
    }
    BraceStep::Finish(CppBodyOutcome::Found {
        body: at,
        try_body: saw_try,
    })
}

fn cpp_tail_step(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    at: usize,
    state: &mut CppTail,
    expect_requires_body: &mut bool,
    saw_try: &mut bool,
) -> Option<usize> {
    let token = &tokens[at];
    if token.literal() {
        return matches!(state, CppTail::InitList | CppTail::Requires).then_some(at + 1);
    }
    let text = token.spelling();
    if matches!(text, ";" | "}" | ")" | "]" | "=") {
        return None;
    }
    if let Some(next) = cpp_tail_transition(text, at, state, expect_requires_body, saw_try) {
        return Some(next);
    }
    cpp_tail_group_or_word(tokens, pairs, at, text, *state)
}

fn cpp_tail_transition(
    text: &str,
    at: usize,
    state: &mut CppTail,
    expect_requires_body: &mut bool,
    saw_try: &mut bool,
) -> Option<usize> {
    match text {
        ":" if *state != CppTail::TrailingReturn => *state = CppTail::InitList,
        "->" => *state = CppTail::TrailingReturn,
        "requires" => {
            if *state == CppTail::Requires {
                *expect_requires_body = true;
            } else {
                *state = CppTail::Requires;
            }
        }
        "try" if *state != CppTail::InitList => {
            *saw_try = true;
            *state = CppTail::Qualifiers;
        }
        _ => return None,
    }
    Some(at + 1)
}

fn cpp_tail_group_or_word(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    at: usize,
    text: &str,
    state: CppTail,
) -> Option<usize> {
    match text {
        "noexcept" | "throw" | "__attribute__" => Some(if is(tokens, at + 1, "(") {
            pairs.after_group(at + 1)
        } else {
            at + 1
        }),
        "[" => Some(pairs.after_group(at)),
        "<" if state != CppTail::Qualifiers => angle_end(tokens, pairs, at),
        "(" => cpp_tail_paren(tokens, pairs, at, state),
        _ if state != CppTail::Qualifiers || is_cpp_qualifier(text) => Some(at + 1),
        _ => None,
    }
}

fn cpp_tail_paren(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    at: usize,
    state: CppTail,
) -> Option<usize> {
    let allowed = matches!(state, CppTail::InitList | CppTail::Requires)
        || (state == CppTail::TrailingReturn
            && at
                .checked_sub(1)
                .is_some_and(|prev| matches!(tokens[prev].spelling(), "decltype" | "typeof")));
    allowed.then(|| pairs.after_group(at))
}

fn is_cpp_qualifier(text: &str) -> bool {
    matches!(
        text,
        "const" | "volatile" | "override" | "final" | "mutable" | "&" | "&&"
    )
}

pub(super) fn extend_function_try_catches(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    mut end: usize,
) -> usize {
    while tokens.get(end + 1).is_some_and(|t| t.is("catch")) {
        let Some((_, catch_end)) =
            control_body(tokens, pairs, end + 1, Control::Catch, Language::Cpp)
        else {
            break;
        };
        end = catch_end;
    }
    end
}

pub(super) fn cpp_consteval_body(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    next: usize,
) -> Option<(usize, usize)> {
    let body = if is(tokens, next, "consteval") {
        next + 1
    } else if (is(tokens, next, "!") || is(tokens, next, "not"))
        && is(tokens, next + 1, "consteval")
    {
        next + 2
    } else {
        return None;
    };
    is(tokens, body, "{")
        .then_some(body)
        .and_then(|b| Some((b, pairs.partner(b)?)))
}

pub(super) fn is_cpp_disallowed_method_name(name: &str) -> bool {
    matches!(
        name,
        "delete"
            | "sizeof"
            | "alignof"
            | "decltype"
            | "typeid"
            | "static_assert"
            | "noexcept"
            | "requires"
            | "throw"
            | "else"
            | "co_return"
            | "co_yield"
            | "co_await"
            | "constexpr"
            | "consteval"
    )
}

pub(super) fn is_cpp_disallowed_method_prev(prev: &str) -> bool {
    matches!(
        prev,
        "->" | "->*" | ".*" | "delete" | "throw" | "," | "(" | "?" | "&&" | "||"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    fn body_at(source: &str) -> Option<(usize, bool)> {
        let lexed = lex(source, Language::Cpp);
        let pairs = Delimiters::new(&lexed.tokens);
        match cpp_body_after_params(&lexed.tokens, &pairs, 2) {
            CppBodyOutcome::Found { body, try_body } => {
                Some((lexed.tokens[body].start_byte, try_body))
            }
            CppBodyOutcome::Incomplete | CppBodyOutcome::NotFunction => None,
        }
    }

    #[test]
    fn cpp_function_body_starts_after_the_full_header_tail() {
        let cases = [
            ("() requires requires (T x) { x + x; } { body; }", false),
            ("() requires 1 { body; }", false),
            ("() : a{1, 2}, b{3} { body; }", false),
            ("() try : a{0} { body; }", true),
            ("() [[nodiscard]] { body; }", false),
            ("() noexcept(false) const { body; }", false),
            ("() noexcept { body; }", false),
            ("() -> decltype(x) { body; }", false),
            ("() -> Box<(N)> { body; }", false),
        ];

        let bodies = cases.map(|(source, _)| body_at(source));

        assert_eq!(
            bodies,
            cases.map(|(source, is_try)| source.find("{ body; }").map(|i| (i, is_try)))
        );
    }

    #[test]
    fn cpp_requires_parameter_list_needs_matched_parentheses() {
        let cases = [
            "() requires requires [T] { x; } { body; }",
            "() requires requires ({ x; } { body; }",
        ];

        let incomplete = cases.map(|source| {
            let lexed = lex(source, Language::Cpp);
            let pairs = Delimiters::new(&lexed.tokens);
            matches!(
                cpp_body_after_params(&lexed.tokens, &pairs, 2),
                CppBodyOutcome::Incomplete
            )
        });

        assert_eq!(incomplete, [true; 2]);
    }

    #[test]
    fn cpp_invalid_qualifier_and_return_type_tails_are_rejected() {
        let tails = [
            "() bogus { body; }",
            "() <T> { body; }",
            "() -> Result() { body; }",
        ];

        let bodies = tails.map(body_at);

        assert_eq!(bodies, [None; 3]);
    }

    #[test]
    fn cpp_tail_context_controls_recovery_for_malformed_headers() {
        let cases = ["() -> T : value{ body; } { extra; }", "() : try { body; }"];

        let bodies = cases.map(body_at);

        assert_eq!(
            bodies,
            cases.map(|source| source.find("{ body; }").map(|i| (i, false)))
        );
    }

    #[test]
    fn cpp_negated_consteval_requires_the_consteval_keyword() {
        let source = ["! consteval {}", "! invalid {}", "if consteval {}"];

        let bodies = source.map(|text| {
            let lexed = lex(text, Language::Cpp);
            let pairs = Delimiters::new(&lexed.tokens);
            cpp_consteval_body(&lexed.tokens, &pairs, 0)
        });

        assert_eq!(bodies, [Some((2, 3)), None, None]);
    }
}
