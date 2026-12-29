use crate::comments::content;
use crate::lexer::{Comment, Language, Lexed, Token};
use crate::structure::{Delimiters, rust};

use hookah_domain::slop::{
    SuppressionBreadth, SuppressionReport, SuppressionScope, SuppressionSite,
};

pub(crate) fn scan(lexed: &Lexed<'_>, language: Language) -> SuppressionReport {
    let mut sites = match language {
        Language::Rust => rust_sites(&lexed.tokens),
        Language::Java => java_sites(&lexed.tokens),
        Language::Cpp => {
            let mut sites = cpp_comment_sites(lexed);
            sites.extend(cpp_pragma_sites(lexed));
            sites
        }
        _ => comment_sites(lexed, language),
    };
    sites.sort_by_key(|site| site.line);
    let mut ranges: Vec<_> = sites
        .iter()
        .filter_map(|site| match site.scope {
            SuppressionScope::File => Some((1, u32::MAX)),
            SuppressionScope::Line(line) => Some((line, line)),
            SuppressionScope::Region {
                start_line,
                end_line,
            } => Some((start_line, end_line)),
            SuppressionScope::Unknown => None,
        })
        .collect();
    ranges.sort_unstable();
    let mut affected_code_lines = Vec::new();
    let mut cursor = 0;
    for (start, end) in ranges {
        let remaining = &lexed.code_lines[cursor..];
        let first = remaining.partition_point(|&line| line < start);
        let after = remaining.partition_point(|&line| line <= end);
        affected_code_lines.extend_from_slice(remaining.get(first..after).unwrap_or_default());
        cursor += after;
    }
    SuppressionReport {
        sites,
        affected_code_lines,
    }
}

fn comment_sites(lexed: &Lexed<'_>, language: Language) -> Vec<SuppressionSite> {
    let mut sites = Vec::<SuppressionSite>::new();
    let mut disables = Vec::<EslintDisable>::new();
    let last_line = lexed.code_lines.last().copied().unwrap_or(0);
    for (line, text, comment) in lexed
        .comments
        .iter()
        .filter(|comment| !comment.doc || language == Language::Php)
        .flat_map(directive_lines)
    {
        let next = SuppressionScope::Line(comment.end_line.saturating_add(1));
        let here = SuppressionScope::Line(line);
        let site = match language {
            Language::Node => {
                if let Some(rules) = directive(text, "eslint-enable") {
                    let enabled = named(rules);
                    disables.retain_mut(|disable| {
                        let closed = disable.enable(&enabled);
                        if closed {
                            let code_before_enable = line == comment.line && comment.trailing;
                            close_region(
                                &mut sites[disable.site],
                                line,
                                last_line,
                                code_before_enable,
                            );
                        }
                        !closed
                    });
                    continue;
                }
                let mut parsed = None;
                for (prefix, scope) in [
                    ("eslint-disable-next-line", next),
                    ("eslint-disable-line", here),
                    ("eslint-disable", SuppressionScope::File),
                    ("@ts-ignore", next),
                    ("@ts-expect-error", next),
                    ("@ts-nocheck", SuppressionScope::File),
                ] {
                    if let Some(rules) = directive(text, prefix) {
                        let breadth = if prefix.starts_with('@') {
                            SuppressionBreadth::Blanket
                        } else {
                            named(rules)
                        };
                        let scope = if prefix == "eslint-disable"
                            && lexed.code_lines.first().is_some_and(|&first| first < line)
                        {
                            SuppressionScope::Region {
                                start_line: line,
                                end_line: last_line.max(line),
                            }
                        } else {
                            scope
                        };
                        if prefix == "eslint-disable" {
                            disables.push(EslintDisable {
                                site: sites.len(),
                                remaining: breadth.clone(),
                            });
                        }
                        parsed = Some((prefix, breadth, scope));
                        break;
                    }
                }
                parsed
            }
            Language::Python => python(text, here),
            Language::Php => [
                ("@phpstan-ignore-next-line", next),
                ("@phpstan-ignore-line", here),
                (
                    "@phpstan-ignore",
                    if comment.trailing { here } else { next },
                ),
                ("phpcs:ignore", here),
                ("@psalm-suppress", SuppressionScope::Unknown),
                ("@mago-expect", SuppressionScope::Unknown),
                ("@mago-ignore", SuppressionScope::Unknown),
            ]
            .into_iter()
            .find_map(|(prefix, scope)| {
                directive(text, prefix).map(|rules| {
                    (
                        prefix,
                        named(rules.split('(').next().unwrap_or_default()),
                        scope,
                    )
                })
            }),
            _ => None,
        };
        if let Some((directive, breadth, scope)) = site {
            sites.push(SuppressionSite {
                line,
                directive,
                breadth,
                scope,
            });
        }
    }
    sites
}

fn directive_lines<'a>(
    comment: &'a Comment<'a>,
) -> impl Iterator<Item = (u32, &'a str, &'a Comment<'a>)> {
    let body = comment.text.strip_prefix("/*").map_or_else(
        || content(comment.text),
        |block| block.strip_suffix("*/").unwrap_or(block),
    );
    body.lines().enumerate().map(move |(offset, text)| {
        let line = comment
            .line
            .saturating_add(u32::try_from(offset).unwrap_or(u32::MAX));
        (
            line,
            text.trim_start().trim_start_matches('*').trim_start(),
            comment,
        )
    })
}

fn close_region(site: &mut SuppressionSite, line: u32, last_line: u32, code_before_enable: bool) {
    if line <= site.line {
        site.scope = SuppressionScope::Line(site.line);
    } else if line <= last_line {
        site.scope = SuppressionScope::Region {
            start_line: site.line,
            end_line: line - u32::from(!code_before_enable),
        };
    }
}

struct EslintDisable {
    site: usize,
    remaining: SuppressionBreadth,
}

impl EslintDisable {
    fn enable(&mut self, rules: &SuppressionBreadth) -> bool {
        match (&mut self.remaining, rules) {
            (_, SuppressionBreadth::Blanket) => true,
            (SuppressionBreadth::Named(active), SuppressionBreadth::Named(enabled)) => {
                active.retain(|name| !enabled.contains(name));
                active.is_empty()
            }
            _ => false,
        }
    }
}

fn python(
    text: &str,
    line: SuppressionScope,
) -> Option<(&'static str, SuppressionBreadth, SuppressionScope)> {
    let text = text.split('#').next()?.trim_end();
    for prefix in ["ruff:", "flake8:"] {
        if let Some(rest) = text.strip_prefix(prefix)
            && let Some(rules) = directive(rest.trim_start(), "noqa")
        {
            return Some((
                "noqa",
                named(rules.trim_start_matches(':')),
                SuppressionScope::File,
            ));
        }
    }
    if let Some(rules) = directive(text, "noqa") {
        return Some(("noqa", named(rules.trim_start_matches(':')), line));
    }
    let rules = directive(
        text.strip_prefix("type")?
            .trim_start()
            .strip_prefix(':')?
            .trim_start(),
        "ignore",
    )?;
    let breadth = if rules.is_empty() {
        SuppressionBreadth::Blanket
    } else if let Some(list) = rules
        .strip_prefix('[')
        .and_then(|list| list.strip_suffix(']'))
    {
        named(list)
    } else {
        SuppressionBreadth::Unknown
    };
    Some(("type: ignore", breadth, line))
}

fn directive<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(prefix)?;
    (rest.is_empty() || rest.starts_with([':', '[']) || rest.starts_with(char::is_whitespace))
        .then(|| rest.trim())
}

fn named(text: &str) -> SuppressionBreadth {
    let text = if text.starts_with("-- ") {
        ""
    } else {
        text.split_once(" -- ").map_or(text, |(rules, _)| rules)
    };
    let mut rules: Vec<_> = text
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|rule| !rule.is_empty())
        .map(str::to_owned)
        .collect();
    rules.sort_unstable();
    rules.dedup();
    if rules.is_empty()
        || rules.iter().any(|rule| {
            ["all", "*", "warnings", "clippy::all"]
                .iter()
                .any(|name| rule.eq_ignore_ascii_case(name))
        })
    {
        SuppressionBreadth::Blanket
    } else {
        SuppressionBreadth::Named(rules)
    }
}

fn rust_sites(tokens: &[Token<'_>]) -> Vec<SuppressionSite> {
    let pairs = Delimiters::new(tokens);
    let mut braces = Vec::new();
    let mut sites = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        while braces.last().is_some_and(|&end| end <= index) {
            braces.pop();
        }
        if token.is("{")
            && let Some(end) = pairs.partner(index)
        {
            braces.push(end);
        }
        if !token.is("#") {
            continue;
        }
        let inner = tokens.get(index + 1).is_some_and(|token| token.is("!"));
        let bracket = index + 1 + usize::from(inner);
        let Some((end, breadth)) = rust_allow(tokens, &pairs, bracket) else {
            continue;
        };
        let scope = if inner {
            braces
                .last()
                .map_or(SuppressionScope::File, |&end| SuppressionScope::Region {
                    start_line: token.line,
                    end_line: tokens[end].line,
                })
        } else {
            let after = rust::after_item(tokens, &pairs, end + 1);
            if after > end + 1 {
                SuppressionScope::Region {
                    start_line: token.line,
                    end_line: tokens[after - 1].end_line,
                }
            } else {
                SuppressionScope::Unknown
            }
        };
        sites.push(SuppressionSite {
            line: token.line,
            directive: "allow",
            breadth,
            scope,
        });
    }
    sites
}

fn rust_allow(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    bracket: usize,
) -> Option<(usize, SuppressionBreadth)> {
    let end = pairs.partner(bracket)?;
    let [open, allow, paren, rules @ .., close, close_bracket] = tokens.get(bracket..=end)? else {
        return None;
    };
    if !(open.is("[")
        && allow.is("allow")
        && paren.is("(")
        && close.is(")")
        && close_bracket.is("]"))
        || pairs.partner(bracket + 2) != Some(end - 1)
    {
        return None;
    }
    let rule_names = rules
        .split(|token| token.is(","))
        .filter(|rule| !rule.iter().any(|token| token.is("=")))
        .map(|rule| rule.iter().map(|token| token.text).collect::<String>())
        .collect::<Vec<_>>()
        .join(",");
    Some((end, named(&rule_names)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CppNolintKind {
    Line,
    NextLine,
    Begin,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CppNolintMatch {
    pub(crate) line: u32,
    pub(crate) kind: CppNolintKind,
    pub(crate) directive: &'static str,
    pub(crate) breadth: SuppressionBreadth,
}

/// Parses clang-tidy `NOLINT*` directives from a single C/C++ comment, handling backslash-newline
/// continuations, inline occurrences at valid word boundaries, physical line tracking, and
/// immediate-parenthesis semantics (where whitespace before `(` leaves the directive as a blanket
/// suppression).
pub(crate) fn cpp_comment_nolints(comment: &Comment<'_>) -> Vec<CppNolintMatch> {
    let mut matches = Vec::new();
    for (text, line_map) in cpp_logical_comment_lines(comment) {
        matches.extend(scan_cpp_nolint_line(&text, &line_map));
    }
    matches
}

fn cpp_logical_comment_lines(comment: &Comment<'_>) -> Vec<(String, Vec<u32>)> {
    let body = comment.text.strip_prefix("/*").map_or_else(
        || content(comment.text),
        |block| block.strip_suffix("*/").unwrap_or(block),
    );
    let raw_lines: Vec<&str> = body.split('\n').collect();
    let mut logical = Vec::new();
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let mut combined = String::new();
        let mut line_map = Vec::new();
        loop {
            let phys_line = comment
                .line
                .saturating_add(u32::try_from(idx).unwrap_or(u32::MAX));
            let segment = raw_lines[idx].strip_suffix('\r').unwrap_or(raw_lines[idx]);
            if let Some(prefix) = strip_cpp_splice_suffix(segment) {
                combined.push_str(prefix);
                line_map.extend(std::iter::repeat_n(phys_line, prefix.len()));
                if idx + 1 < raw_lines.len() {
                    idx += 1;
                    continue;
                }
            } else {
                combined.push_str(segment);
                line_map.extend(std::iter::repeat_n(phys_line, segment.len()));
            }
            break;
        }
        logical.push((combined, line_map));
        idx += 1;
    }
    logical
}

fn strip_cpp_splice_suffix(segment: &str) -> Option<&str> {
    let bytes = segment.as_bytes();
    let mut end = bytes.len();
    while end > 0 && crate::lexer::is_cpp_splice_ws(bytes[end - 1]) {
        end -= 1;
    }
    (end > 0 && bytes[end - 1] == b'\\').then(|| &segment[..end - 1])
}

fn scan_cpp_nolint_line(text: &str, line_map: &[u32]) -> Vec<CppNolintMatch> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if !is_word_byte(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_word_byte(bytes[i]) {
            i += 1;
        }
        let word = &text[start..i];
        let Some((kind, directive)) = (match word {
            "NOLINTNEXTLINE" => Some((CppNolintKind::NextLine, "NOLINTNEXTLINE")),
            "NOLINTBEGIN" => Some((CppNolintKind::Begin, "NOLINTBEGIN")),
            "NOLINTEND" => Some((CppNolintKind::End, "NOLINTEND")),
            "NOLINT" => Some((CppNolintKind::Line, "NOLINT")),
            _ => None,
        }) else {
            continue;
        };
        let rest = &text[i..];
        // clang-tidy requires `(` immediately after the directive with NO intervening whitespace;
        // `NOLINT (check-name)` is a blanket suppression.
        let (breadth, consumed) = if let Some(after_open) = rest.strip_prefix('(')
            && let Some((inside, _)) = after_open.split_once(')')
        {
            (named(inside.trim()), inside.len() + 2)
        } else {
            (SuppressionBreadth::Blanket, 0)
        };
        let line = line_map.get(start).copied().unwrap_or(1);
        out.push(CppNolintMatch {
            line,
            kind,
            directive,
            breadth,
        });
        i += consumed;
    }
    out
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn cpp_comment_sites(lexed: &Lexed<'_>) -> Vec<SuppressionSite> {
    let mut sites = Vec::<SuppressionSite>::new();
    let mut nolint_begins = Vec::<usize>::new();
    let last_line = lexed.code_lines.last().copied().unwrap_or(0);
    for comment in &lexed.comments {
        for found in cpp_comment_nolints(comment) {
            match found.kind {
                CppNolintKind::End => {
                    if let Some(open_index) = nolint_begins.pop() {
                        let code_before = found.line == comment.line && comment.trailing;
                        close_region(&mut sites[open_index], found.line, last_line, code_before);
                    }
                }
                CppNolintKind::Line => sites.push(SuppressionSite {
                    line: found.line,
                    directive: found.directive,
                    breadth: found.breadth,
                    scope: SuppressionScope::Line(found.line),
                }),
                CppNolintKind::NextLine => sites.push(SuppressionSite {
                    line: found.line,
                    directive: found.directive,
                    breadth: found.breadth,
                    scope: SuppressionScope::Line(found.line.saturating_add(1)),
                }),
                CppNolintKind::Begin => {
                    nolint_begins.push(sites.len());
                    sites.push(SuppressionSite {
                        line: found.line,
                        directive: found.directive,
                        breadth: found.breadth,
                        scope: SuppressionScope::Region {
                            start_line: found.line,
                            end_line: last_line.max(found.line),
                        },
                    });
                }
            }
        }
    }
    sites
}

pub(crate) fn cpp_pragma_sites(lexed: &Lexed<'_>) -> Vec<SuppressionSite> {
    let mut sites = Vec::new();
    for range in &lexed.directive_ranges {
        let Some(slice) = lexed.tokens.get(range.clone()) else {
            continue;
        };
        if slice.len() < 6 {
            continue;
        }
        if slice[0].is("#")
            && slice[1].is("pragma")
            && matches!(slice[2].spelling(), "clang" | "GCC")
            && slice[3].is("diagnostic")
            && slice[4].is("ignored")
            && slice[5].literal()
        {
            let unspliced = crate::lexer::unsplice_cpp(slice[5].text);
            let flag = unspliced
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(&unspliced);
            let breadth =
                if flag.is_empty() || matches!(flag, "-Wall" | "-Wextra" | "-Weverything" | "-w") {
                    SuppressionBreadth::Blanket
                } else {
                    SuppressionBreadth::Named(vec![flag.to_owned()])
                };
            sites.push(SuppressionSite {
                line: slice[0].line,
                directive: "pragma diagnostic ignored",
                breadth,
                scope: SuppressionScope::Unknown,
            });
        }
    }
    sites
}

fn java_sites(tokens: &[Token<'_>]) -> Vec<SuppressionSite> {
    let pairs = Delimiters::new(tokens);
    tokens.iter().enumerate().filter_map(|(index, token)| {
        if !token.is("@") { return None; }
        let tail = &tokens[index + 1..];
        let (name, skip) = if matches!(tail, [java, a, lang, b, name, ..] if java.is("java") && a.is(".") && lang.is("lang") && b.is(".") && name.is("SuppressWarnings")) {
            (tail.get(4)?, 5)
        } else {
            (tail.first()?, 1)
        };
        let open = index + 1 + skip;
        if !name.is("SuppressWarnings") || !tokens.get(open)?.is("(") { return None; }
        let end = pairs.partner(open)?;
        let (_, arguments) = tokens.get(open..end)?.split_first()?;
        let rules = arguments.iter().filter(|token| token.literal())
            .filter_map(|token| token.text.strip_prefix('"')?.strip_suffix('"')).collect::<Vec<_>>().join(",");
        let breadth = if rules.is_empty() { SuppressionBreadth::Unknown } else { named(&rules) };
        Some(SuppressionSite { line: token.line, directive: "SuppressWarnings", breadth, scope: SuppressionScope::Unknown })
    }).collect()
}
