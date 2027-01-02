use crate::ecosystems::cpp::tests::cmake::is_make_ascii_whitespace;

enum LexState {
    Normal,
    BlockComment,
    RawString(String),
}

/// Scans `clang -E -dI` stdout in C/C++ lexical state so text inside raw string literals
/// (`R"delim(...)delim"`), string/character literals, or comments is never treated as a
/// preprocessor directive or linemarker.
pub(super) fn extract_top_level_preprocessor_lines(stdout: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut state = LexState::Normal;
    for raw_line in stdout.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if matches!(state, LexState::Normal) {
            let trimmed = line.trim_start_matches(is_make_ascii_whitespace);
            if trimmed.starts_with('#') {
                out.push(line);
                continue;
            }
        }
        advance_lex_state(line, &mut state);
    }
    out
}

fn advance_lex_state(line: &str, state: &mut LexState) {
    let bytes = line.as_bytes();
    let mut next = 0;
    for i in 0..bytes.len() {
        if i != next {
            continue;
        }
        next = match state {
            LexState::BlockComment => advance_block_comment(bytes, i, state),
            LexState::RawString(delim) => {
                if let Some(end) = match_raw_string_end(bytes, i, delim) {
                    *state = LexState::Normal;
                    end
                } else {
                    i + 1
                }
            }
            LexState::Normal => match advance_normal_byte(bytes, i, state) {
                Some(end) => end,
                None => return,
            },
        };
    }
}

fn advance_block_comment(bytes: &[u8], i: usize, state: &mut LexState) -> usize {
    if bytes[i..].starts_with(b"*/") {
        *state = LexState::Normal;
        i + 2
    } else {
        i + 1
    }
}

fn match_raw_string_end(bytes: &[u8], i: usize, delim: &str) -> Option<usize> {
    let rest = bytes[i..]
        .strip_prefix(b")")?
        .strip_prefix(delim.as_bytes())?
        .strip_prefix(b"\"")?;
    Some(bytes.len() - rest.len())
}

fn advance_normal_byte(bytes: &[u8], i: usize, state: &mut LexState) -> Option<usize> {
    match bytes[i] {
        b'/' if bytes.get(i + 1) == Some(&b'/') => None,
        b'/' if bytes.get(i + 1) == Some(&b'*') => {
            *state = LexState::BlockComment;
            Some(i + 2)
        }
        b'R' => Some(advance_raw_prefix(bytes, i, state)),
        b'"' => Some(skip_quoted_literal(bytes, i + 1, b'"')),
        b'\'' if !is_digit_separator(bytes, i) => Some(skip_quoted_literal(bytes, i + 1, b'\'')),
        _ => Some(i + 1),
    }
}

fn advance_raw_prefix(bytes: &[u8], i: usize, state: &mut LexState) -> usize {
    if bytes.get(i + 1) == Some(&b'"')
        && is_raw_string_prefix_boundary(bytes, i)
        && let Some((delim, body_start)) = parse_raw_string_header(bytes, i + 2)
    {
        *state = LexState::RawString(delim);
        return body_start;
    }
    i + 1
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_raw_string_prefix_boundary(bytes: &[u8], r_idx: usize) -> bool {
    let prefix = &bytes[..r_idx];
    let before = match prefix {
        [before @ .., b'u', b'8'] | [before @ .., b'L' | b'u' | b'U'] => before,
        _ => prefix,
    };
    before.last().is_none_or(|&b| !is_ident_byte(b))
}

fn parse_raw_string_header(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    // A C++ raw delimiter has at most 16 bytes before the opening parenthesis.
    for (offset, &b) in bytes[start..].iter().take(17).enumerate() {
        if b == b'(' {
            let end = start + offset;
            let delim = std::str::from_utf8(&bytes[start..end]).ok()?.to_owned();
            return Some((delim, end + 1));
        }
        if b.is_ascii_whitespace() || matches!(b, b')' | b'\\') {
            return None;
        }
    }
    None
}

fn is_digit_separator(bytes: &[u8], quote_idx: usize) -> bool {
    bytes[..quote_idx].last().is_some_and(u8::is_ascii_hexdigit)
        && bytes.get(quote_idx + 1).is_some_and(u8::is_ascii_hexdigit)
}

fn skip_quoted_literal(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut tail = bytes[start..].iter();
    while let Some(&b) = tail.next() {
        if b == b'\\' {
            tail.next();
        } else if b == quote {
            break;
        }
    }
    bytes.len() - tail.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_state_hides_directives_only_inside_multiline_comments_and_raw_strings() {
        let stdout = r##"int a = 1'000; /* start
# 1 "comment.h" 1
* still / inside
# 2 "comment.h" 1
*/ auto s = u8R"tag(
#include "raw.h" /* clang -E -dI */
)bad" )tagx
# 1 "still-raw.h" 1
)tag"; // /*
# 1 "real.h" 1
const char *p = "\"/*"; char c = '\''; // /*
# 2 "real.h" 2"##;

        assert_eq!(
            extract_top_level_preprocessor_lines(stdout),
            [r#"# 1 "real.h" 1"#, r#"# 2 "real.h" 2"#]
        );
    }

    #[test]
    fn directive_after_a_single_line_raw_string_is_visible() {
        let stdout = r##"auto s = R"tag(body)tag";
# 1 "next.h" 1"##;

        let directives = extract_top_level_preprocessor_lines(stdout);

        assert_eq!(directives, [r#"# 1 "next.h" 1"#]);
    }

    #[test]
    fn block_comment_closes_only_on_a_star_slash_pair() {
        let mut state = LexState::BlockComment;
        let bytes = b" / **/";
        for i in 0..4 {
            assert_eq!(advance_block_comment(bytes, i, &mut state), i + 1);
            assert!(matches!(state, LexState::BlockComment));
        }
        assert_eq!(advance_block_comment(bytes, 4, &mut state), 6);
        assert!(matches!(state, LexState::Normal));
    }

    #[test]
    fn raw_string_closer_requires_matching_delimiter_and_final_quote() {
        assert_eq!(match_raw_string_end(br#"xx)tag";"#, 2, "tag"), Some(7));
        assert_eq!(match_raw_string_end(br#")""#, 0, ""), Some(2));
        for input in [")", ")tag", ")tagx", ")bad\"", "(tag\""] {
            assert_eq!(
                match_raw_string_end(input.as_bytes(), 0, "tag"),
                None,
                "{input}"
            );
        }
    }

    #[test]
    fn normal_byte_distinguishes_operators_literals_and_comment_starts() {
        for (line, index, next) in [
            ("a / b", 2, Some(3)),
            ("a // b", 2, None),
            ("a + b", 2, Some(3)),
            (r#"a "abc" z"#, 2, Some(7)),
            (r"a 'x' z", 2, Some(5)),
            ("0xff'0a", 4, Some(5)),
            (r#"idR"tag("#, 2, Some(3)),
            ("x Rabc(", 2, Some(3)),
            (r#"x R"bad delim("#, 2, Some(3)),
        ] {
            let mut state = LexState::Normal;
            assert_eq!(
                advance_normal_byte(line.as_bytes(), index, &mut state),
                next,
                "{line}"
            );
            assert!(matches!(state, LexState::Normal), "{line}");
        }

        let mut state = LexState::Normal;
        assert_eq!(advance_normal_byte(b"ab /*", 3, &mut state), Some(5));
        assert!(matches!(state, LexState::BlockComment));
        state = LexState::Normal;
        assert_eq!(advance_normal_byte(br#"xx R"tag("#, 3, &mut state), Some(9));
        assert!(matches!(state, LexState::RawString(tag) if tag == "tag"));
    }

    #[test]
    fn raw_prefix_must_start_a_token_even_with_an_encoding_prefix() {
        for prefix in ["", " ", "L", "u", "U", "u8", "x L", ";u8"] {
            assert!(
                is_raw_string_prefix_boundary(prefix.as_bytes(), prefix.len()),
                "{prefix}"
            );
        }
        for prefix in ["name", "_", "0", "xL", "_u", "xU", "zu8", "8", "x8", "U8"] {
            assert!(
                !is_raw_string_prefix_boundary(prefix.as_bytes(), prefix.len()),
                "{prefix}"
            );
        }
    }

    #[test]
    fn raw_string_delimiters_are_bounded_and_exclude_special_characters() {
        assert_eq!(
            parse_raw_string_header(br#"R"(body"#, 2),
            Some((String::new(), 3))
        );
        assert_eq!(
            parse_raw_string_header(br#"R"0123456789abcdef("#, 2),
            Some(("0123456789abcdef".into(), 19))
        );
        for invalid in [
            "",
            "unfinished",
            "0123456789abcdefg(",
            "a b(",
            "a\t(",
            "a)(",
            r"a\(",
        ] {
            assert_eq!(
                parse_raw_string_header(invalid.as_bytes(), 0),
                None,
                "{invalid}"
            );
        }
    }

    #[test]
    fn apostrophes_require_hex_digits_on_both_sides_to_separate_digits() {
        for (text, expected) in [
            ("1'2", true),
            ("0xa'B", true),
            ("'a", false),
            ("a'", false),
            ("u'a'", false),
            ("abcL'f'", false),
            ("0'g", false),
            ("f' ", false),
        ] {
            let Some(index) = text.find('\'') else {
                panic!("missing apostrophe in {text}");
            };
            assert_eq!(
                is_digit_separator(text.as_bytes(), index),
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn quoted_literals_skip_escapes_and_stop_at_line_end_if_unclosed() {
        assert_eq!(skip_quoted_literal(br#""a\"bc" tail"#, 1, b'"'), 7);
        assert_eq!(skip_quoted_literal(br"'\'' tail", 1, b'\''), 4);
        assert_eq!(skip_quoted_literal(br#""abc\"#, 1, b'"'), 5);
        assert_eq!(skip_quoted_literal(b"\"abc", 1, b'"'), 4);
    }
}
