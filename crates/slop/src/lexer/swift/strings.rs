use super::{Scanner, TokenClass, code};

pub(super) fn scan(scanner: &mut Scanner<'_>, depth: usize) -> bool {
    let input = scanner.rest();
    let start = input.trim_start_matches('#');
    if !start.starts_with('"') {
        return false;
    }
    let hashes = &input[..input.len() - start.len()];
    let quotes = if start.starts_with("\"\"\"") {
        "\"\"\""
    } else {
        "\""
    };
    chunks(scanner, depth, &start[quotes.len()..], hashes, quotes);
    true
}

fn chunks<'a>(
    scanner: &mut Scanner<'a>,
    depth: usize,
    mut rest: &'a str,
    hashes: &str,
    quotes: &str,
) {
    while let Some(ch) = rest.chars().next() {
        if let Some(after) = rest
            .strip_prefix(quotes)
            .and_then(|s| s.strip_prefix(hashes))
        {
            scanner.token(scanner.rest().len() - after.len(), TokenClass::LITERAL);
            return;
        }
        if ch == '\n' && quotes == "\"" {
            break;
        }
        rest = &rest[ch.len_utf8()..];
        if ch == '\\'
            && let Some(escape) = rest.strip_prefix(hashes)
        {
            if escape.starts_with('(') {
                if depth == 64 {
                    rest = "";
                    break;
                }
                scanner.token(scanner.rest().len() - escape.len(), TokenClass::LITERAL);
                code(scanner, depth + 1);
                rest = scanner.rest();
            } else {
                let mut chars = escape.chars();
                chars.next();
                rest = chars.as_str();
            }
        }
    }
    scanner.lexed.incomplete = true;
    if scanner.rest().len() != rest.len() {
        scanner.token(scanner.rest().len() - rest.len(), TokenClass::LITERAL);
    }
}
