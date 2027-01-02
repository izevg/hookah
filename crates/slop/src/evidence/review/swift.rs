use super::{HandlerBreadth, Token};

pub(super) fn handler<'a>(head: &'a [Token<'_>]) -> (HandlerBreadth, Option<&'a str>) {
    match head {
        [] => (HandlerBreadth::Bare, Some("error")),
        [discard] if discard.is("_") => (HandlerBreadth::Broad, None),
        [keyword, name, rest @ ..] if matches!(keyword.text, "let" | "var") => {
            let breadth = if rest.is_empty() {
                HandlerBreadth::Broad
            } else {
                HandlerBreadth::Specific
            };
            (breadth, name.ident().then_some(name.text))
        }
        _ => (HandlerBreadth::Specific, None),
    }
}

pub(super) fn noop(statement: &[Token<'_>], binding: Option<&str>) -> bool {
    match statement {
        [keyword] => matches!(keyword.text, "return" | "break" | "continue"),
        [discard, assign, name] => discard.is("_") && assign.is("=") && Some(name.text) == binding,
        _ => false,
    }
}

pub(super) fn log(callee: &[Token<'_>]) -> bool {
    match callee {
        [name] => matches!(
            name.text,
            "print" | "debugPrint" | "NSLog" | "os_log" | "log"
        ),
        [receiver, dot, method] => {
            matches!(receiver.text, "logger" | "log" | "Logger")
                && dot.is(".")
                && matches!(
                    method.text,
                    "log"
                        | "trace"
                        | "debug"
                        | "info"
                        | "notice"
                        | "warning"
                        | "error"
                        | "critical"
                        | "fault"
                )
        }
        _ => false,
    }
}
