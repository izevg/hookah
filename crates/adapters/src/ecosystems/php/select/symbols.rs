use std::{
    collections::{BTreeMap, BTreeSet},
    iter::Peekable,
    num::NonZeroUsize,
};

#[derive(Default)]
pub(super) struct Symbols {
    namespace: String,
    names: BTreeSet<String>,
    declarations: BTreeSet<String>,
    imports: BTreeMap<String, String>,
}

impl Symbols {
    pub fn read(text: &str) -> Self {
        let mut result = Self::default();
        let mut tokens = Words { text, php: false }.take(text.len()).peekable();
        let mut previous = "";
        while let Some(word) = tokens.next() {
            result.record(word, previous, &mut tokens);
            previous = word;
        }
        result
    }

    fn record<'a>(
        &mut self,
        word: &'a str,
        previous: &str,
        tokens: &mut Peekable<impl Iterator<Item = &'a str>>,
    ) {
        let normalized = word.trim_start_matches('\\').to_ascii_lowercase();
        match normalized.as_str() {
            "namespace" => {
                if let Some(namespace) = tokens.next_if(|name| name_word(name)) {
                    self.namespace = namespace.to_ascii_lowercase();
                }
            }
            "use" if tokens.peek().is_some_and(|token| import_name(token)) => self.import(tokens),
            "class" | "interface" | "trait" | "enum" if previous != "::" => {
                self.declare(tokens);
            }
            _ if name_word(word) && !word.ends_with('\\') => {
                self.names.insert(normalized);
            }
            _ => {}
        }
    }

    pub fn references(&self, source: &Self, fallback: &str) -> bool {
        let fallback = fallback.to_ascii_lowercase();
        let mut classes = source.declarations.iter().map(String::as_str).peekable();
        let fallback = classes.peek().is_none().then_some(fallback.as_str());
        classes.chain(fallback).any(|name| {
            let qualified = if source.namespace.is_empty() {
                name.to_string()
            } else {
                format!("{}\\{name}", source.namespace)
            };
            self.names.contains(&qualified)
                || (self.names.contains(name)
                    && self
                        .imports
                        .get(name)
                        .is_none_or(|import| import == &qualified))
        })
    }
    fn declare<'a>(&mut self, tokens: &mut Peekable<impl Iterator<Item = &'a str>>) {
        if let Some(name) =
            tokens.next_if(|name| name_word(name) && !matches!(*name, "extends" | "implements"))
        {
            self.declarations.insert(name.to_ascii_lowercase());
        }
    }

    fn import<'a>(&mut self, tokens: &mut Peekable<impl Iterator<Item = &'a str>>) {
        let mut prefix = "";
        while let Some(word) = tokens.next_if(|word| name_word(word)) {
            if word.ends_with('\\') && tokens.next_if_eq(&"{").is_some() {
                prefix = word;
                continue;
            }
            // Mixed grouped imports can contain function and const paths.
            if matches!(word, "function" | "const") {
                let _ = tokens.next_if(|word| name_word(word));
            } else {
                let imported = format!("{prefix}{word}")
                    .trim_start_matches('\\')
                    .to_ascii_lowercase();
                let short = word.rsplit('\\').next().unwrap_or(word);
                let alias = if tokens.next_if_eq(&"as").is_some() {
                    tokens.next_if(|word| name_word(word)).unwrap_or(short)
                } else {
                    short
                };
                self.imports
                    .insert(alias.to_ascii_lowercase(), imported.clone());
                self.names.insert(imported);
            }
            if tokens.next_if_eq(&",").is_none() {
                break;
            }
        }
    }
}

fn import_name(word: &str) -> bool {
    name_word(word) && !matches!(word, "function" | "const")
}

fn name_word(word: &str) -> bool {
    word.trim_start_matches('\\')
        .as_bytes()
        .first()
        .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_' || b >= 0x80)
}

struct Words<'a> {
    text: &'a str,
    php: bool,
}

impl<'a> Iterator for Words<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        // Each step consumes at least one byte. Bound each search for the next token.
        for _ in 0..self.text.len() {
            let text = self.text;
            let b = *text.as_bytes().first()?;
            if !self.php {
                self.open()?;
            } else if let Some(rest) = text.strip_prefix("?>") {
                self.php = false;
                self.text = rest;
            } else if let Some(rest) = after_line_comment(text) {
                self.text = rest;
            } else if let Some(rest) = text.strip_prefix("/*") {
                self.text = rest.find("*/").map_or("", |at| &rest[at + 2..]);
            } else if matches!(b, b'\'' | b'"' | b'\x60') {
                self.text = after_quote(text, b);
            } else if let Some(rest) = text.strip_prefix("<<<") {
                self.text = after_heredoc(rest);
            } else {
                let len = token_length(text, b)?;
                let (word, rest) = text.split_at_checked(len.get())?;
                self.text = rest;
                if !b.is_ascii_whitespace() {
                    return Some(word);
                }
            }
        }
        None
    }
}

impl Words<'_> {
    fn open(&mut self) -> Option<()> {
        let at = self.text.find("<?")?;
        let tag = &self.text[at..];
        let len = if tag
            .get(..5)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("<?php"))
            && tag.as_bytes().get(5).is_none_or(u8::is_ascii_whitespace)
        {
            5
        } else if tag.starts_with("<?=") {
            3
        } else {
            0
        };
        self.php = len > 0;
        self.text = &tag[len.max(2)..];
        Some(())
    }
}

fn after_line_comment(text: &str) -> Option<&str> {
    if !(text.starts_with("//") || text.starts_with('#') && !text.starts_with("#[")) {
        return None;
    }
    let line_end = text.find(['\n', '\r']).unwrap_or(text.len());
    let end = text[..line_end]
        .find("?>")
        .unwrap_or(line_end)
        .max(text.chars().next()?.len_utf8());
    Some(&text[end..])
}

fn after_quote(text: &str, quote: u8) -> &str {
    let rest = &text[1..];
    let mut escaped = false;
    let end = rest.as_bytes().iter().enumerate().find_map(|(at, &ch)| {
        let end = !escaped && ch == quote;
        escaped = !escaped && ch == b'\\';
        end.then_some(at + 1)
    });
    end.map_or("", |at| &rest[at..])
}

fn token_length(text: &str, first: u8) -> Option<NonZeroUsize> {
    NonZeroUsize::new(if name_word(text) || first == b'$' {
        text.as_bytes()
            .iter()
            .take_while(|&&ch| {
                ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'\\' | b'$') || ch >= 0x80
            })
            .count()
            .max(text.chars().next()?.len_utf8())
    } else if text.starts_with("::") {
        2
    } else {
        text.chars().next()?.len_utf8()
    })
}

fn after_heredoc(text: &str) -> &str {
    let Some((header, body)) = text.split_once('\n') else {
        return "";
    };
    let label = header.trim().trim_matches(['\'', '"']);
    if label.is_empty() {
        return body;
    }
    for line in body.split_inclusive('\n') {
        let line = line.trim_start_matches([' ', '\t']);
        if let Some(tail) = line.strip_prefix(label)
            && tail
                .as_bytes()
                .first()
                .is_none_or(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80))
        {
            return &text[text
                .substr_range(tail)
                .map_or(text.len(), |range| range.start)..];
        }
    }
    ""
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<&str> {
        Words { text, php: false }.take(text.len()).collect()
    }

    #[test]
    fn name_word_accepts_ascii_underscore_and_unicode_only() {
        assert!(name_word("Invoice"));
        assert!(name_word("_Helper"));
        assert!(name_word("Übung"));
        assert!(name_word("\\App\\Invoice"));
        assert!(!name_word("123"));
        assert!(!name_word("{"));
        assert!(!name_word(""));
    }

    #[test]
    fn symbols_read_handles_use_guards_class_const_anonymous_classes_and_trailing_slash() {
        let code = r"<?php
            use function Shop\Billing\format as fmt;
            $f = function () use ($x) {};
            $c = Foo::class instanceof Bar;
            class Invoice {}
            $a = new class extends Base {};
            $b = new class {};
            $d = Trailing\ Reference();
        ";
        let symbols = Symbols::read(code);
        assert_eq!(symbols.declarations, BTreeSet::from(["invoice".into()]));
        assert!(symbols.names.contains("shop\\billing\\format"));
        assert!(symbols.names.contains("use"));
        assert!(symbols.names.contains("reference"));
        assert!(!symbols.names.contains("trailing\\"));
        assert!(!symbols.names.contains("("));
        assert!(!symbols.names.contains(";"));
        assert!(symbols.imports.is_empty());
    }

    #[test]
    fn words_respect_php_tags_comments_attributes_strings_and_tokens() {
        assert_eq!(
            words(
                "class HtmlFake {} <?xml version='1.0'?> <?phpFake No; <?php class Real {} ?> TrailingFake"
            ),
            vec!["class", "Real", "{", "}"]
        );
        assert_eq!(
            words("<?php #[Route] # ignored\n /* comment */ $var_1 = Foo\\Übung::class;"),
            vec![
                "#",
                "[",
                "Route",
                "]",
                "$var_1",
                "=",
                "Foo\\Übung",
                "::",
                "class",
                ";"
            ]
        );
        assert_eq!(
            words(r"<?php $a = 'it\'s Fake'; $b = 'end\\'; $c = 'x'; Real;"),
            vec!["$a", "=", ";", "$b", "=", ";", "$c", "=", ";", "Real", ";"]
        );
    }

    #[test]
    fn words_advance_past_malformed_tags_blank_lines_and_line_comments() {
        let text = "<?phpFake No;<?php\n\n// comment?>outside<?php\r\n#[Route]\n# comment\nReal;";

        let tokens = words(text);

        assert_eq!(tokens, ["#", "[", "Route", "]", "Real", ";"]);
    }

    #[test]
    fn words_keep_unicode_identifier_bytes_together() {
        let text = "<?php A\u{c0};";

        let tokens = words(text);

        assert_eq!(tokens, ["A\u{c0}", ";"]);
    }

    #[test]
    fn after_heredoc_requires_a_non_identifier_terminator_boundary() {
        let heredoc = "'EOF'\nEOF2\nEOF_MORE\nEOFü\nFakeClass\n  EOF;\nRealClass;";
        assert_eq!(after_heredoc(heredoc), ";\nRealClass;");
        assert_eq!(
            words(&format!("<?php $x = <<<{heredoc}")),
            vec!["$x", "=", ";", "RealClass", ";"]
        );
    }
}
