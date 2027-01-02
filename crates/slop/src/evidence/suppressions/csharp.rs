use super::{
    ActiveDisable, Delimiters, Lexed, SuppressionBreadth, SuppressionScope, SuppressionSite, Token,
    close_region, named,
};

pub(super) fn sites(lexed: &Lexed<'_>) -> Vec<SuppressionSite> {
    let mut sites = Vec::new();
    let mut active = Vec::<ActiveDisable>::new();
    let last = lexed.code_lines.last().copied().unwrap_or(0);
    for token in lexed.tokens.iter().filter(|t| t.directive) {
        let Some((action, breadth)) = pragma(token.text) else {
            continue;
        };
        let line = token.line;
        match action {
            "disable" => {
                active.push(ActiveDisable {
                    site: sites.len(),
                    remaining: breadth.clone(),
                });
                sites.push(SuppressionSite {
                    line,
                    directive: "pragma warning disable",
                    scope: SuppressionScope::Region {
                        start_line: line,
                        end_line: last,
                    },
                    breadth,
                });
            }
            "restore" => active.retain_mut(|disable| {
                let closed = disable.enable(&breadth);
                if closed {
                    close_region(&mut sites[disable.site], line, last, false);
                }
                !closed
            }),
            _ => {}
        }
    }
    attributes(&lexed.tokens, &mut sites);
    sites
}

fn pragma(text: &str) -> Option<(&str, SuppressionBreadth)> {
    let mut words = text
        .strip_prefix('#')?
        .split("//")
        .next()?
        .split_whitespace();
    if words.next()? != "pragma" || words.next()? != "warning" {
        return None;
    }
    let action = words.next()?;
    Some((action, named(&words.collect::<Vec<_>>().join(" "))))
}

fn attributes(tokens: &[Token<'_>], sites: &mut Vec<SuppressionSite>) {
    let pairs = Delimiters::new(tokens);
    for (index, _) in tokens.iter().enumerate().filter(|(_, t)| t.is("[")) {
        let Some(end) = pairs.partner(index) else {
            continue;
        };
        if attribute_position(&tokens[..index]) {
            attribute_list(tokens, &pairs, index, end, sites);
        }
    }
}

fn attribute_position(prior: &[Token<'_>]) -> bool {
    prior
        .last()
        .is_none_or(|t| t.directive || matches!(t.text, "{" | "}" | "]" | ";" | "(" | "," | "<"))
}

fn attribute_list(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    index: usize,
    end: usize,
    sites: &mut Vec<SuppressionSite>,
) {
    let mut start = index + 1;
    let mut positions = start..end;
    while let Some(at) = positions.next() {
        match tokens[at].text {
            ":" | "," => start = at + 1,
            "(" => {
                let Some(close) = pairs.partner(at) else {
                    break;
                };
                if suppress_message(&tokens[start..at]) {
                    sites.push(SuppressionSite {
                        line: tokens[start].line,
                        directive: "SuppressMessage",
                        breadth: check_id(&tokens[positions.start..close]),
                        scope: SuppressionScope::Unknown,
                    });
                }
                positions = close..end;
            }
            _ => {}
        }
    }
}

fn suppress_message(path: &[Token<'_>]) -> bool {
    let path = crate::evidence::review::csharp::without_global(path);
    let Some((name, prefix)) = path.split_last() else {
        return false;
    };
    matches!(name.text, "SuppressMessage" | "SuppressMessageAttribute")
        && (prefix.is_empty()
            || prefix.iter().map(|t| t.text).eq([
                "System",
                ".",
                "Diagnostics",
                ".",
                "CodeAnalysis",
                ".",
            ]))
}

fn check_id(args: &[Token<'_>]) -> SuppressionBreadth {
    let id = args
        .split(|t| t.is(","))
        .nth(1)
        .and_then(|arg| arg.last())
        .map(|token| token.text.strip_prefix('@').unwrap_or(token.text))
        .and_then(|value| value.strip_prefix('"')?.strip_suffix('"'))
        .and_then(|value| value.split(':').next())
        .filter(|id| !id.is_empty());
    id.map_or(SuppressionBreadth::Unknown, named)
}
