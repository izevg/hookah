use super::{Finding, Path, boundary, warning};

pub(super) fn markup(path: &Path, source: &str, findings: &mut Vec<Finding>) {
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

        check_element(path, tag, open, following, line, findings);
        line += newlines(open);
        rest = following;
    }
}

fn check_element(
    path: &Path,
    tag: &str,
    open: &str,
    following: &str,
    line: u32,
    findings: &mut Vec<Finding>,
) {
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

    if tag == "button" && unlabelled_icon(open, following) {
        findings.push(warning(
            path,
            line,
            "slop/ui-icon-button-no-label",
            "Give the icon button an accessible label",
        ));
    }
}

fn unlabelled_icon(open: &str, following: &str) -> bool {
    !attribute(open, "aria-label")
        && !attribute(open, "aria-labelledby")
        && following
            .split_once("</button>")
            .is_some_and(|(body, _)| icon_only(body))
}

fn newlines(text: &str) -> u32 {
    text.bytes().filter(|&byte| byte == b'\n').count() as u32
}

pub(super) fn tag_end(input: &str) -> Option<usize> {
    let mut braces = 0_u32;
    let mut bytes = input.bytes().enumerate();
    while let Some((index, byte)) = bytes.next() {
        match byte {
            b'"' | b'\'' | b'`' => skip_quoted(&mut bytes, byte),
            b'{' => braces += 1,
            b'}' => braces = braces.saturating_sub(1),
            b'<' if braces == 0 => return None,
            b'>' if braces == 0 => return Some(index + 1),
            _ => {}
        }
    }
    None
}

fn skip_quoted(bytes: &mut impl Iterator<Item = (usize, u8)>, delimiter: u8) {
    while let Some((_, byte)) = bytes.next() {
        if byte == b'\\' {
            bytes.next();
        } else if byte == delimiter {
            break;
        }
    }
}

fn attribute(tag: &str, name: &str) -> bool {
    tag.match_indices(name).any(|(at, _)| {
        at.checked_sub(1)
            .and_then(|before| tag.as_bytes().get(before))
            .is_some_and(u8::is_ascii_whitespace)
            && tag[at + name.len()..].trim_start().starts_with('=')
    })
}

pub(super) fn icon_only(input: &str) -> bool {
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
