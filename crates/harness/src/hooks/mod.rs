//! Command-hook harnesses: agents that run an external command on a hook event, passing the
//! payload on stdin and reading the verdict from the exit code, stdout, and stderr.

// Each command hook exposes its own payload and response modules.
macro_rules! command_hook {
    ($adapter:ident) => {
        use crate::protocol::{Harness, Invocation, Parsed, PayloadError, Response};
        use hookah_application::Outcome;

        impl Harness for $adapter {
            fn parse_event(&self, stdin: &str) -> Result<Parsed, PayloadError> {
                payload::parse_event(stdin)
            }

            fn render(&self, invocation: &Invocation, outcome: &Outcome) -> Response {
                response::render(invocation, outcome)
            }
        }
    };
}

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod cursor;
pub mod kimi;
pub mod qoder;
pub mod zcode;

mod json_hook;
mod patch;
mod verdict;
