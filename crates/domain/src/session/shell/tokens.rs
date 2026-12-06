use std::borrow::Cow;

#[derive(Default)]
pub(super) struct Segment<'a> {
    pub words: Vec<Cow<'a, str>>,
    pub outputs: Vec<(usize, Cow<'a, str>)>,
    input: Input<'a>,
    pub text: &'a str,
    pub pipe: bool,
}

impl Segment<'_> {
    pub fn stdin<'a>(&'a self, pipe: Option<&'a str>) -> Option<&'a str> {
        match &self.input {
            Input::Inherited => pipe,
            Input::Text(text) => Some(text),
            Input::Other | Input::Document(_) => None,
        }
    }
}

#[derive(Default)]
enum Input<'a> {
    #[default]
    Inherited,
    Other,
    Document(usize),
    Text(Cow<'a, str>),
}

enum Redirect {
    Output,
    Input,
    Ignore,
    Document { strip_tabs: bool },
    HereString,
}

#[derive(Default)]
struct Line<'a> {
    segments: Vec<Segment<'a>>,
    documents: Vec<(usize, Cow<'a, str>, bool)>,
}

impl<'a> Line<'a> {
    fn redirect(
        &mut self,
        segment: &mut Segment<'a>,
        kind: Redirect,
        stdin: bool,
        target: Cow<'a, str>,
    ) {
        match kind {
            Redirect::Output => segment.outputs.push((segment.words.len(), target)),
            Redirect::Document { strip_tabs } => {
                if stdin {
                    segment.input = Input::Document(self.documents.len());
                }
                self.documents
                    .push((self.segments.len(), target, strip_tabs));
            }
            Redirect::HereString if stdin => segment.input = Input::Text(target),
            Redirect::Input if stdin => segment.input = Input::Other,
            _ => {}
        }
    }

    fn drain(&mut self, rest: &mut &'a str, visit: &mut impl FnMut(Segment<'a>)) {
        for (document, (index, delimiter, strip_tabs)) in self.documents.drain(..).enumerate() {
            let source = *rest;
            let mut length = 0;
            while !rest.is_empty() {
                let line = rest.split_once('\n').map_or(*rest, |(line, _)| line);
                let consumed = line.len() + usize::from(line.len() < rest.len());
                *rest = &rest[consumed..];
                let line = if strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                if line.trim_end_matches('\r') == delimiter {
                    break;
                }
                length += consumed;
            }
            let segment = &mut self.segments[index];
            if matches!(segment.input, Input::Document(id) if id == document) {
                segment.input = Input::Text(Cow::Borrowed(&source[..length]));
            }
        }
        for segment in self.segments.drain(..) {
            visit(segment);
        }
    }
}

pub(super) fn scan(mut rest: &str, mut visit: impl FnMut(Segment<'_>)) {
    let mut line = Line::default();
    while !rest.is_empty() {
        let start = rest;
        let powershell = powershell_word_syntax(start);
        let mut segment = Segment::default();
        loop {
            rest = rest.trim_start_matches([' ', '\t', '\r']);
            match rest.as_bytes().first() {
                None | Some(b'\n' | b';' | b'|') => break,
                Some(b'&') if !rest.starts_with("&>") => break,
                Some(b'(' | b')') if !powershell => break,
                Some(b'#') => {
                    rest = rest.find('\n').map_or("", |end| &rest[end..]);
                    break;
                }
                _ => {}
            }
            if let Some((kind, stdin, tail)) = redirect(rest) {
                rest = tail.trim_start_matches([' ', '\t']);
                if let Some((target, tail)) = word(rest, powershell) {
                    line.redirect(&mut segment, kind, stdin, target);
                    rest = tail;
                }
            } else if let Some((arg, tail)) = word(rest, powershell) {
                segment.words.push(arg);
                rest = tail;
            } else {
                break;
            }
        }
        segment.text = &start[..start.len() - rest.len()];
        segment.pipe = rest.starts_with('|') && !rest.starts_with("||");
        let end_of_line = rest.is_empty() || rest.starts_with('\n');
        if line.documents.is_empty() && line.segments.is_empty() {
            visit(segment);
        } else {
            line.segments.push(segment);
        }
        if !rest.is_empty() {
            let size = if rest.starts_with("&&") || rest.starts_with("||") || rest.starts_with("|&")
            {
                2
            } else {
                1
            };
            rest = &rest[size..];
        }
        if end_of_line {
            line.drain(&mut rest, &mut visit);
        }
    }
}

fn redirect(text: &str) -> Option<(Redirect, bool, &str)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let fd = &text[..digits];
    let operator = &text[digits..];
    for (prefix, kind) in [
        ("<<<", Redirect::HereString),
        ("<<-", Redirect::Document { strip_tabs: true }),
        ("<<", Redirect::Document { strip_tabs: false }),
        ("&>>", Redirect::Output),
        ("&>", Redirect::Output),
        (">>", Redirect::Output),
        (">|", Redirect::Output),
        (">", Redirect::Output),
        ("<>", Redirect::Input),
        ("<", Redirect::Input),
    ] {
        if let Some(mut tail) = operator.strip_prefix(prefix) {
            let duplicated = tail.starts_with('&');
            if duplicated {
                tail = &tail[1..];
            }
            let kind =
                if matches!(kind, Redirect::Output) && (duplicated || !matches!(fd, "" | "1")) {
                    Redirect::Ignore
                } else {
                    kind
                };
            return Some((kind, matches!(fd, "" | "0"), tail));
        }
    }
    None
}

fn boundary(byte: u8, powershell: bool) -> bool {
    matches!(
        byte,
        b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'<' | b'&' | b'|' | b';'
    ) || (!powershell && matches!(byte, b'(' | b')'))
}

fn powershell_word_syntax(command: &str) -> bool {
    let head = command
        .trim_start()
        .split_ascii_whitespace()
        .next()
        .unwrap_or_default();
    head.starts_with('[')
        || [
            "Set-Content",
            "Add-Content",
            "Out-File",
            "sc",
            "ac",
            "pwsh",
            "powershell",
        ]
        .iter()
        .any(|name| head.eq_ignore_ascii_case(name))
}

fn word(text: &str, powershell: bool) -> Option<(Cow<'_, str>, &str)> {
    let bytes = text.as_bytes();
    let mut first = bytes
        .iter()
        .position(|&b| {
            boundary(b, powershell)
                || matches!(b, b'\'' | b'"')
                || b == if powershell { 96 } else { b'\\' }
        })
        .unwrap_or(bytes.len());
    if first == bytes.len() || boundary(bytes[first], powershell) {
        return (first != 0).then(|| (Cow::Borrowed(&text[..first]), &text[first..]));
    }
    if bytes[first] == b'\'' && first > 0 && bytes[first - 1] == b'$' {
        first -= 1;
    }
    let mut out = text[..first].to_owned();
    let mut offset = first;
    let mut quote = 0;
    let mut ansi = false;
    let literal_backslash = powershell || windows_path(bytes);
    while let Some(&byte) = bytes.get(offset) {
        if quote == 0 && boundary(byte, powershell) {
            break;
        }
        if quote == 0 && bytes.get(offset..offset + 2) == Some(b"$'") {
            quote = b'\'';
            ansi = true;
            offset += 2;
            continue;
        }
        if ansi
            && byte == b'\\'
            && let Some(value) = ansi_escape(bytes.get(offset + 1).copied())
        {
            out.push(value);
            offset += 2;
            continue;
        }
        if matches!(byte, b'\'' | b'"') && (quote == 0 || byte == quote) {
            quote = if quote == 0 { byte } else { 0 };
            ansi = false;
            offset += 1;
            continue;
        }
        if powershell && byte == 96 && quote != b'\'' && offset + 1 < bytes.len() {
            offset += 1;
        } else if byte == b'\\' && quote != b'\'' && !literal_backslash {
            match bytes.get(offset + 1) {
                Some(b'\n') => {
                    offset += 2;
                    continue;
                }
                Some(next) if quote == 0 || matches!(next, b'$' | 96 | b'"' | b'\\') => {
                    offset += 1;
                }
                _ => {}
            }
        }
        let ch = text[offset..].chars().next()?;
        out.push(ch);
        offset += ch.len_utf8();
    }
    Some((Cow::Owned(out), &text[offset..]))
}

fn ansi_escape(byte: Option<u8>) -> Option<char> {
    match byte? {
        b'n' => Some('\n'),
        b'r' => Some('\r'),
        b't' => Some('\t'),
        b'\\' => Some('\\'),
        b'\'' => Some('\''),
        _ => None,
    }
}

fn windows_path(bytes: &[u8]) -> bool {
    let bytes = if matches!(bytes.first(), Some(b'\'' | b'"')) {
        &bytes[1..]
    } else {
        bytes
    };
    matches!(bytes, [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
        || bytes.starts_with(b"\\\\")
}
