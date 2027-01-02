mod brace;
mod cpp;
mod csharp;
mod php;
mod python;
mod swift;
mod types;

pub(crate) use cpp::unsplice_cpp;
pub use types::Language;
pub(super) use types::{Comment, Lexed, Token};
use types::{Scanner, TokenClass, symbol_class, word_class};

#[cfg(test)]
pub(super) fn lex(source: &str, language: Language) -> Lexed<'_> {
    lex_jsx(source, language, false)
}

pub(super) fn lex_jsx(source: &str, language: Language, jsx: bool) -> Lexed<'_> {
    match language {
        Language::Cpp => cpp::lex(source),
        Language::CSharp => csharp::lex(source),
        Language::Swift => swift::lex(source),
        Language::Python => python::lex(source),
        Language::Php => php::lex(source),
        _ => brace::lex(source, language, jsx),
    }
}

fn word_len(input: &str) -> usize {
    input
        .char_indices()
        .find(|&(_, c)| {
            !(c == '_' || c == '$' || c.is_alphanumeric() || ('\u{300}'..='\u{36f}').contains(&c))
        })
        .map_or(input.len(), |(offset, _)| offset)
}

fn number_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    for (end, &byte) in bytes.iter().enumerate().skip(1) {
        let previous = bytes[end - 1];
        if byte.is_ascii_alphanumeric()
            || byte == b'_'
            || (byte == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit))
            || (matches!(byte, b'+' | b'-') && matches!(previous, b'e' | b'E' | b'p' | b'P'))
        {
            continue;
        }
        return end;
    }
    bytes.len().max(1)
}

fn symbol(input: &str) -> &str {
    // Each prefix lists its longest spellings first.
    const OPERATORS: [&[&str]; 128] = {
        let mut ops: [&[&str]; 128] = [&[]; 128];
        ops[b'!' as usize] = &["!==", "!="];
        ops[b'%' as usize] = &["%="];
        ops[b'&' as usize] = &["&&=", "&&", "&="];
        ops[b'*' as usize] = &["**=", "*=", "**"];
        ops[b'+' as usize] = &["++", "+="];
        ops[b'-' as usize] = &["->", "--", "-="];
        ops[b'.' as usize] = &["...", "..=", ".."];
        ops[b'/' as usize] = &["/=", "//"];
        ops[b':' as usize] = &["::", ":="];
        ops[b'<' as usize] = &["<<=", "<=", "<<"];
        ops[b'=' as usize] = &["===", "=>", "=="];
        ops[b'>' as usize] = &[">>>=", ">>=", ">>>", ">=", ">>"];
        ops[b'?' as usize] = &["??=", "?.", "??"];
        ops[b'^' as usize] = &["^="];
        ops[b'|' as usize] = &["||=", "||", "|="];

        ops
    };
    let candidates = input
        .as_bytes()
        .first()
        .and_then(|&b| OPERATORS.get(usize::from(b)))
        .copied()
        .unwrap_or_default();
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
    fn words_stop_at_punctuation_on_utf8_boundaries() {
        for (input, word) in [
            ("$café_2!", "$café_2"),
            ("e\u{300}\u{36f}→", "e\u{300}\u{36f}"),
            ("e\u{2ff}", "e"),
            ("e\u{370}", "e\u{370}"),
            ("e\u{37e}", "e"),
            ("→name", ""),
            ("name", "name"),
        ] {
            assert_eq!(word_len(input), word.len(), "{input:?}");
        }
    }

    #[test]
    fn numbers_handle_separators_exponents_and_member_access() {
        for (input, number) in [
            ("0xFF_FFu32 + 1", "0xFF_FFu32"),
            ("10.25E-3+1", "10.25E-3"),
            ("6e+2.thing", "6e+2"),
            ("0x1p-4", "0x1p-4"),
            ("0x1P+7", "0x1P+7"),
            ("12..15", "12"),
            ("3.", "3"),
            ("42", "42"),
        ] {
            assert_eq!(number_len(input), number.len(), "{input:?}");
        }
    }

    #[test]
    fn symbols_choose_the_longest_operator_or_one_unicode_scalar() {
        for operator in [
            "!==", "!=", "%=", "&&=", "&&", "&=", "**=", "*=", "**", "++", "+=", "->", "--", "-=",
            "...", "..=", "..", "/=", "//", "::", ":=", "<<=", "<=", "<<", "===", "=>", "==",
            ">>>=", ">>=", ">>>", ">=", ">>", "??=", "?.", "??", "^=", "||=", "||", "|=", "!", "→",
        ] {
            assert_eq!(symbol(&format!("{operator}xyz")), operator);
        }
    }

    #[test]
    fn quoted_strings_handle_escapes_newlines_and_eof() {
        for (input, delimiter, multiline, expected, closed) in [
            (r#""a\"b\\"rest"#, "\"", false, r#""a\"b\\""#, true),
            ("'a\\\nb' more", "'", false, "'a\\\nb'", true),
            ("'a\nb'", "'", false, "'a", false),
            ("'''a\n''b'''!", "'''", true, "'''a\n''b'''", true),
            ("\"é\\", "\"", false, "\"é\\", false),
        ] {
            assert_eq!(
                quoted(input, delimiter, multiline),
                (expected.len(), closed)
            );
        }
    }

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

    #[test]
    fn lex_jsx_dispatches_cpp_to_native_cpp_scanner() {
        let source = r#"auto s = R"tag(// inside raw)tag"; auto n = 1'000'000;"#;

        let lexed = lex(source, Language::Cpp);

        assert!(!lexed.incomplete);
        assert!(lexed.comments.is_empty());
        assert_eq!(
            lexed
                .tokens
                .iter()
                .filter(|t| t.literal())
                .map(|t| t.text)
                .collect::<Vec<_>>(),
            [r#"R"tag(// inside raw)tag""#, "1'000'000"]
        );
    }
}
