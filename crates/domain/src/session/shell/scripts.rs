#[derive(Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Identifier(&'a str),
    Literal(&'a str),
    Character(u8),
}

use Token::{Character, Identifier, Literal};

#[derive(Clone, Copy)]
enum Destination {
    First,
    Second,
    WriteMode,
    PathReceiver,
}

pub(super) fn writes(language: &str, body: &str, found: &mut dyn FnMut(&str)) {
    let mut tokens = lex(body, language).peekable();
    let mut previous = None;
    let mut calls = Vec::new();
    while let Some(token) = tokens.next() {
        match token {
            Character(b'(') => {
                let rule = if let Some(Identifier(name)) = previous {
                    destination(language, name)
                } else {
                    None
                };
                if let Some(call) = calls.last_mut() {
                    record(call, token);
                }
                calls.push(Call {
                    rule,
                    ..Call::default()
                });
            }
            Character(b')') => {
                if let Some(call) = calls.pop() {
                    finish(call, tokens.peek().copied(), found);
                }
            }
            token => {
                if let Some(call) = calls.last_mut() {
                    record(call, token);
                }
            }
        }
        previous = Some(token);
    }
}

fn destination(language: &str, name: &str) -> Option<Destination> {
    use Destination::*;
    match language {
        "python" | "python2" | "python3" => python_destination(name),
        "php" => match name {
            "file_put_contents" | "fwrite" => Some(First),
            "fopen" => Some(WriteMode),
            _ => None,
        },
        "ruby" => match name {
            "File.write" | "File.binwrite" | "IO.write" => Some(First),
            "File.open" => Some(WriteMode),
            _ => None,
        },
        "powershell" => powershell_destination(name),
        _ => javascript_destination(name),
    }
}

fn javascript_destination(name: &str) -> Option<Destination> {
    match name.rsplit('.').next()? {
        "writeFileSync" | "writeFile" | "appendFileSync" | "appendFile" | "createWriteStream"
        | "writeTextFile" | "writeTextFileSync" => Some(Destination::First),
        _ if name == "Bun.write" => Some(Destination::First),
        _ => None,
    }
}

fn python_destination(name: &str) -> Option<Destination> {
    match name {
        "open" | "builtins.open" | "io.open" => Some(Destination::WriteMode),
        "Path" | "pathlib.Path" => Some(Destination::PathReceiver),
        "shutil.copy" | "shutil.copy2" | "shutil.copyfile" | "shutil.move" | "os.replace"
        | "os.rename" => Some(Destination::Second),
        _ => None,
    }
}

fn powershell_destination(name: &str) -> Option<Destination> {
    let (class, method) = name.split_once("::")?;
    (["[IO.File]", "[System.IO.File]"]
        .iter()
        .any(|ty| class.eq_ignore_ascii_case(ty))
        && ["WriteAllText", "AppendAllText"]
            .iter()
            .any(|m| method.eq_ignore_ascii_case(m)))
    .then_some(Destination::First)
}

#[derive(Default)]
struct Call<'a> {
    rule: Option<Destination>,
    first: Option<&'a str>,
    second: Option<&'a str>,
    mode: Option<&'a str>,
    index: usize,
    current: Argument<'a>,
}

#[derive(Default)]
enum Argument<'a> {
    #[default]
    Empty,
    Key(&'a str),
    Assignment(&'a str),
    Value(Option<&'a str>, &'a str),
    Expression,
}

fn record<'a>(call: &mut Call<'a>, token: Token<'a>) {
    if call.rule.is_none() {
        return;
    }
    if token == Character(b',') {
        advance(call);
        return;
    }
    call.current = match (&call.current, token) {
        (Argument::Empty, Literal(value)) => Argument::Value(None, value),
        (Argument::Empty, Identifier(key)) => Argument::Key(key),
        (Argument::Key(key), Character(b'=')) => Argument::Assignment(key),
        (Argument::Assignment(key), Literal(value)) => Argument::Value(Some(key), value),
        _ => Argument::Expression,
    };
}

fn advance(call: &mut Call<'_>) {
    if let Argument::Value(key, value) = std::mem::take(&mut call.current) {
        match (key, call.index) {
            (Some("mode"), _) => call.mode = Some(value),
            (Some("file"), _) | (None, 0) => call.first = Some(value),
            (Some("dst"), _) | (None, 1) => call.second = Some(value),
            _ => {}
        }
    }
    call.index += 1;
}

fn finish(mut call: Call<'_>, next: Option<Token<'_>>, found: &mut dyn FnMut(&str)) {
    advance(&mut call);
    let path = match call.rule {
        Some(Destination::First) => call.first,
        Some(Destination::Second) => call.second,
        Some(Destination::WriteMode) if call.mode.or(call.second).is_some_and(write_mode) => {
            call.first
        }
        Some(Destination::PathReceiver)
            if matches!(
                next,
                Some(Identifier(".write_text" | ".write_bytes" | ".write"))
            ) =>
        {
            call.first
        }
        _ => None,
    };
    if let Some(path) = path {
        if let Some(path) = path.strip_prefix(".\\") {
            found(&path.replace('\\', "/"));
        } else {
            found(path);
        }
    }
}

fn write_mode(mode: &str) -> bool {
    let mut flags = mode.bytes();
    match flags.next() {
        Some(b'w' | b'a' | b'x' | b'c') => flags.all(|b| b"b+t".contains(&b)),
        Some(b'r') => mode.contains('+') && flags.all(|b| b"b+t".contains(&b)),
        _ => false,
    }
}

fn lex<'a>(mut body: &'a str, language: &str) -> impl Iterator<Item = Token<'a>> {
    let python = matches!(language, "python" | "python2" | "python3");
    let powershell = language == "powershell";
    let slash_comments = matches!(language, "node" | "bun" | "deno" | "php");
    std::iter::from_fn(move || {
        loop {
            body = body.trim_start();
            let byte = *body.as_bytes().first()?;
            if byte == b'#' || (slash_comments && body.starts_with("//")) {
                body = body.split_once('\n').map_or("", |(_, tail)| tail);
            } else if slash_comments && let Some(comment) = body.strip_prefix("/*") {
                body = comment.split_once("*/").map_or("", |(_, tail)| tail);
            } else if let Some((start, quote, raw)) = literal_start(body, python) {
                let (value, tail) = literal(start, quote, powershell, raw);
                body = tail;
                return Some(value.map_or(Character(quote), Literal));
            } else if identifier_byte(byte) {
                let end = body.bytes().take_while(|&b| identifier_byte(b)).count();
                let (name, tail) = body.split_at(end);
                body = tail;
                return Some(Identifier(name));
            } else {
                body = &body[body.chars().next()?.len_utf8()..];
                return Some(Character(byte));
            }
        }
    })
}

fn literal_start(body: &str, python: bool) -> Option<(&str, u8, bool)> {
    match body.as_bytes() {
        [prefix, quote @ (b'\'' | b'"'), ..] if python && b"rRbBuU".contains(prefix) => {
            Some((&body[1..], *quote, prefix.eq_ignore_ascii_case(&b'r')))
        }
        [quote @ (b'\'' | b'"' | 96), ..] => Some((body, *quote, false)),
        _ => None,
    }
}

fn identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'[' | b']' | b':')
}

fn literal(body: &str, quote: u8, powershell: bool, raw: bool) -> (Option<&str>, &str) {
    let bytes = body.as_bytes();
    let triple = quote != b'`' && bytes.get(..3) == Some(&[quote; 3]);
    let width = if triple { 3 } else { 1 };
    let delim = &bytes[..width];
    let mut rest = &bytes[width..];
    let mut escaped = false;
    let escape = match (powershell, quote) {
        (false, _) => Some(b'\\'),
        (true, b'"') => Some(b'`'),
        (true, _) => None,
    };
    while let Some(&byte) = rest.first() {
        if Some(byte) == escape {
            escaped |= !raw;
            rest = rest.get(2..).unwrap_or_default();
        } else if let Some(after) = rest.strip_prefix(delim) {
            let end = body.len() - rest.len();
            let value = &body[width..end];
            let tail = &body[body.len() - after.len()..];
            // Escaped or interpolated paths need a language-specific evaluator.
            return ((!escaped && !value.contains("${")).then_some(value), tail);
        } else {
            rest = &rest[1..];
        }
    }
    (None, "")
}

#[cfg(test)]
mod tests {
    use super::writes;

    fn targets(language: &str, body: &str) -> Vec<String> {
        let mut found = Vec::new();
        writes(language, body, &mut |path| found.push(path.to_owned()));
        found
    }

    #[test]
    fn resolves_ruby_powershell_and_python_receiver_writes() {
        assert_eq!(targets("ruby", "File.write('a.rs', 'hi')"), ["a.rs"]);
        assert_eq!(targets("ruby", "File.binwrite('a.rs', 'hi')"), ["a.rs"]);
        assert_eq!(targets("ruby", "IO.write('a.rs', 'hi')"), ["a.rs"]);
        assert!(targets("powershell", "[IO.File]::ReadAllText('a.rs')").is_empty());
        assert!(targets("powershell", "[Other]::WriteAllText('a.rs', 'x')").is_empty());
        assert!(targets("python3", "Path('a.rs').read_text()").is_empty());
    }

    #[test]
    fn enforces_write_modes_for_open() {
        assert!(targets("python3", "open('a.rs', 'r')").is_empty());
        assert!(targets("python3", "open('a.rs', 'r+z')").is_empty());
        assert_eq!(targets("python3", "open('a.rs', 'r+b')"), ["a.rs"]);
        assert_eq!(targets("python3", "open('a.rs', 'wb')"), ["a.rs"]);
    }

    #[test]
    fn handles_triple_quotes_escapes_and_interpolation_in_literals() {
        assert_eq!(targets("python3", "open('''a'b.rs''', 'w')"), ["a'b.rs"]);
        assert!(targets("python3", r"open('a\nb.rs', 'w')").is_empty());
        assert_eq!(
            targets("python3", r"open(r'C:\repo\a.rs', 'w')"),
            [r"C:\repo\a.rs"]
        );

        assert_eq!(targets("node", "fs.writeFile(`a.rs`, 'x')"), ["a.rs"]);
        assert!(targets("node", "fs.writeFile(```a.rs```, 'x')").is_empty());
        assert!(targets("node", "fs.writeFile(`a${x}.rs`, 'x')").is_empty());

        assert_eq!(
            targets("powershell", r#"[IO.File]::WriteAllText("a.rs", "x")"#),
            ["a.rs"]
        );
        assert!(targets("powershell", r#"[IO.File]::WriteAllText("a`nb.rs", "x")"#).is_empty());
        assert_eq!(
            targets("powershell", r"[IO.File]::WriteAllText('a`b.rs', 'x')"),
            ["a`b.rs"]
        );
    }
}
