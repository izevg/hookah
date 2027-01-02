use crate::evidence::review::{brace_init, call, trim_semicolons, word};
use crate::evidence::{PlaceholderKind, PlaceholderSite};
use crate::lexer::{Language, Token};
use crate::structure::{Delimiters, is};

pub(crate) fn sole_body(tokens: &[Token<'_>], language: Language) -> Option<PlaceholderSite> {
    let tokens = trim_semicolons(tokens);
    let (head, expression) = tokens.split_first()?;
    let kind = match language {
        Language::Swift => swift_failure(tokens)?,
        Language::Python if head.is("raise") => python_not_implemented(expression)?,
        Language::Node | Language::Java | Language::Php | Language::CSharp
            if word(head, "throw", language) =>
        {
            thrown_exception(expression, language)?
        }
        Language::Cpp if head.is("throw") => cpp_exception(expression)?,
        _ => return None,
    };
    Some(site(head, kind))
}

fn swift_failure(tokens: &[Token<'_>]) -> Option<PlaceholderKind> {
    let (callee, _) = call(tokens)?;
    let name = match callee {
        [name] => name,
        [module, dot, name] if module.is("Swift") && dot.is(".") => name,
        _ => return None,
    };
    if !matches!(name.text, "fatalError" | "preconditionFailure") {
        return None;
    }
    Some(PlaceholderKind::UnsupportedOperation)
}

fn python_not_implemented(expression: &[Token<'_>]) -> Option<PlaceholderKind> {
    let name = call(expression).map_or(expression, |(callee, _)| callee);
    if !matches!(name, [name] if name.is("NotImplementedError")) {
        return None;
    }
    Some(PlaceholderKind::PythonNotImplemented)
}

fn thrown_exception(expression: &[Token<'_>], language: Language) -> Option<PlaceholderKind> {
    let (new, expression) = expression.split_first()?;
    let (callee, _) = call(expression)?;
    if !word(new, "new", language) || !unsupported_operation(callee, language) {
        return None;
    }
    Some(PlaceholderKind::UnsupportedOperation)
}

fn cpp_exception(expression: &[Token<'_>]) -> Option<PlaceholderKind> {
    let (callee, _) = call(expression).or_else(|| brace_init(expression))?;
    if !matches!(callee, [name] if name.is("UnsupportedOperationException"))
        && !matches!(
            callee,
            [.., sep, name] if sep.is("::") && name.is("UnsupportedOperationException")
        )
    {
        return None;
    }
    Some(PlaceholderKind::UnsupportedOperation)
}

fn unsupported_operation(name: &[Token<'_>], language: Language) -> bool {
    if language == Language::CSharp {
        return super::review::csharp::system_type(name, "NotImplementedException");
    }
    let spelling = "UnsupportedOperationException";
    match name {
        [name] => word(name, spelling, language),
        [slash, name] if language == Language::Php => {
            slash.is("\\") && word(name, spelling, language)
        }
        [java, dot, lang, next, name] if language == Language::Java => {
            [java, dot, lang, next, name]
                .into_iter()
                .zip(["java", ".", "lang", ".", spelling])
                .all(|(token, part)| token.is(part))
        }
        _ => false,
    }
}

pub(crate) fn rust_macros(tokens: &[Token<'_>], pairs: &Delimiters) -> Vec<PlaceholderSite> {
    let mut sites = Vec::new();
    let mut skip_until = 0;
    for (at, token) in tokens.iter().enumerate() {
        if at < skip_until {
            continue;
        }
        let group = attribute_or_macro(tokens, at);
        if let Some(group) = group {
            let Some(end) = pairs.partner(group) else {
                break;
            };
            let kind = match token.text {
                "todo" => Some(PlaceholderKind::RustTodo),
                "unimplemented" => Some(PlaceholderKind::RustUnimplemented),
                _ => None,
            };
            if let Some(kind) = kind
                && standard_spelling(tokens, at)
            {
                sites.push(site(token, kind));
            }
            skip_until = end.saturating_add(1);
        }
    }
    sites
}

fn attribute_or_macro(tokens: &[Token<'_>], at: usize) -> Option<usize> {
    let token = &tokens[at];
    if token.is("#") {
        let bracket = at + 1 + usize::from(is(tokens, at + 1, "!"));
        is(tokens, bracket, "[").then_some(bracket)
    } else if token.ident() || token.is("macro_rules") {
        macro_group(tokens, at)
    } else {
        None
    }
}

fn macro_group(tokens: &[Token<'_>], at: usize) -> Option<usize> {
    if !is(tokens, at + 1, "!") {
        return None;
    }
    let open = at + if is(tokens, at, "macro_rules") { 3 } else { 2 };
    ["(", "[", "{"]
        .iter()
        .any(|text| is(tokens, open, text))
        .then_some(open)
}

fn standard_spelling(tokens: &[Token<'_>], at: usize) -> bool {
    let Some(prior) = at.checked_sub(1) else {
        return true;
    };
    if !is(tokens, prior, "::") {
        return true;
    }
    prior.checked_sub(1).is_some_and(|prefix| {
        matches!(tokens[prefix].text, "std" | "core")
            && prefix.checked_sub(2).is_none_or(|before| {
                let root = &tokens[before];
                let path = root.ident() || matches!(root.text, "crate" | "self" | "super" | "Self");
                !path || !is(tokens, before + 1, "::")
            })
    })
}

fn site(token: &Token<'_>, kind: PlaceholderKind) -> PlaceholderSite {
    PlaceholderSite {
        line: token.line,
        start_byte: token.start_byte,
        kind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    #[test]
    fn qualified_failures_require_the_language_specific_namespace_and_operation() {
        use PlaceholderKind::{PythonNotImplemented, UnsupportedOperation};
        let cases = [
            (
                Language::Java,
                "throw new java.lang.UnsupportedOperationException();",
                Some(UnsupportedOperation),
            ),
            (
                Language::Java,
                "throw new java.util.UnsupportedOperationException();",
                None,
            ),
            (
                Language::Node,
                "throw new java.lang.UnsupportedOperationException();",
                None,
            ),
            (
                Language::Swift,
                "Swift.preconditionFailure(\"todo\")",
                Some(UnsupportedOperation),
            ),
            (Language::Swift, "Library.preconditionFailure()", None),
            (Language::Swift, "Swift + fatalError()", None),
            (Language::Swift, "Swift.log()", None),
            (
                Language::Cpp,
                "throw app::UnsupportedOperationException{};",
                Some(UnsupportedOperation),
            ),
            (
                Language::Cpp,
                "throw app.UnsupportedOperationException{};",
                None,
            ),
            (Language::Cpp, "throw app::Error{};", None),
            (
                Language::Python,
                "raise NotImplementedError",
                Some(PythonNotImplemented),
            ),
            (Language::Python, "raise other.NotImplementedError()", None),
        ];

        let observed = cases.map(|(language, source, _)| {
            let tokens = lex(source, language);
            sole_body(&tokens.tokens, language).map(|site| site.kind)
        });

        assert_eq!(observed, cases.map(|(_, _, expected)| expected));
    }

    #[test]
    fn cpp_unsupported_operation_is_a_placeholder_only_when_thrown() {
        let thrown = lex("throw UnsupportedOperationException{};", Language::Cpp);
        let returned = lex("return UnsupportedOperationException{};", Language::Cpp);

        let thrown_kind = sole_body(&thrown.tokens, Language::Cpp).map(|site| site.kind);
        let returned_site = sole_body(&returned.tokens, Language::Cpp);

        assert_eq!(thrown_kind, Some(PlaceholderKind::UnsupportedOperation));
        assert!(returned_site.is_none());
    }
}
