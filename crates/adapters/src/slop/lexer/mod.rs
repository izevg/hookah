mod brace;
mod python;
mod types;

pub(super) use types::{Comment, Language, Lexed, Token};
use types::{Scanner, TokenClass, symbol_class, word_class};

#[cfg(test)]
pub(super) fn lex(source: &str, language: Language) -> Lexed<'_> {
    lex_jsx(source, language, false)
}

pub(super) fn lex_jsx(source: &str, language: Language, jsx: bool) -> Lexed<'_> {
    match language {
        Language::Python => python::lex(source),
        _ => brace::lex(source, language, jsx),
    }
}

fn word_len(input: &str) -> usize {
    input
        .char_indices()
        .find(|&(_, c)| {
            !(c == '_'
                || c == '$'
                || c.is_alphanumeric()
                || (c as u32 >= 0x300 && c as u32 <= 0x36f))
        })
        .map_or(input.len(), |(offset, _)| offset)
}

fn number_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    let mut end = 1;
    while let Some(&byte) = bytes.get(end) {
        let previous = bytes[end - 1];
        if byte.is_ascii_alphanumeric()
            || byte == b'_'
            || (byte == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit))
            || (matches!(byte, b'+' | b'-') && matches!(previous, b'e' | b'E' | b'p' | b'P'))
        {
            end += 1;
        } else {
            break;
        }
    }
    end
}

fn symbol(input: &str) -> &str {
    let candidates: &[&str] = match input.as_bytes().first() {
        Some(b'!') => &["!==", "!="],
        Some(b'%') => &["%="],
        Some(b'&') => &["&&=", "&&", "&="],
        Some(b'*') => &["**=", "*=", "**"],
        Some(b'+') => &["++", "+="],
        Some(b'-') => &["->", "--", "-="],
        Some(b'.') => &["...", "..=", ".."],
        Some(b'/') => &["/=", "//"],
        Some(b':') => &["::", ":="],
        Some(b'<') => &["<<=", "<=", "<<"],
        Some(b'=') => &["===", "=>", "=="],
        Some(b'>') => &[">>>=", ">>=", ">>>", ">=", ">>"],
        Some(b'?') => &["??=", "?.", "??"],
        Some(b'^') => &["^="],
        Some(b'|') => &["||=", "||", "|="],
        _ => &[],
    };
    candidates
        .iter()
        .copied()
        .find(|op| input.starts_with(op))
        .unwrap_or_else(|| &input[..input.chars().next().map_or(0, char::len_utf8)])
}

fn quoted(input: &str, delimiter: &str, multiline: bool) -> (usize, bool) {
    let mut escaped = false;
    for (index, byte) in input
        .as_bytes()
        .iter()
        .copied()
        .enumerate()
        .skip(delimiter.len())
    {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if input.as_bytes()[index..].starts_with(delimiter.as_bytes()) {
            return (index + delimiter.len(), true);
        } else if byte == b'\n' && !multiline {
            return (index, false);
        }
    }
    (input.len(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brace_literals_keep_comment_markers_out_of_comments() {
        let node = lex(
            r#"let a = /[//]/g; let b = n / 2; let c = `a ${{x: `b ${2}`}.x}`; // real"#,
            Language::Node,
        );
        assert!(!node.incomplete);
        assert_eq!(node.comments.len(), 1);
        assert!(node.tokens.iter().any(|t| t.is("/")));
        let rust = lex(
            r##"fn f<'a>(v: &'a str) { let _ = (r#"/* x */"#, br#"//"#, b'x', '\n'); /* outer /* nested */ end */ }"##,
            Language::Rust,
        );
        assert!(!rust.incomplete);
        assert_eq!(rust.comments.len(), 1);
        assert_eq!(rust.tokens.iter().filter(|t| t.literal()).count(), 4);
    }

    #[test]
    fn recognizes_python_docstrings_and_prefixed_strings() {
        let source = concat!(
            "r\"\"\"Module # docs\"\"\"\n",
            "class C:\n    '''Class docs'''\n",
            "    def m(self): \"Method docs\"; return f\"{ {'key': '#'} }\"\n",
            "text = r'# still a string'  # genuine\n",
        );
        let lexed = lex(source, Language::Python);
        assert!(!lexed.incomplete);
        assert_eq!(lexed.comments.iter().filter(|c| c.doc).count(), 3);
        assert_eq!(lexed.comments.iter().filter(|c| !c.doc).count(), 1);
        assert_eq!(lexed.sloc(), 3);
    }
}
