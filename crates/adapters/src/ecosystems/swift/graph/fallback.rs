//! Read literal target declarations without evaluating Swift expressions.
use super::{Graph, Target};

type Chars<'a> = std::iter::Peekable<std::str::CharIndices<'a>>;

fn block_comment(chars: &mut Chars<'_>) {
    let mut star = false;
    for (_, c) in chars.by_ref() {
        if star && c == '/' {
            break;
        }
        star = c == '*';
    }
}

fn quoted_end(chars: &mut Chars<'_>) -> Option<usize> {
    let mut escaped = false;
    for (end, c) in chars.by_ref() {
        if c == '"' && !escaped {
            return Some(end);
        }
        escaped = c == '\\' && !escaped;
    }
    None
}

fn word_end(chars: &mut Chars<'_>, len: usize) -> usize {
    while chars
        .next_if(|(_, c)| c.is_alphanumeric() || *c == '_')
        .is_some()
    {}
    chars.peek().map_or(len, |(i, _)| *i)
}

fn comment(chars: &mut Chars<'_>) {
    if chars.next_if(|(_, c)| *c == '/').is_some() {
        chars.by_ref().find(|(_, c)| *c == '\n');
    } else if chars.next_if(|(_, c)| *c == '*').is_some() {
        block_comment(chars);
    }
}

fn tokens(source: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut chars = source.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        match ch {
            '/' => comment(&mut chars),
            '"' => {
                if let Some(end) = quoted_end(&mut chars) {
                    words.push(&source[start..=end]);
                }
            }
            c if c.is_alphanumeric() => {
                let end = word_end(&mut chars, source.len());
                words.push(&source[start..end]);
            }
            '(' | ')' | '[' | ']' | '.' | ',' | ':' => words.push(&source[start..=start]),
            _ => {}
        }
    }
    words
}

// Return the contents of the next balanced argument list or array.
fn group<'a>(words: &'a [&str]) -> Option<&'a [&'a str]> {
    let mut depth = 0usize;
    for (index, word) in words.iter().enumerate() {
        match *word {
            "(" | "[" => depth += 1,
            ")" | "]" => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return words.get(1..index);
                }
            }
            _ => {}
        }
    }
    None
}

fn string(word: &str) -> Option<&str> {
    word.strip_prefix('"')?.strip_suffix('"')
}

fn dependencies(words: &[&str]) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = words;
    while let Some((word, tail)) = rest.split_first() {
        rest = tail;
        if let Some(name) = string(word) {
            names.push(name.to_owned());
        } else if let [kind, "(", ..] = rest
            && *word == "."
        {
            let Some(args) = group(&rest[1..]) else { break };
            if matches!(*kind, "target" | "byName")
                && let ["name", ":", value, ..] = args
                && let Some(name) = string(value)
            {
                names.push(name.to_owned());
            }
            rest = &rest[3..][args.len()..];
        }
    }
    names
}

fn declaration(kind: &str, args: &[&str]) -> Option<Target> {
    let kind = match kind {
        "target" => "regular",
        "testTarget" => "test",
        "executableTarget" => "executable",
        "macro" | "plugin" => kind,
        _ => return None,
    };
    let ["name", ":", name, ..] = args else {
        return None;
    };
    let path = args
        .windows(3)
        .find(|w| w[0] == "path" && w[1] == ":")
        .and_then(|w| string(w[2]));
    let deps = args
        .windows(3)
        .position(|w| w == ["dependencies", ":", "["])
        .and_then(|i| group(&args[i + 2..]))
        .map(dependencies)
        .unwrap_or_default();
    Target::new(string(name)?, kind, path, deps)
}

pub(super) fn parse(text: &str) -> Graph {
    let words = tokens(text);
    let mut targets = Vec::new();
    let mut rest = words.as_slice();
    while let Some((word, tail)) = rest.split_first() {
        rest = tail;
        if *word == "."
            && let [kind, "(", ..] = rest
            && let Some(args) = group(&rest[1..])
            && let Some(target) = declaration(kind, args)
        {
            targets.push(target);
            rest = &rest[3..][args.len()..];
        }
    }
    Graph { targets }
}
