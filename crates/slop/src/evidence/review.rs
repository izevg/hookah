pub(super) mod csharp;

use crate::lexer::{Language, Token};

use hookah_domain::slop::{BodyShape, DecisionKind, DecisionProfile, HandlerBreadth};

pub(crate) trait TrackDecision {
    fn new(function_index: usize) -> Self;
    fn record(&mut self, depth: usize, text: &str);
}

impl TrackDecision for DecisionProfile {
    fn new(function_index: usize) -> Self {
        Self {
            function_index,
            histogram: Default::default(),
            event_count: 0,
            load: Some(0),
            complete: true,
        }
    }

    fn record(&mut self, depth: usize, text: &str) {
        let Ok(depth) = u32::try_from(depth) else {
            self.complete = false;
            self.load = None;
            return;
        };
        let kind = match text {
            "if" | "elif" | "elseif" | "when" => DecisionKind::Conditional,
            "for" | "foreach" | "while" | "loop" | "do" => DecisionKind::Loop,
            "case" | "=>" => DecisionKind::Arm,
            "catch" | "except" => DecisionKind::Handler,
            "&&" | "||" | "&&=" | "||=" | "and" | "or" => DecisionKind::Logical,
            "??" | "??=" => DecisionKind::Nullish,
            "?." => DecisionKind::OptionalAccess,
            "?" => DecisionKind::ConditionalExpression,
            _ => {
                self.complete = false;
                return;
            }
        };
        let count = self.histogram.entry((depth, kind)).or_default();
        if let Some((events, bin)) = self.event_count.checked_add(1).zip(count.checked_add(1)) {
            self.event_count = events;
            *count = bin;
            self.load = self
                .load
                .and_then(|load| load.checked_add(u64::from(depth) + 1));
        } else {
            self.load = None;
        }
        self.complete &= self.load.is_some();
    }
}

pub(crate) fn brace_handler<'a>(
    head: &'a [Token<'_>],
    language: Language,
) -> (HandlerBreadth, Option<&'a str>) {
    let head = match language {
        Language::CSharp => head.split(|t| t.is("when")).next().unwrap_or_default(),
        _ => head,
    };
    let [open, inner @ .., close] = head else {
        return (
            if head.is_empty() && matches!(language, Language::Node | Language::CSharp) {
                HandlerBreadth::Bare
            } else {
                HandlerBreadth::Unknown
            },
            None,
        );
    };
    if !open.is("(") || !close.is(")") {
        return (HandlerBreadth::Unknown, None);
    }
    match (language, inner) {
        (Language::Node, [binding]) if binding.ident() => {
            (HandlerBreadth::Broad, Some(binding.spelling()))
        }
        (Language::Node, [binding, colon, annotation]) if binding.ident() && colon.is(":") => (
            if annotation.is("any") || annotation.is("unknown") {
                HandlerBreadth::Broad
            } else {
                HandlerBreadth::Unknown
            },
            Some(binding.spelling()),
        ),
        (Language::Java | Language::Php, [.., binding])
            if binding.ident()
                && (language != Language::Php || binding.spelling().starts_with('$')) =>
        {
            let types = &inner[..inner.len() - 1];
            let types = match types {
                [modifier, rest @ ..] if language == Language::Java && modifier.is("final") => rest,
                _ => types,
            };
            (typed_breadth(types, language), Some(binding.spelling()))
        }
        (Language::Php, _) => (typed_breadth(inner, language), None),
        (Language::Cpp, _) => cpp_handler(inner),
        (Language::CSharp, _) => csharp::handler(inner),
        _ => (HandlerBreadth::Unknown, None),
    }
}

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

fn cpp_handler<'a>(inner: &'a [Token<'_>]) -> (HandlerBreadth, Option<&'a str>) {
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
    let type_end = parts
        .iter()
        .rposition(|t| !matches!(t.spelling(), "&" | "&&" | "*" | "const" | "volatile"))
        .map_or(0, |last| last + 1);
    parts = &parts[..type_end];
    while parts
        .first()
        .is_some_and(|t| matches!(t.spelling(), "const" | "volatile"))
    {
        parts = &parts[1..];
    }
    if parts.is_empty() {
        return (HandlerBreadth::Unknown, binding);
    }
    if is_valid_cpp_builtin_type(parts) {
        return (HandlerBreadth::Specific, binding);
    }
    if parts.first().is_some_and(|t| t.is("::")) {
        parts = &parts[1..];
    }
    if parts.is_empty() {
        return (HandlerBreadth::Unknown, binding);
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
        return (HandlerBreadth::Unknown, binding);
    }
    let is_broad = match parts {
        [kind] => kind.spelling() == "exception",
        [ns, sep, kind] => ns.spelling() == "std" && sep.is("::") && kind.spelling() == "exception",
        _ => false,
    };
    let breadth = if is_broad {
        HandlerBreadth::Broad
    } else {
        HandlerBreadth::Specific
    };
    (breadth, binding)
}

fn typed_breadth(types: &[Token<'_>], language: Language) -> HandlerBreadth {
    let separator = if language == Language::Java {
        "."
    } else {
        "\\"
    };
    let broad = |part: &[Token<'_>]| match (language, part) {
        (Language::Java, [kind]) => matches!(kind.text, "Throwable" | "Exception"),
        (Language::Java, [java, a, lang, b, kind]) => {
            java.is("java")
                && a.is(".")
                && lang.is("lang")
                && b.is(".")
                && matches!(kind.text, "Throwable" | "Exception")
        }
        (Language::Php, [kind]) => matches!(
            kind.text.to_ascii_lowercase().as_str(),
            "throwable" | "exception"
        ),
        _ => false,
    };
    name_list_breadth(types.split(|token| token.is("|")), separator, broad)
}

fn name_list_breadth<'a>(
    parts: impl Iterator<Item = &'a [Token<'a>]>,
    separator: &str,
    broad: impl Fn(&[Token<'_>]) -> bool,
) -> HandlerBreadth {
    let mut breadth = HandlerBreadth::Specific;
    for part in parts {
        let path = if separator == "\\" && part.first().is_some_and(|token| token.is(separator)) {
            &part[1..]
        } else {
            part
        };
        if path.len() % 2 == 0
            || !path.iter().enumerate().all(|(index, token)| {
                if index % 2 == 0 {
                    token.ident()
                } else {
                    token.is(separator)
                }
            })
        {
            return HandlerBreadth::Unknown;
        }
        if broad(path) {
            breadth = HandlerBreadth::Broad;
        }
    }
    breadth
}

pub(crate) fn python_handler<'a>(mut head: &[Token<'a>]) -> (HandlerBreadth, Option<&'a str>) {
    if head.is_empty() {
        return (HandlerBreadth::Bare, None);
    }
    if head.first().is_some_and(|token| token.is("*")) {
        head = &head[1..];
    }
    let mut binding = None;
    if let [types @ .., keyword, name] = head
        && keyword.is("as")
        && name.ident()
    {
        head = types;
        binding = Some(name.text);
    }
    if let [open, types @ .., close] = head
        && open.is("(")
        && close.is(")")
    {
        head = types;
    }
    let mut parts = head.split(|token| token.is(",")).peekable();
    // Python permits a trailing comma in an exception tuple.
    let non_trailing = std::iter::from_fn(|| {
        let part = parts.next()?;
        (!part.is_empty() || parts.peek().is_some()).then_some(part)
    });
    let breadth = if head.is_empty() {
        HandlerBreadth::Unknown
    } else {
        name_list_breadth(
            non_trailing,
            ".",
            |part| matches!(part, [kind] if matches!(kind.text, "Exception" | "BaseException")),
        )
    };
    (breadth, binding)
}

pub(crate) fn body_shape(
    body: &[Token<'_>],
    language: Language,
    binding: Option<&str>,
) -> BodyShape {
    if body.is_empty() {
        return if language == Language::Python {
            BodyShape::Unknown
        } else {
            BodyShape::Empty
        };
    }
    let statement = trim_semicolons(body);
    if statement.is_empty()
        || matches!(statement, [token] if language == Language::Python && (token.is("pass") || token.is("...")))
    {
        return BodyShape::ExplicitNoop;
    }
    if let Some((keyword, value)) = statement.split_first()
        && word(keyword, "return", language)
        && literal_fallback(value)
    {
        return BodyShape::SoleLiteralFallback;
    }
    if matches!(statement, [keyword] if language == Language::Python && keyword.is("raise"))
        || matches!(statement, [keyword] if matches!(language, Language::Cpp | Language::CSharp) && keyword.is("throw"))
        || matches!(statement, [keyword, name] if word(keyword, if language == Language::Python { "raise" } else { "throw" }, language)
            && name.ident() && Some(name.spelling()) == binding)
    {
        return BodyShape::Rethrow;
    }
    if let Some((callee, _)) = call(statement)
        && supported_log(callee, language)
    {
        return BodyShape::LogOnly;
    }
    BodyShape::Other
}

fn literal_fallback(tokens: &[Token<'_>]) -> bool {
    match tokens {
        [value] => value.literal(),
        [sign, number] if sign.is("-") || sign.is("+") => {
            number.literal()
                && number
                    .text
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_digit)
        }
        _ => false,
    }
}

fn supported_log(callee: &[Token<'_>], language: Language) -> bool {
    match (language, callee) {
        (Language::Php, [name]) => word(name, "error_log", language),
        (Language::CSharp, [receiver, dot, method]) if dot.is(".") => {
            csharp::log(receiver.text, method.text)
        }
        (Language::Node | Language::Python | Language::Java, [receiver, dot, method])
            if dot.is(".") =>
        {
            let names: &[&str] = match language {
                Language::Node => &["console"],
                Language::Python => &["logging", "logger"],
                _ => &["logger", "LOG"],
            };
            names.contains(&receiver.text)
                && matches!(
                    method.text,
                    "log"
                        | "warn"
                        | "warning"
                        | "error"
                        | "info"
                        | "debug"
                        | "exception"
                        | "severe"
                )
        }
        _ => false,
    }
}

pub(crate) fn trim_semicolons<'a, 's>(tokens: &'a [Token<'s>]) -> &'a [Token<'s>] {
    let end = tokens
        .iter()
        .rposition(|token| !token.is(";"))
        .map_or(0, |last| last + 1);
    &tokens[..end]
}

pub(crate) fn call<'a, 's>(tokens: &'a [Token<'s>]) -> Option<(&'a [Token<'s>], &'a [Token<'s>])> {
    balanced_suffix(tokens, "(", ")")
}

pub(crate) fn brace_init<'a, 's>(
    tokens: &'a [Token<'s>],
) -> Option<(&'a [Token<'s>], &'a [Token<'s>])> {
    balanced_suffix(tokens, "{", "}")
}

fn balanced_suffix<'a, 's>(
    tokens: &'a [Token<'s>],
    open_delim: &str,
    close_delim: &str,
) -> Option<(&'a [Token<'s>], &'a [Token<'s>])> {
    let (close, head) = tokens.split_last()?;
    if !close.is(close_delim) {
        return None;
    }
    let open = head.iter().position(|token| token.is(open_delim))?;
    let (callee, open_and_args) = head.split_at(open);
    let (_, args) = open_and_args.split_first()?;
    let mut depth = 0usize;
    for token in args {
        if token.is(open_delim) {
            depth += 1;
        } else if token.is(close_delim) {
            depth = depth.checked_sub(1)?;
        }
    }
    (depth == 0).then_some((callee, args))
}

pub(crate) fn word(token: &Token<'_>, text: &str, language: Language) -> bool {
    !token.literal()
        && if language == Language::Php {
            token.spelling().eq_ignore_ascii_case(text)
        } else {
            token.is(text)
        }
}
