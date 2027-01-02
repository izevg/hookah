use std::path::Path;

use hookah_domain::finding::Finding;
use hookah_domain::slop::warning;

use super::lexer::{Language, Lexed, Token};
use crate::evidence::{CppNolintKind, cpp_comment_nolints, cpp_pragma_sites};

fn comment_findings(path: &Path, lexed: &Lexed<'_>, language: Language) -> Vec<Finding> {
    let mut findings = Vec::new();
    for comment in lexed
        .comments
        .iter()
        .filter(|comment| !comment.doc || matches!(language, Language::Php | Language::Cpp))
    {
        if language == Language::Cpp {
            for found in cpp_comment_nolints(comment) {
                if found.kind != CppNolintKind::End {
                    findings.push(warning(
                        path,
                        found.line,
                        "slop/escape-hatch",
                        "Suppresses clang-tidy checking",
                    ));
                }
            }
            continue;
        }
        let body = comment.text.trim_start_matches(['/', '#']);
        for (line, text) in body.lines().enumerate() {
            let text = text.trim().trim_start_matches('*').trim_start();
            let reason = match language {
                Language::Node => node_directive(text),
                Language::Php => php_directive(text),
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
    findings
}

pub(super) fn findings(
    path: &Path,
    lexed: &Lexed<'_>,
    language: Language,
    is_test: bool,
) -> Vec<Finding> {
    let mut findings = comment_findings(path, lexed, language);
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
        Language::Php => {
            findings.extend(
                tokens
                    .windows(2)
                    .filter(|pair| pair[0].is("@"))
                    .map(|pair| {
                        warning(
                            path,
                            pair[0].line,
                            "slop/escape-hatch",
                            "Suppresses PHP runtime errors",
                        )
                    }),
            );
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
        Language::Cpp => cpp_pragmas(path, lexed, &mut findings),
        _ => {}
    }
    findings
}

pub(super) fn csharp(path: &Path, report: &crate::evidence::SuppressionReport) -> Vec<Finding> {
    report
        .sites
        .iter()
        .map(|site| {
            warning(
                path,
                site.line,
                "slop/escape-hatch",
                "Suppresses C# diagnostics",
            )
        })
        .collect()
}

fn cpp_pragmas(path: &Path, lexed: &Lexed<'_>, findings: &mut Vec<Finding>) {
    for site in cpp_pragma_sites(lexed) {
        findings.push(warning(
            path,
            site.line,
            "slop/escape-hatch",
            "Suppresses C/C++ compiler diagnostics",
        ));
    }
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

fn php_directive(text: &str) -> Option<&'static str> {
    if [
        "@phpstan-ignore-next-line",
        "@phpstan-ignore-line",
        "@phpstan-ignore",
    ]
    .iter()
    .any(|name| directive(text, name).is_some_and(|tail| !tail.starts_with('-')))
    {
        Some("Suppresses PHPStan checking")
    } else if directive(text, "@psalm-suppress").is_some() {
        Some("Suppresses Psalm checking")
    } else if directive(text, "phpcs:ignore").is_some() {
        Some("Suppresses PHP_CodeSniffer checking")
    } else if ["@mago-expect", "@mago-ignore"]
        .iter()
        .any(|name| directive(text, name).is_some())
    {
        Some("Suppresses Mago checking")
    } else {
        None
    }
}

fn python_directive(text: &str) -> bool {
    if let Some(tail) = directive(text, "noqa") {
        let tail = tail.split('#').next().unwrap_or_default().trim();
        let Some(codes) = tail.strip_prefix(':') else {
            return true;
        };
        let mut codes = codes
            .split(',')
            .map(str::trim)
            .filter(|code| !code.is_empty())
            .peekable();
        return codes.peek().is_none()
            || codes.any(|code| {
                code.eq_ignore_ascii_case("BLE001") || code.eq_ignore_ascii_case("ALL")
            });
    }
    directive(text, "type")
        .and_then(|tail| tail.trim_start().strip_prefix(':'))
        .and_then(|tail| directive(tail.trim_start(), "ignore"))
        .is_some_and(|tail| {
            !tail
                .trim_start()
                .strip_prefix('[')
                .and_then(|codes| codes.split_once(']'))
                .is_some_and(|(codes, _)| !codes.trim().is_empty())
        })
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
        || boundary(text, at, 4)
}

fn markup(path: &Path, source: &str, findings: &mut Vec<Finding>) {
    let mut rest = source;
    let mut line = 1;
    while let Some((before, after)) = rest.split_once('<') {
        line += newlines(before);
        rest = after;
        if let Some(comment) = rest.strip_prefix("!--") {
            let Some((body, following)) = comment.split_once("-->") else {
                break;
            };
            line += newlines(body);
            rest = following;
            continue;
        }
        let group = ["div", "span", "button"]
            .into_iter()
            .find(|tag| rest.starts_with(tag) && boundary(rest, 0, tag.len()));
        let Some(tag) = group else {
            continue;
        };
        let Some(end) = tag_end(rest) else {
            continue;
        };
        let (open, following) = rest.split_at(end);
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
            && let Some(close) = following.find("</button>")
            && icon_only(&following[..close])
        {
            findings.push(warning(
                path,
                line,
                "slop/ui-icon-button-no-label",
                "Give the icon button an accessible label",
            ));
        }
        line += newlines(open);
        rest = following;
    }
}

fn newlines(text: &str) -> u32 {
    text.bytes().filter(|&byte| byte == b'\n').count() as u32
}

fn tag_end(input: &str) -> Option<usize> {
    let mut quote = None;
    let mut escape = false;
    let mut braces = 0_u32;
    for (index, byte) in input.bytes().enumerate() {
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
        at.checked_sub(1)
            .and_then(|before| tag.as_bytes().get(before))
            .is_some_and(u8::is_ascii_whitespace)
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
    let Some(open_end) = tag_end(rest) else {
        return false;
    };
    if name.eq_ignore_ascii_case("svg")
        || name.eq_ignore_ascii_case("icon")
        || name.ends_with("Icon")
        || name.starts_with("Icon")
    {
        let open = &rest[..open_end];
        if open.ends_with("/>") {
            return rest[open_end..].trim().is_empty();
        }
        return text.ends_with(&format!("</{name}>")) && !rest[open_end..].contains("<title");
    }
    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    fn locations(findings: &[Finding]) -> Vec<(Option<u32>, Option<&str>)> {
        findings
            .iter()
            .map(|finding| (finding.location.line, finding.rule.as_deref()))
            .collect()
    }

    #[test]
    fn typescript_directives_and_type_annotations_keep_their_source_lines() {
        let source = concat!(
            "/** @ts-ignore */\n",
            "/* Type checking\n * @ts-ignore\n * @ts-expect-error: reason\n",
            " * @ts-expect-error: ---\n * eslint-disable-next-line\n */\n",
            "// @ts-ignore_extra\n// @ts-ignore123\n",
            "type Props = { value: any };\n",
            "const x: any = source as any;\n",
            "const y = source as any.member;\n",
            "const z = source as any?.member;\n",
            "const w = source as any();\n",
            "const other: any = any;\n",
        );
        let report = findings(
            Path::new("sample.ts"),
            &lex(source, Language::Node),
            Language::Node,
            false,
        );

        assert_eq!(
            report
                .iter()
                .map(|f| (f.location.line, f.message.as_str()))
                .collect::<Vec<_>>(),
            [
                (Some(3), "Suppresses TypeScript checking"),
                (Some(5), "TypeScript suppression has no explanation"),
                (Some(6), "Suppresses ESLint checking"),
                (Some(10), "Uses the unconstrained any type"),
                (Some(11), "Uses the unconstrained any type"),
                (Some(11), "Uses the unconstrained any type"),
                (Some(15), "Uses the unconstrained any type"),
            ]
        );
    }

    #[test]
    fn java_suppressions_require_the_exact_annotation_name() {
        let source = concat!(
            "@java.lang.SuppressWarnings(\"unchecked\") class Qualified {}\n",
            "@SuppressWarnings(\"unused\") class Simple {}\n",
            "@java.lang.Override class Other {}\n",
            "@other.lang.SuppressWarnings class WrongPackage {}\n",
            "@java.util.SuppressWarnings class WrongSubpackage {}\n",
            "class Names { int SuppressWarnings; }\n",
        );
        let language = Language::Java;
        let report = findings(
            Path::new("Sample.java"),
            &lex(source, language),
            language,
            false,
        );
        assert_eq!(
            locations(&report),
            [
                (Some(2), Some("slop/escape-hatch")),
                (Some(1), Some("slop/escape-hatch"))
            ]
        );
    }

    #[test]
    fn rust_suppressions_accept_inner_and_outer_attributes_in_production() {
        let source = "#![allow(unused)]\n#![warn(unused)]\n#[allow(dead_code)]\nfn run() {}\n";
        let language = Language::Rust;
        let tokens = lex(source, language);
        let path = Path::new("lib.rs");
        let report = findings(path, &tokens, language, false);
        assert_eq!(
            locations(&report),
            [
                (Some(1), Some("slop/escape-hatch")),
                (Some(3), Some("slop/escape-hatch"))
            ]
        );
        assert!(findings(path, &tokens, language, true).is_empty());
    }

    #[test]
    fn style_rules_respect_token_boundaries_and_the_focus_context_window() {
        for (source, expected) in [
            ("// height: 100vh\n/* h-screen\n<!-- 100vh -->", vec![]),
            (
                "height: 100vh;\nclass = 'h-screen'",
                vec![
                    (Some(1), Some("slop/ui-100vh")),
                    (Some(2), Some("slop/ui-100vh")),
                ],
            ),
            (
                "height: 1100vh;\nheight: 100vh_var;\nmax-h-screen h-screen-sm",
                vec![],
            ),
            (
                "outline-color: none;\nmy-outline: 0;\noutline: noneish;\noutline: 0.5px;\noutline = 0;",
                vec![(Some(4), Some("slop/ui-outline-none"))],
            ),
            ("outline : none;\n\n\nbox-shadow: new;", vec![]),
            (
                "outline: 0;\n\n\n\nbox-shadow: far;",
                vec![(Some(1), Some("slop/ui-outline-none"))],
            ),
            ("box-shadow: new;\n\n\noutline: 0;", vec![]),
            (
                "box-shadow: far;\n\n\n\noutline: 0;",
                vec![(Some(5), Some("slop/ui-outline-none"))],
            ),
            ("outline: none;\nfocus-visible { color: blue; }", vec![]),
            ("outline: none;\nclass='focus-within:ring-2'", vec![]),
            ("outline: none;\nclass='ring'", vec![]),
            (
                "outline: none;\nclass='ring-0'",
                vec![(Some(1), Some("slop/ui-outline-none"))],
            ),
        ] {
            let report = ui_findings(Path::new("style.css"), source);
            assert_eq!(locations(&report), expected, "{source}");
        }
    }

    #[test]
    fn markup_tracks_lines_across_comments_and_multiline_attributes() {
        let source = concat!(
            "leading text\n",
            "<!--\n<div onClick={go}>hidden</div>\n-->\n",
            "<div\nonClick={go}>first</div><span onClick={go}>second</span>\n",
            "<div onClick={go} role=\"button\">missing key handler</div>\n",
            "<div onClick={go} onKeyDown={key}>missing role</div>\n",
            "<div onClick={go} role=\"button\" onKeyUp={key}>accessible</div>\n",
            "<div onClick={go} role=\"button\" onKeyDown={key}>accessible</div>\n",
            "<div data-onClick={go}>ordinary</div><div onClickAway={go}>ordinary</div>\n",
            "<dividend onClick={go} />\n",
            "<div <span onClick={go}>recover</span>\n",
            "<button aria-labelledby=\"save\"><Icon /></button>\n",
            "<button aria-label=\"save\"><Svg /></button>\n",
            "<button><IconSave /></button>\n",
            "<button><svg><title>Save</title></svg></button>\n",
            "<button><svg><use /></svg></button>\n",
            "<button><Icon /> Save</button>\n",
            "<button><i>Save</i></button>\n",
            "<button>Save</button>\n",
            "<div><Icon /></div>\n",
            "<button><Icon />\n",
        );
        let report = ui_findings(Path::new("sample.tsx"), source);
        assert_eq!(
            locations(&report),
            [
                (Some(5), Some("slop/ui-clickable-non-interactive")),
                (Some(6), Some("slop/ui-clickable-non-interactive")),
                (Some(7), Some("slop/ui-clickable-non-interactive")),
                (Some(8), Some("slop/ui-clickable-non-interactive")),
                (Some(13), Some("slop/ui-clickable-non-interactive")),
                (Some(16), Some("slop/ui-icon-button-no-label")),
                (Some(18), Some("slop/ui-icon-button-no-label")),
            ]
        );
    }

    #[test]
    fn markup_counts_newlines_inside_html_comments() {
        let report = ui_findings(
            Path::new("sample.html"),
            "<!--\n-->\n<div onClick={go}>visible</div>",
        );
        assert_eq!(
            locations(&report),
            [(Some(3), Some("slop/ui-clickable-non-interactive"))]
        );
    }

    #[test]
    fn tag_end_ignores_comparisons_and_escaped_quotes_in_attributes() {
        for tag in [
            r#"<div attr="a\">b" onClick={go}>"#,
            "<div attr={a > b && c < d ? { value: 1 } : { value: 0 }}>",
            "<div attr='a>b' other={\x60a<b\x60}>",
        ] {
            let input = format!("{}<span />", &tag[1..]);
            assert_eq!(tag_end(&input), Some(tag.len() - 1), "{input}");
        }
        assert_eq!(tag_end("div <span />"), None);
        assert_eq!(tag_end("div attr={unclosed>"), None);
    }

    #[test]
    fn icon_buttons_require_labels_for_solo_icons() {
        for source in ["<svg></svg>", "<ICON/>", "<SaveIcon />", "<IconSave/>"] {
            assert!(icon_only(source), "{source}");
        }
        for source in [
            "<svg><title>Save</title></svg>",
            "<svg></svg>Save",
            "<Icon /> Save",
            "<Icon",
            "<indicator/>",
        ] {
            assert!(!icon_only(source), "{source}");
        }
    }

    #[test]
    fn ring_replacements_accept_focus_variants() {
        for (text, expected) in [
            ("focus:ring-2", true),
            ("focus-visible:ring-2", true),
            ("focus-within:ring-2", true),
            ("ring", true),
            ("ring-shadow", false),
            ("spring", false),
            ("ring-0", false),
        ] {
            assert_eq!(
                near_ring(text, text.find("ring").unwrap()),
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn python_suppressions_flag_blanket_checks() {
        for (text, flagged) in [
            ("noqa", true),
            ("noqa: BLE001", true),
            ("noqa: N815, ble001 # intentional", true),
            ("noqa : all", true),
            ("noqa:", true),
            ("noqa:   # reason", true),
            ("noqa: ,  , # reason", true),
            ("noqa: N815", false),
            ("noqa: S608, E501", false),
            ("noqa: BLE0010", false),
            ("noqaish", false),
            ("type: ignore", true),
            ("type: ignore  # reason", true),
            ("type : ignore [type-abstract]", false),
            ("type: ignore[type-abstract]", false),
            ("type: ignore[]", true),
            ("type: ignore[  ]", true),
            ("type: ignore[assignment", true),
            ("type: ignored", false),
        ] {
            assert_eq!(python_directive(text), flagged, "{text}");
        }
    }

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
                0,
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

#[cfg(test)]
mod php_tests {
    use super::*;
    use crate::lexer::lex;

    #[test]
    fn php_directives_do_not_treat_documentation_as_suppression() {
        let code = r#"<?php
/** @param string $email */
// @phpstan-ignore-next-line
$x = $email; // @phpstan-ignore-line
$x = '@phpstan-ignore identifier'; // @phpstan-ignore variable.undefined (legacy)
# phpcs:ignore Standard.Rule
/** @psalm-suppress MixedArgument */
$x = "@ops@example.test";
/** @mago-expect analysis:mixed-argument */
$x = @$input->read();
/**
 * @psalm-suppress MixedReturnStatement
 */
"#;
        let lexed = lex(code, Language::Php);
        let findings = findings(Path::new("src/Mailbox.php"), &lexed, Language::Php, false);
        assert_eq!(
            findings
                .iter()
                .map(|finding| finding.location.line)
                .collect::<Vec<_>>(),
            [
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7),
                Some(9),
                Some(12),
                Some(10),
            ],
        );
    }
}
