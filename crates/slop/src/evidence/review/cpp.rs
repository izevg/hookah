use super::{HandlerBreadth, Token};

fn is_cpp_builtin_type_token(tok: &Token<'_>) -> bool {
    !tok.literal()
        && matches!(
            tok.spelling(),
            "bool"
                | "char"
                | "char8_t"
                | "char16_t"
                | "char32_t"
                | "wchar_t"
                | "short"
                | "int"
                | "long"
                | "signed"
                | "unsigned"
                | "float"
                | "double"
                | "void"
                | "_Bool"
        )
}

fn is_valid_cpp_builtin_type(parts: &[Token<'_>]) -> bool {
    if parts.is_empty() || parts.len() > 4 || !parts.iter().all(is_cpp_builtin_type_token) {
        return false;
    }
    let mut words: [&str; 4] = [""; 4];
    for (slot, tok) in words.iter_mut().zip(parts) {
        *slot = tok.spelling();
    }
    let slice = &mut words[..parts.len()];
    slice.sort_unstable();
    matches!(
        &*slice,
        ["bool"
            | "_Bool"
            | "char"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "wchar_t"
            | "short"
            | "int"
            | "long"
            | "signed"
            | "unsigned"
            | "float"
            | "double"
            | "void"]
            | ["char", "signed" | "unsigned"]
            | ["int", "long" | "short" | "signed" | "unsigned"]
            | ["long", "long" | "signed" | "unsigned"]
            | ["short", "signed" | "unsigned"]
            | ["double", "long"]
            | ["int", "long", "long" | "signed" | "unsigned"]
            | ["int", "short", "signed" | "unsigned"]
            | ["long", "long", "signed" | "unsigned"]
            | ["int", "long", "long", "signed" | "unsigned"]
    )
}

pub(super) fn handler<'a>(inner: &'a [Token<'_>]) -> (HandlerBreadth, Option<&'a str>) {
    if matches!(inner, [ellipsis] if ellipsis.is("...")) {
        return (HandlerBreadth::Broad, None);
    }
    let mut parts = inner;
    while parts.first().is_some_and(|t| {
        matches!(
            t.spelling(),
            "const" | "volatile" | "struct" | "class" | "enum"
        )
    }) {
        parts = &parts[1..];
    }

    let (parts, binding) = split_binding(parts);
    (breadth(parts), binding)
}

fn split_binding<'a, 's>(mut parts: &'a [Token<'s>]) -> (&'a [Token<'s>], Option<&'a str>) {
    let mut binding = None;
    if parts.len() >= 2 && parts.last().is_some_and(Token::ident) {
        let before = &parts[..parts.len() - 1];
        if before.last().is_some_and(|t| {
            t.ident()
                || is_cpp_builtin_type_token(t)
                || matches!(t.spelling(), "&" | "&&" | "*" | "const" | "volatile" | ">")
        }) {
            binding = parts.last().map(Token::spelling);
            parts = before;
        }
    }

    (parts, binding)
}

fn breadth(parts: &[Token<'_>]) -> HandlerBreadth {
    let type_end = parts
        .iter()
        .rposition(|t| !matches!(t.spelling(), "&" | "&&" | "*" | "const" | "volatile"))
        .map_or(0, |last| last + 1);
    let mut parts = &parts[..type_end];

    if is_valid_cpp_builtin_type(parts) {
        return HandlerBreadth::Specific;
    }
    if parts.first().is_some_and(|t| t.is("::")) {
        parts = &parts[1..];
    }

    let is_valid_path = parts.len() % 2 == 1
        && parts.iter().enumerate().all(|(idx, tok)| {
            if idx % 2 == 0 {
                tok.ident()
            } else {
                tok.is("::")
            }
        });
    if !is_valid_path {
        return HandlerBreadth::Unknown;
    }
    let is_broad = match parts {
        [kind] => kind.spelling() == "exception",
        [ns, _, kind] => ns.spelling() == "std" && kind.spelling() == "exception",
        _ => false,
    };
    if is_broad {
        HandlerBreadth::Broad
    } else {
        HandlerBreadth::Specific
    }
}
