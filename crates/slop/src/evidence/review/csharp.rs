use super::{HandlerBreadth, Token, name_list_breadth};

pub(in crate::evidence) fn system_type(path: &[Token<'_>], name: &str) -> bool {
    matches!(path, [kind] if kind.is(name))
        || path.iter().map(Token::spelling).eq(["System", ".", name])
}

pub(super) fn handler<'a>(inner: &'a [Token<'_>]) -> (HandlerBreadth, Option<&'a str>) {
    let (path, binding) = match inner {
        [.., kind, name] if kind.ident() && name.ident() => {
            (&inner[..inner.len() - 1], Some(name.text))
        }
        _ => (inner, None),
    };
    let breadth = name_list_breadth(std::iter::once(path), ".", |path| {
        system_type(path, "Exception")
    });
    (breadth, binding)
}

pub(super) fn log(receiver: &str, method: &str) -> bool {
    match receiver {
        "Console" | "Debug" | "Trace" => matches!(method, "WriteLine" | "Write"),
        "logger" | "_logger" | "Logger" | "Log" | "log" | "_log" => matches!(
            method,
            "Log"
                | "LogTrace"
                | "LogDebug"
                | "LogInformation"
                | "LogWarning"
                | "LogError"
                | "LogCritical"
                | "Debug"
                | "Information"
                | "Warning"
                | "Error"
                | "Fatal"
                | "Warn"
                | "Info"
        ),
        _ => false,
    }
}
