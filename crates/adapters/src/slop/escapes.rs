use std::path::Path;

use hookah_domain::finding::Finding;
use hookah_domain::slop::warning;

use super::comments::content;
use super::lexer::{Language, Lexed, Token};

pub(super) fn findings(
    path: &Path,
    lexed: &Lexed<'_>,
    language: Language,
    is_test: bool,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    for comment in lexed.comments.iter().filter(|comment| !comment.doc) {
        for (line, text) in content(comment.text).lines().enumerate() {
            let text = text.trim().trim_start_matches('*').trim_start();
            let reason = match language {
                Language::Node => node_directive(text),
                Language::Python if python_directive(text) => Some("Python check suppression"),
                _ => None,
            };
            if let Some(reason) = reason {
                findings.push(warning(
                    path,
                    comment.line + line as u32,
                    "slop/escape-hatch",
                    reason,
                ));
            }
        }
    }
    let tokens = &lexed.tokens;
    match language {
        Language::Node => {
            for (index, pair) in tokens
                .windows(2)
                .enumerate()
                .filter(|(_, pair)| (pair[0].is("as") || pair[0].is(":")) && pair[1].is("any"))
            {
                if tokens.get(index + 2).is_some_and(|token| {
                    matches!(token.text, "." | "?." | "(" | "=") && pair[0].is("as")
                }) {
                    continue;
                }
                findings.push(warning(
                    path,
                    pair[0].line,
                    "slop/escape-hatch",
                    "Uses the unconstrained any type",
                ));
            }
        }
        Language::Rust if !is_test => rust_allows(path, tokens, &mut findings),
        Language::Java => {
            for pair in tokens
                .windows(2)
                .filter(|pair| pair[0].is("@") && pair[1].is("SuppressWarnings"))
            {
                findings.push(warning(
                    path,
                    pair[0].line,
                    "slop/escape-hatch",
                    "Suppresses Java compiler warnings",
                ));
            }
            for group in tokens.windows(6).filter(|group| {
                group[0].is("@")
                    && group[1].is("java")
                    && group[2].is(".")
                    && group[3].is("lang")
                    && group[4].is(".")
                    && group[5].is("SuppressWarnings")
            }) {
                findings.push(warning(
                    path,
                    group[0].line,
                    "slop/escape-hatch",
                    "Suppresses Java compiler warnings",
                ));
            }
        }
        _ => {}
    }
    findings
}

fn directive<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.strip_prefix(name).filter(|tail| {
        tail.as_bytes()
            .first()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && *c != b'_')
    })
}

fn node_directive(text: &str) -> Option<&'static str> {
    if directive(text, "@ts-ignore").is_some() {
        Some("Suppresses TypeScript checking")
    } else if directive(text, "@ts-expect-error")
        .is_some_and(|tail| !tail.chars().any(char::is_alphanumeric))
    {
        Some("TypeScript suppression has no explanation")
    } else if directive(text, "eslint-disable").is_some() {
        Some("Suppresses ESLint checking")
    } else {
        None
    }
}

fn python_directive(text: &str) -> bool {
    directive(text, "noqa").is_some()
        || directive(text, "type")
            .and_then(|tail| tail.trim_start().strip_prefix(':'))
            .is_some_and(|tail| directive(tail.trim_start(), "ignore").is_some())
}

fn rust_allows(path: &Path, tokens: &[Token<'_>], findings: &mut Vec<Finding>) {
    // Rust's production stream has already had its test-only items removed.
    for (at, token) in tokens.iter().enumerate().filter(|(_, token)| token.is("#")) {
        let open = at + 1 + usize::from(tokens.get(at + 1).is_some_and(|token| token.is("!")));
        if tokens.get(open..open + 3).is_some_and(|attribute| {
            attribute
                .iter()
                .zip(["[", "allow", "("])
                .all(|(token, text)| token.is(text))
        }) {
            findings.push(warning(
                path,
                token.line,
                "slop/escape-hatch",
                "Suppresses a Rust lint",
            ));
        }
    }
}

pub(super) fn ui_findings(path: &Path, source: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let lines: Vec<_> = source.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let line_number = index as u32 + 1;
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with("<!--") {
            continue;
        }
        let viewport = line
            .match_indices("100vh")
            .any(|(at, _)| boundary(line, at, 5))
            || line
                .match_indices("h-screen")
                .any(|(at, _)| boundary(line, at, 8));
        if viewport {
            findings.push(warning(
                path,
                line_number,
                "slop/ui-100vh",
                "Use a dynamic or small viewport height",
            ));
        }
        if line.match_indices("outline").any(|(at, _)| {
            boundary(line, at, 7)
                && line[at + 7..]
                    .trim_start()
                    .strip_prefix(':')
                    .is_some_and(|value| {
                        let value = value.trim_start();
                        ["none", "0"]
                            .iter()
                            .any(|word| value.starts_with(word) && boundary(value, 0, word.len()))
                    })
        }) {
            let start = index.saturating_sub(3);
            let end = (index + 4).min(lines.len());
            let replacement = lines[start..end].iter().any(|nearby| {
                nearby.contains("focus-visible")
                    || nearby.contains("box-shadow")
                    || nearby
                        .match_indices("ring")
                        .any(|(at, _)| near_ring(nearby, at))
            });
            if !replacement {
                findings.push(warning(
                    path,
                    line_number,
                    "slop/ui-outline-none",
                    "Provide a visible focus indicator when removing the outline",
                ));
            }
        }
    }
    markup(path, source, &mut findings);
    findings
}

fn boundary(text: &str, at: usize, length: usize) -> bool {
    let word = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    at.checked_sub(1)
        .and_then(|before| text.as_bytes().get(before))
        .is_none_or(|&byte| !word(byte))
        && text
            .as_bytes()
            .get(at + length)
            .is_none_or(|&byte| !word(byte))
}

fn near_ring(text: &str, at: usize) -> bool {
    let prefix = &text[..at];
    (prefix.ends_with("focus:")
        || prefix.ends_with("focus-visible:")
        || prefix.ends_with("focus-within:"))
        || (boundary(text, at, 4) && !text[at..].starts_with("ring-0"))
}

fn markup(path: &Path, source: &str, findings: &mut Vec<Finding>) {
    let mut rest = source;
    let mut line = 1;
    while let Some(start) = rest.find('<') {
        line += newlines(&rest[..start]);
        rest = &rest[start..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            let end = comment.find("-->").map_or(rest.len(), |end| end + 7);
            line += newlines(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        let group = ["div", "span", "button"]
            .into_iter()
            .find(|tag| rest[1..].starts_with(tag) && boundary(&rest[1..], 0, tag.len()));
        let Some(tag) = group else {
            rest = &rest[1..];
            continue;
        };
        let Some(end) = tag_end(rest) else {
            rest = &rest[1..];
            continue;
        };
        let open = &rest[..end];
        if matches!(tag, "div" | "span")
            && attribute(open, "onClick")
            && !(attribute(open, "role")
                && (attribute(open, "onKeyDown") || attribute(open, "onKeyUp")))
        {
            findings.push(warning(
                path,
                line,
                "slop/ui-clickable-non-interactive",
                "Use a keyboard-accessible interactive element",
            ));
        }
        if tag == "button"
            && !attribute(open, "aria-label")
            && !attribute(open, "aria-labelledby")
            && let Some(close) = rest[end..].find("</button>")
            && icon_only(&rest[end..end + close])
        {
            findings.push(warning(
                path,
                line,
                "slop/ui-icon-button-no-label",
                "Give the icon button an accessible label",
            ));
        }
        line += newlines(open);
        rest = &rest[end..];
    }
}

fn newlines(text: &str) -> u32 {
    text.bytes().filter(|&byte| byte == b'\n').count() as u32
}

fn tag_end(input: &str) -> Option<usize> {
    let mut quote = None;
    let mut escape = false;
    let mut braces = 0_u32;
    for (index, byte) in input.bytes().enumerate().skip(1) {
        if let Some(delimiter) = quote {
            if escape {
                escape = false;
            } else if byte == b'\\' {
                escape = true;
            } else if byte == delimiter {
                quote = None;
            }
            continue;
        }
        match byte {
            b'"' | b'\'' | b'`' => quote = Some(byte),
            b'{' => braces += 1,
            b'}' => braces = braces.saturating_sub(1),
            b'<' if braces == 0 => return None,
            b'>' if braces == 0 => return Some(index + 1),
            _ => {}
        }
    }
    None
}

fn attribute(tag: &str, name: &str) -> bool {
    tag.match_indices(name).any(|(at, _)| {
        at > 0
            && tag.as_bytes()[at - 1].is_ascii_whitespace()
            && tag[at + name.len()..].trim_start().starts_with('=')
    })
}

fn icon_only(input: &str) -> bool {
    let text = input.trim();
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    let name = rest
        .split(|c: char| c.is_whitespace() || matches!(c, '/' | '>'))
        .next()
        .unwrap_or("");
    let Some(open_end) = tag_end(text) else {
        return false;
    };
    if name.eq_ignore_ascii_case("svg")
        || name.eq_ignore_ascii_case("icon")
        || name.ends_with("Icon")
        || name.starts_with("Icon")
    {
        let open = &text[..open_end];
        if open.ends_with("/>") {
            return text[open_end..].trim().is_empty();
        }
        return text.ends_with(&format!("</{name}>")) && !text[open_end..].contains("<title");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slop::lexer::lex;

    #[test]
    fn escape_hatches_are_language_specific() {
        for (language, source, count) in [
            (
                Language::Node,
                "const many = 'as any'; const x: any = value as any; const y: anyType = value;\n// @ts-ignore\n// @ts-expect-error\n// @ts-expect-error: API-123: upstream signature\n/* eslint-disable-next-line no-undef */",
                5,
            ),
            (
                Language::Python,
                "value = '# noqa'  # noqa: F401\nvalue: int = 'x'  # type: ignore[assignment]\n# noqaish\n",
                2,
            ),
            (
                Language::Rust,
                "#[allow(unused)] fn f() {} #[cfg(test)] #[allow(unused)] mod tests { #[allow(unused)] fn x() {} } #[allow(unused)] #[cfg(test)] fn other() {} #[allow(dead_code)] fn y() {}",
                2,
            ),
            (
                Language::Java,
                "@SuppressWarnings(\"unused\") class C {} // @SuppressWarnings\nclass D { String x = \"@SuppressWarnings\"; }",
                1,
            ),
        ] {
            let mut lexed = lex(source, language);
            if language == Language::Rust {
                super::super::structure::rust::exclude_test_code(&mut lexed);
            }
            let got = findings(Path::new("sample"), &lexed, language, false);
            assert_eq!(got.len(), count, "{language:?}: {got:?}");
        }
    }

    #[test]
    fn finds_ui_issues_and_accepts_replacements_and_labels() {
        let bad = concat!(
            "<div onClick={load}>x</div>\n",
            "<button><SaveIcon /></button>\n",
            "<span className=\"h-screen\" />\n",
            ".plain { outline: 0; }\n",
        );
        let got = ui_findings(Path::new("sample.tsx"), bad);
        assert_eq!(got.len(), 4, "{got:?}");
        let good = concat!(
            "<div role=\"button\" onKeyDown={key} onClick={load}>x</div>\n",
            "<button aria-label=\"Save\"><SaveIcon /></button><button><SaveIcon /> Save</button>\n",
            "<span style={{ height: '100dvh' }} />\n",
            ".plain { outline: none; }\n.plain:focus-visible { box-shadow: 0 0 0 2px blue; }\n",
        );
        assert!(ui_findings(Path::new("sample.tsx"), good).is_empty());
    }
}
