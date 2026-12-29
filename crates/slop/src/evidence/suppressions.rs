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
            let mut sites = comment_sites(lexed, language);
            sites.extend(cpp_pragma_sites(&lexed.tokens));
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
    let mut nolint_begins = Vec::<usize>::new();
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
            Language::Cpp => {
                if cpp_nolint_end(text) {
                    if let Some(open_index) = nolint_begins.pop() {
                        let code_before = line == comment.line && comment.trailing;
                        close_region(&mut sites[open_index], line, last_line, code_before);
                    }
                    continue;
                }
                let parsed = cpp_nolint(text, line, here, next, last_line);
                if parsed
                    .as_ref()
                    .is_some_and(|(name, _, _)| *name == "NOLINTBEGIN")
                {
                    nolint_begins.push(sites.len());
                }
                parsed
            }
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

fn cpp_nolint_end(text: &str) -> bool {
    text.strip_prefix("NOLINTEND").is_some_and(|rest| {
        rest.is_empty() || rest.starts_with(['(', ':']) || rest.starts_with(char::is_whitespace)
    })
}

fn cpp_nolint(
    text: &str,
    line: u32,
    here: SuppressionScope,
    next: SuppressionScope,
    last_line: u32,
) -> Option<(&'static str, SuppressionBreadth, SuppressionScope)> {
    for (prefix, scope) in [
        ("NOLINTNEXTLINE", next),
        (
            "NOLINTBEGIN",
            SuppressionScope::Region {
                start_line: line,
                end_line: last_line.max(line),
            },
        ),
        ("NOLINT", here),
    ] {
        let Some(rest) = text.strip_prefix(prefix) else {
            continue;
        };
        if !(rest.is_empty()
            || rest.starts_with(['(', ':'])
            || rest.starts_with(char::is_whitespace))
        {
            continue;
        }
        let trimmed = rest.trim_start();
        let breadth = if let Some(inner) = trimmed
            .strip_prefix('(')
            .and_then(|s| s.split_once(')'))
            .map(|(inside, _)| inside.trim())
        {
            named(inner)
        } else {
            SuppressionBreadth::Blanket
        };
        return Some((prefix, breadth, scope));
    }
    None
}

fn cpp_pragma_sites(tokens: &[Token<'_>]) -> Vec<SuppressionSite> {
    let mut sites = Vec::new();
    for (idx, token) in tokens.iter().enumerate() {
        if !token.is("#") {
            continue;
        }
        let line = token.line;
        let Some(slice) = tokens.get(idx..idx + 6) else {
            continue;
        };
        if slice.iter().any(|t| t.line != line) {
            continue;
        }
        if slice[1].is("pragma")
            && matches!(slice[2].text, "clang" | "GCC")
            && slice[3].is("diagnostic")
            && slice[4].is("ignored")
            && slice[5].literal()
        {
            let flag = slice[5]
                .text
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(slice[5].text);
            let breadth =
                if flag.is_empty() || matches!(flag, "-Wall" | "-Wextra" | "-Weverything" | "-w") {
                    SuppressionBreadth::Blanket
                } else {
                    SuppressionBreadth::Named(vec![flag.to_owned()])
                };
            sites.push(SuppressionSite {
                line,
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
