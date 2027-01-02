use std::borrow::Cow;
use std::num::NonZeroUsize;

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
            let mut end = source.len();
            while !rest.is_empty() {
                let line_start = source.len() - rest.len();
                let (line, tail) = rest.split_once('\n').unwrap_or((*rest, ""));
                *rest = tail;
                let line = if strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                if line.trim_end_matches('\r') == delimiter {
                    end = line_start;
                    break;
                }
            }
            let segment = &mut self.segments[index];
            if matches!(segment.input, Input::Document(id) if id == document) {
                segment.input = Input::Text(Cow::Borrowed(&source[..end]));
            }
        }
        for segment in self.segments.drain(..) {
            visit(segment);
        }
    }
}

pub(super) fn scan(mut rest: &str, mut visit: impl FnMut(Segment<'_>)) {
    let mut line = Line::default();
    // Each segment consumes at least one byte, including its separator when needed.
    for _ in 0..rest.len() {
        if rest.is_empty() {
            break;
        }
        let (segment, tail) = line.segment(rest);
        rest = tail;
        let end_of_line = rest.is_empty() || rest.starts_with('\n');
        if line.documents.is_empty() && line.segments.is_empty() {
            visit(segment);
        } else {
            line.segments.push(segment);
        }
        if let Some(tail) = rest
            .strip_prefix("&&")
            .or_else(|| rest.strip_prefix("||"))
            .or_else(|| rest.strip_prefix("|&"))
            .or_else(|| rest.get(1..))
        {
            rest = tail;
        }
        if end_of_line {
            line.drain(&mut rest, &mut visit);
        }
    }
}

impl<'a> Line<'a> {
    fn segment(&mut self, start: &'a str) -> (Segment<'a>, &'a str) {
        let mut rest = start;
        let powershell = powershell_word_syntax(start);
        let mut segment = Segment::default();
        for _ in 0..start.len() {
            rest = rest.trim_start_matches([' ', '\t', '\r']);
            if rest.starts_with('#') {
                rest = rest.find('\n').map_or("", |end| &rest[end..]);
                break;
            }
            if let Some((kind, stdin, tail)) = redirect(rest) {
                rest = tail.trim_start_matches([' ', '\t']);
                if let Some((target, len)) = word(rest, powershell)
                    && let Some(tail) = rest.get(len.get()..)
                {
                    self.redirect(&mut segment, kind, stdin, target);
                    rest = tail;
                }
            } else if let Some((arg, len)) = word(rest, powershell)
                && let Some(tail) = rest.get(len.get()..)
            {
                segment.words.push(arg);
                rest = tail;
            } else {
                break;
            }
        }
        let consumed = start.len().saturating_sub(rest.len());
        segment.text = start.get(..consumed).unwrap_or_default();
        segment.pipe = rest.starts_with('|') && !rest.starts_with("||");
        (segment, rest)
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

fn word(text: &str, powershell: bool) -> Option<(Cow<'_, str>, NonZeroUsize)> {
    let bytes = text.as_bytes();
    let escape = if powershell { b'`' } else { b'\\' };
    let first = bytes
        .iter()
        .position(|&b| boundary(b, powershell) || matches!(b, b'\'' | b'"') || b == escape)
        .unwrap_or(bytes.len());
    if first == bytes.len() || boundary(bytes[first], powershell) {
        return NonZeroUsize::new(first).map(|len| (Cow::Borrowed(&text[..first]), len));
    }
    quoted_word(text, first, powershell)
}

fn quoted_word(text: &str, first: usize, powershell: bool) -> Option<(Cow<'_, str>, NonZeroUsize)> {
    let bytes = text.as_bytes();
    let first = if bytes[first] == b'\'' && first > 0 && bytes[first - 1] == b'$' {
        first - 1
    } else {
        first
    };
    let mut out = text[..first].to_owned();
    let mut rest = &text[first..];
    let mut syntax = WordSyntax {
        powershell,
        literal_backslash: powershell || windows_path(bytes),
        quote: 0,
        ansi: false,
    };
    for _ in 0..rest.len() {
        let Some(&byte) = rest.as_bytes().first() else {
            break;
        };
        if syntax.quote == 0 && boundary(byte, powershell) {
            break;
        }
        let (value, tail) = syntax.character(rest, byte)?;
        out.extend(value);
        rest = tail;
    }
    let consumed = text.len().saturating_sub(rest.len());
    NonZeroUsize::new(consumed).map(|len| (Cow::Owned(out), len))
}

struct WordSyntax {
    powershell: bool,
    literal_backslash: bool,
    quote: u8,
    ansi: bool,
}

impl WordSyntax {
    fn character<'a>(&mut self, rest: &'a str, byte: u8) -> Option<(Option<char>, &'a str)> {
        if self.quote == 0
            && let Some(after) = rest.strip_prefix("$'")
        {
            self.quote = b'\'';
            self.ansi = true;
            return Some((None, after));
        }
        if self.ansi
            && let Some(after) = rest.strip_prefix('\\')
            && let Some(value) = ansi_escape(after.as_bytes().first().copied())
        {
            return Some((Some(value), &after[1..]));
        }
        if matches!(byte, b'\'' | b'"') && (self.quote == 0 || byte == self.quote) {
            self.quote = if self.quote == 0 { byte } else { 0 };
            self.ansi = false;
            return Some((None, &rest[1..]));
        }
        self.escaped_character(rest)
    }

    fn escaped_character<'a>(&self, rest: &'a str) -> Option<(Option<char>, &'a str)> {
        let mut text = rest;
        if self.quote != b'\'' {
            if self.powershell {
                text = rest
                    .strip_prefix('`')
                    .filter(|tail| !tail.is_empty())
                    .unwrap_or(rest);
            } else if !self.literal_backslash
                && let Some(after) = rest.strip_prefix('\\')
            {
                match after.as_bytes().first() {
                    Some(b'\n') => return Some((None, &after[1..])),
                    Some(next) if self.quote == 0 || matches!(next, b'$' | b'`' | b'"' | b'\\') => {
                        text = after;
                    }
                    _ => {}
                }
            }
        }
        let ch = text.chars().next()?;
        Some((Some(ch), &text[ch.len_utf8()..]))
    }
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Scanned {
        words: Vec<String>,
        outputs: Vec<(usize, String)>,
        stdin: Option<String>,
        pipe: bool,
    }

    fn segments(command: &str) -> Vec<Scanned> {
        let mut out = Vec::new();
        scan(command, |segment| {
            out.push(Scanned {
                words: segment.words.iter().map(|w| w.to_string()).collect(),
                outputs: segment
                    .outputs
                    .iter()
                    .map(|(i, o)| (*i, o.to_string()))
                    .collect(),
                stdin: segment.stdin(Some("piped")).map(str::to_owned),
                pipe: segment.pipe,
            });
        });
        out
    }

    #[test]
    fn non_stdin_redirects_leave_inherited_stdin_intact() {
        let segs = segments("bash 3<<< 'ignored'");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].stdin.as_deref(), Some("piped"));

        let segs = segments("bash 3< other.txt");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].stdin.as_deref(), Some("piped"));

        let segs = segments("bash < other.txt");
        assert_eq!(segs[0].stdin, None);
    }

    #[test]
    fn splits_two_char_operators_and_tracks_pipes() {
        let segs = segments("a && b || c |& d; e");
        let words: Vec<Vec<&str>> = segs
            .iter()
            .map(|s| s.words.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(
            words,
            vec![vec!["a"], vec!["b"], vec!["c"], vec!["d"], vec!["e"]]
        );
        let pipes: Vec<bool> = segs.iter().map(|s| s.pipe).collect();
        assert_eq!(pipes, vec![false, false, true, false, false]);

        let segs = segments("echo hi &>a.rs");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].words, ["echo", "hi"]);
        assert_eq!(segs[0].outputs, [(2, "a.rs".to_owned())]);
    }

    #[test]
    fn parses_escapes_ansi_quotes_powershell_and_windows_paths() {
        let (value, len) = word(r"\ a.rs rest", false).unwrap();
        assert_eq!(value, " a.rs");
        assert_eq!(len.get(), 6);

        let (value, _) = word(r"a\nb", false).unwrap();
        assert_eq!(value, "anb");

        let (value, _) = word("a\\\nb.rs", false).unwrap();
        assert_eq!(value, "ab.rs");

        let (value, _) = word(r#""a\"b\\c\$d\`e\xf""#, false).unwrap();
        assert_eq!(value, "a\"b\\c$d`e\\xf");

        let (value, _) = word(r"$'a\nb\rc\td\\e\'f\z'", false).unwrap();
        assert_eq!(value, "a\nb\rc\td\\e'f\\z");

        let (value, _) = word("a` b.rs rest", true).unwrap();
        assert_eq!(value, "a b.rs");

        let (value, _) = word(r#""a`"b.rs""#, true).unwrap();
        assert_eq!(value, "a\"b.rs");

        let (value, _) = word("'a`b.rs'", true).unwrap();
        assert_eq!(value, "a`b.rs");

        let (value, _) = word("a`", true).unwrap();
        assert_eq!(value, "a`");

        let (value, _) = word(r#""a`b.rs""#, false).unwrap();
        assert_eq!(value, "a`b.rs");

        let (value, _) = word(r"C:\repo\a.rs", false).unwrap();
        assert_eq!(value, r"C:\repo\a.rs");

        let (value, _) = word(r#""C:\repo\a.rs""#, false).unwrap();
        assert_eq!(value, r"C:\repo\a.rs");

        let (value, _) = word(r"\\server\share\a.rs", false).unwrap();
        assert_eq!(value, r"\\server\share\a.rs");
    }
}
