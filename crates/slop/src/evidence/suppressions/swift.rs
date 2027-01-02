use super::{
    ActiveDisable, Lexed, SuppressionBreadth, SuppressionScope, SuppressionSite, close_region,
    named,
};

pub(super) fn sites(lexed: &Lexed<'_>) -> Vec<SuppressionSite> {
    let mut sites = Vec::new();
    let mut lint = Vec::<ActiveDisable>::new();
    let mut format = Vec::<ActiveDisable>::new();
    let last = lexed.code_lines.last().copied().unwrap_or(0);
    for comment in &lexed.comments {
        let Some(text) = comment.text.strip_prefix("//") else {
            continue;
        };
        let text = text.trim();
        let (command, rules) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let line = comment.line;
        let Some((directive, scope)) = scope(command, line, last) else {
            continue;
        };
        let active = if command.starts_with("swiftlint:") {
            &mut lint
        } else {
            &mut format
        };
        let breadth = if command == "swift-format-ignore" {
            SuppressionBreadth::Blanket
        } else {
            named(rules.trim())
        };
        if command.ends_with(":enable") {
            active.retain_mut(|disable| {
                let closed = disable.enable(&breadth);
                if closed {
                    close_region(&mut sites[disable.site], line, last, comment.trailing);
                }
                !closed
            });
            continue;
        }
        if matches!(scope, SuppressionScope::Region { .. }) {
            active.push(ActiveDisable {
                site: sites.len(),
                remaining: breadth.clone(),
            });
        }
        sites.push(SuppressionSite {
            line,
            directive,
            breadth,
            scope,
        });
    }
    sites
}

fn scope(command: &str, line: u32, last: u32) -> Option<(&'static str, SuppressionScope)> {
    use SuppressionScope::{Line, Region};
    let region = Region {
        start_line: line,
        end_line: last.max(line),
    };
    let next = Line(line.saturating_add(1));
    Some(match command {
        "swiftlint:disable:next" => ("swiftlint:disable:next", next),
        "swiftlint:disable:this" => ("swiftlint:disable:this", Line(line)),
        "swiftlint:disable:previous" => {
            ("swiftlint:disable:previous", Line(line.saturating_sub(1)))
        }
        "swiftlint:disable" | "swiftlint:enable" => ("swiftlint:disable", region),
        "swiftformat:disable" | "swiftformat:enable" => ("swiftformat:disable", region),
        "swiftformat:disable:next" => ("swiftformat:disable:next", next),
        "swift-format-ignore" => ("swift-format-ignore", next),
        _ => return None,
    })
}
