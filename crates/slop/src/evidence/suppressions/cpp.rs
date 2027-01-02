use super::{
    Comment, Lexed, SuppressionBreadth, SuppressionScope, SuppressionSite, Token, close_region,
    content, named,
};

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

/// Parses clang-tidy `NOLINT*` directives from a single C/C++ comment by scanning each physical
/// line independently (matching clang-tidy's raw-comment scanner, which never unsplices directive
/// words across backslash-newline continuations), honoring inline word boundaries and
/// immediate-parenthesis semantics (whitespace before `(` leaves a blanket suppression).
pub(crate) fn cpp_comment_nolints(comment: &Comment<'_>) -> Vec<CppNolintMatch> {
    let body = comment.text.strip_prefix("/*").map_or_else(
        || content(comment.text),
        |block| block.strip_suffix("*/").unwrap_or(block),
    );
    let mut matches = Vec::new();
    for (idx, raw_line) in body.split('\n').enumerate() {
        let phys_line = comment
            .line
            .saturating_add(u32::try_from(idx).unwrap_or(u32::MAX));
        let segment = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        matches.extend(scan_cpp_nolint_line(segment, phys_line));
    }
    matches
}

fn scan_cpp_nolint_line(text: &str, line: u32) -> Vec<CppNolintMatch> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(is_nolint_word_char) {
        let word_start = &rest[start..];
        // The first word character is ASCII and always consumes one byte.
        rest = word_start[1..].trim_start_matches(is_nolint_word_char);
        let word = &word_start[..word_start.len() - rest.len()];
        let Some((kind, directive)) = (match word {
            "NOLINTNEXTLINE" => Some((CppNolintKind::NextLine, "NOLINTNEXTLINE")),
            "NOLINTBEGIN" => Some((CppNolintKind::Begin, "NOLINTBEGIN")),
            "NOLINTEND" => Some((CppNolintKind::End, "NOLINTEND")),
            "NOLINT" => Some((CppNolintKind::Line, "NOLINT")),
            _ => None,
        }) else {
            continue;
        };
        // clang-tidy requires `(` immediately after the directive with NO intervening whitespace;
        // `NOLINT (check-name)` is a blanket suppression.
        let breadth = if let Some((inside, remaining)) = rest
            .strip_prefix('(')
            .and_then(|after_open| after_open.split_once(')'))
        {
            rest = remaining;
            named(inside.trim())
        } else {
            SuppressionBreadth::Blanket
        };
        out.push(CppNolintMatch {
            line,
            kind,
            directive,
            breadth,
        });
    }
    out
}

fn is_nolint_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub(super) fn cpp_comment_sites(lexed: &Lexed<'_>) -> Vec<SuppressionSite> {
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

        if is_diagnostic_pragma(slice) {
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

fn is_diagnostic_pragma(slice: &[Token<'_>]) -> bool {
    let [hash, pragma, compiler, diagnostic, ignored, flag, ..] = slice else {
        return false;
    };
    hash.is("#")
        && pragma.is("pragma")
        && matches!(compiler.spelling(), "clang" | "GCC")
        && diagnostic.is("diagnostic")
        && ignored.is("ignored")
        && flag.literal()
}
