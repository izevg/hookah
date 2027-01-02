use super::{Comment, CommentTag, Lexed, content};
use crate::lexer::Token;

pub(super) fn classify(lexed: &Lexed<'_>, index: usize, next_token: usize) -> Vec<CommentTag> {
    let comment = &lexed.comments[index];
    let text = content(comment.text);
    let previous = index.checked_sub(1).and_then(|i| lexed.comments.get(i));
    let next = lexed.comments.get(index + 1);

    let checks = [
        (banner(text), CommentTag::Banner),
        (emoji(text), CommentTag::Emoji),
        (
            narration(text, comment, previous, next),
            CommentTag::Narration,
        ),
        (end_marker(text), CommentTag::EndMarker),
        (empty_label(text), CommentTag::EmptyLabel),
        (vague_todo(text), CommentTag::VagueTodo),
        (
            obvious(text, comment, lexed, next_token),
            CommentTag::Obvious,
        ),
    ];
    checks
        .into_iter()
        .filter_map(|(matched, tag)| matched.then_some(tag))
        .collect()
}

pub(super) fn banner(text: &str) -> bool {
    let separator = |c: char| matches!(c, '=' | '-' | '*' | '#' | '─'..='╿');
    let mut lead = 0;
    let middle = text.trim_start_matches(|c| {
        if separator(c) {
            lead += 1;
            true
        } else {
            false
        }
    });
    if middle.is_empty() {
        return lead >= 3;
    }
    let mut tail = 0;
    let middle = middle.trim_end_matches(|c| {
        if separator(c) {
            tail += 1;
            true
        } else {
            false
        }
    });
    lead >= 1
        && tail >= 1
        && lead + tail >= 3
        && middle.chars().any(|c| c.is_uppercase())
        && !middle.chars().any(|c| c.is_lowercase())
}

fn emoji(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '✅' | '🚀'
                | '🔒'
                | '✨'
                | '🔥'
                | '💡'
                | '🎯'
                | '⚡'
                | '🛠'
                | '⚠'
                | '❌'
                | '📌'
                | '🎉'
                | '👉'
        )
    })
}

pub(super) fn numbered_step(text: &str) -> bool {
    let Some((head, _)) = text.split_once(':') else {
        return false;
    };
    let mut words = head.split_whitespace();
    words
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("step"))
        && words
            .next()
            .is_some_and(|word| word.bytes().all(|b| b.is_ascii_digit()))
        && words.next().is_none()
}

fn sequence(text: &str) -> Option<u8> {
    let first = text.split_whitespace().next()?.trim_end_matches([',', ':']);
    ["first", "next", "finally"]
        .iter()
        .position(|word| first.eq_ignore_ascii_case(word))
        .map(|index| index as u8)
}

pub(super) fn narration(
    text: &str,
    comment: &Comment<'_>,
    previous: Option<&Comment<'_>>,
    next: Option<&Comment<'_>>,
) -> bool {
    if numbered_step(text) {
        return true;
    }
    let Some(step) = sequence(text) else {
        return false;
    };
    previous.is_some_and(|peer| {
        !peer.doc
            && comment.line.saturating_sub(peer.end_line) <= 8
            && sequence(content(peer.text)).is_some_and(|other| other < step)
    }) || next.is_some_and(|peer| {
        !peer.doc
            && peer.line.saturating_sub(comment.end_line) <= 8
            && sequence(content(peer.text)).is_some_and(|other| other > step)
    })
}

pub(super) fn end_marker(text: &str) -> bool {
    let text = text.trim_end_matches(['.', ';']);
    let Some((first, rest)) = text.split_once(char::is_whitespace) else {
        return false;
    };
    if !first.eq_ignore_ascii_case("end") {
        return false;
    }
    let rest = rest.trim_start();
    let lower = rest.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "if" | "else"
            | "loop"
            | "for"
            | "while"
            | "match"
            | "class"
            | "function"
            | "method"
            | "switch"
            | "try"
            | "catch"
            | "block"
            | "of function"
            | "of loop"
            | "of class"
            | "of method"
            | "of block"
            | "of if"
    ) {
        return true;
    }
    rest.chars().all(|c| c.is_alphanumeric() || c == '_')
        && (rest.contains('_') || rest.chars().skip(1).any(|c| c.is_uppercase()))
}

fn empty_label(text: &str) -> bool {
    [
        "main logic",
        "core logic",
        "business logic",
        "helper function",
        "entry point",
        "error handling",
        "note: this is important",
        "important: please read",
    ]
    .iter()
    .any(|phrase| text.trim_end_matches('.').eq_ignore_ascii_case(phrase))
}

fn vague_todo(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let trimmed = lower.trim_end_matches(['.', '!']);
    let trimmed = trimmed
        .strip_prefix("todo:")
        .or_else(|| trimmed.strip_prefix("todo "))
        .map_or(trimmed, str::trim);
    matches!(
        trimmed,
        "todo"
            | "fixme"
            | "improve this"
            | "fix this"
            | "implement this"
            | "finish this"
            | "future improvements"
            | "additional optimization"
            | "add more validation"
            | "add validation"
            | "add tests"
            | "handle errors"
            | "optimize later"
            | "refactor later"
            | "placeholder"
            | "implement later"
    )
}

pub(super) fn obvious(
    text: &str,
    comment: &Comment<'_>,
    lexed: &Lexed<'_>,
    next_token: usize,
) -> bool {
    if comment.trailing || comment.line != comment.end_line || text.contains([':', '!', '?', '`']) {
        return false;
    }
    let Some(next) = lexed
        .tokens
        .get(next_token)
        .filter(|next| next.line == comment.end_line + 1)
    else {
        return false;
    };
    describes_line(text, &lexed.tokens[next_token..], next.line)
}

fn describes_line(text: &str, tokens: &[Token<'_>], line: u32) -> bool {
    let mut matched = 0;
    let mut meaningful = 0;
    for (index, word) in text.split_whitespace().enumerate() {
        if index == 6 {
            return false;
        }
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        if word.is_empty()
            || ["a", "an", "the", "this", "to", "of", "and", "for", "our"]
                .iter()
                .any(|w| word.eq_ignore_ascii_case(w))
        {
            continue;
        }
        if [
            "because",
            "avoid",
            "prevents",
            "prevent",
            "otherwise",
            "compatibility",
            "workaround",
            "required",
            "so",
        ]
        .iter()
        .any(|w| word.eq_ignore_ascii_case(w))
        {
            return false;
        }
        meaningful += 1;
        if word_on_line(word, index, tokens, line) {
            matched += 1;
        }
    }
    meaningful >= 2 && matched * 5 >= meaningful * 4
}

fn word_on_line(word: &str, index: usize, tokens: &[Token<'_>], line_number: u32) -> bool {
    let mut line = tokens.iter().take_while(|token| token.line == line_number);
    line.clone()
        .any(|token| !token.literal() && identifier_has(token.text, word))
        || (index == 0
            && ["initialize", "declare", "assign", "set"]
                .iter()
                .any(|w| word.eq_ignore_ascii_case(w))
            && line.any(|token| token.is("=")))
}

fn identifier_has(identifier: &str, word: &str) -> bool {
    identifier
        .split(|c: char| !c.is_alphanumeric())
        .any(|part| {
            if part.eq_ignore_ascii_case(word) {
                return true;
            }
            let mut start = 0;
            let mut last_lower = false;
            for (index, ch) in part.char_indices() {
                if ch.is_uppercase() && last_lower {
                    if part[start..index].eq_ignore_ascii_case(word) {
                        return true;
                    }
                    start = index;
                }
                last_lower = ch.is_lowercase() || ch.is_ascii_digit();
            }
            part[start..].eq_ignore_ascii_case(word)
        })
}
