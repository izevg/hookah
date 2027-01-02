//! Snake-case hooks share session metadata, while each tool has its own wire format.
use std::path::{Path, PathBuf};

use hookah_application::{EditRequest, StopRequest};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::protocol::{
    Invocation, ModelHint, Parsed, PayloadError, clean_model, clean_transcript, display_root,
    resolve_path, shell_invocation, start_invocation,
};

#[derive(Deserialize)]
pub(super) struct Payload<T, Guard = bool> {
    hook_event_name: Option<String>,
    pub(super) session_id: Option<String>,
    pub(super) cwd: Option<PathBuf>,
    model: Option<String>,
    transcript_path: Option<PathBuf>,
    pub(super) tool_name: Option<String>,
    pub(super) tool_input: Option<T>,
    stop_hook_active: Option<Guard>,
}

impl<T: DeserializeOwned, Guard: DeserializeOwned> Payload<T, Guard> {
    pub(super) fn parse(
        stdin: &str,
        on_event: impl FnOnce(&Self, &str) -> Result<Invocation, PayloadError>,
    ) -> Result<Parsed, PayloadError> {
        let p: Self = serde_json::from_str(stdin).map_err(|e| PayloadError(e.to_string()))?;
        let invocation = match p.hook_event_name.as_deref() {
            Some("SessionStart") => start_invocation(p.cwd.clone(), p.session_id.clone()),
            Some(event) => on_event(&p, event)?,
            None => Invocation::Ignore,
        };
        let model = ModelHint {
            model: clean_model(p.model),
            transcript: clean_transcript(p.transcript_path, p.cwd.as_deref()),
            session: p.session_id.filter(|s| !s.is_empty()),
            cwd: p.cwd.filter(|c| c.is_absolute()),
            ..ModelHint::default()
        };
        Ok(Parsed { invocation, model })
    }

    pub(super) fn shell(&self, command: Option<&str>) -> Invocation {
        shell_invocation(command, self.cwd.clone(), self.session_id.clone())
    }

    pub(super) fn edit(&self, path: Option<&Path>) -> Result<Invocation, PayloadError> {
        let Some(path) = path else {
            return Ok(Invocation::Ignore);
        };
        let file = resolve_path(path, self.cwd.as_deref())?;
        let root = display_root(&file, self.cwd.as_deref());
        Ok(Invocation::Edit(
            EditRequest::new(file, root).with_session(self.session_id.clone()),
        ))
    }
}

impl<T: DeserializeOwned> Payload<T> {
    pub(super) fn parse_tool(
        stdin: &str,
        on_tool: impl FnOnce(&Self, &str, &T) -> Result<Invocation, PayloadError>,
    ) -> Result<Parsed, PayloadError> {
        Self::parse(stdin, |p, event| match event {
            "PostToolUse" => match (&p.tool_name, &p.tool_input) {
                (Some(tool), Some(input)) => on_tool(p, tool, input),
                _ => Ok(Invocation::Ignore),
            },
            "Stop" => stop(p.cwd.clone(), p.session_id.clone(), p.stop_hook_active),
            _ => Ok(Invocation::Ignore),
        })
    }
}

pub(super) fn stop(
    cwd: Option<PathBuf>,
    session: Option<String>,
    active: Option<bool>,
) -> Result<Invocation, PayloadError> {
    let root = cwd
        .filter(|c| c.is_absolute())
        .ok_or_else(|| PayloadError("stop event without an absolute cwd".into()))?;
    Ok(Invocation::Stop {
        request: StopRequest::new(root).with_session(session),
        already_continuing: active.unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{codex::Codex, kimi::Kimi, qoder::Qoder, zcode::ZCode};
    use crate::protocol::Harness;
    use crate::testing::abs;
    use serde_json::json;

    #[test]
    fn malformed_stop_guards_are_only_relevant_to_hooks_that_support_stop() {
        let invalid = r#"{"hook_event_name":"Stop","stop_hook_active":"yes"}"#;
        assert_eq!(Kimi.parse(invalid), Ok(Invocation::Ignore));
        for hook in [&Codex as &dyn Harness, &Qoder, &ZCode] {
            let mut stop = json!({"hook_event_name":"Stop","cwd":abs("/work")});
            stop["stop_hook_active"] = json!("yes");
            assert!(hook.parse(&stop.to_string()).is_err());
            assert_eq!(
                hook.parse(r#"{"hook_event_name":"Stop","cwd":"relative"}"#),
                Err(PayloadError("stop event without an absolute cwd".into()))
            );
        }
    }

    #[test]
    fn a_shell_workdir_overrides_the_request_root_but_not_session_metadata() {
        let event = json!({
            "hook_event_name":"PostToolUse", "tool_name":"exec_command",
            "session_id":"session", "cwd":abs("/work"), "transcript_path":"session.jsonl",
            "tool_input":{"cmd":"echo fallback", "command":"pwd", "workdir":abs("/work/sub")}
        });
        assert_eq!(
            Codex.parse_event(&event.to_string()),
            Ok(Parsed {
                invocation: Invocation::ShellCommand {
                    command: "pwd".into(),
                    cwd: Some(abs("/work/sub")),
                    session: Some("session".into()),
                },
                model: ModelHint {
                    cwd: Some(abs("/work")),
                    session: Some("session".into()),
                    transcript: Some(abs("/work/session.jsonl")),
                    ..ModelHint::default()
                },
            })
        );
    }

    #[test]
    fn partial_tool_events_do_not_start_checks() {
        for hook in [&Codex as &dyn Harness, &Kimi, &Qoder, &ZCode] {
            for input in [
                r#"{}"#,
                r#"{"hook_event_name":"PostToolUse","tool_name":"Write"}"#,
                r#"{"hook_event_name":"PostToolUse","tool_input":{"command":"pwd"}}"#,
                r#"{"hook_event_name":"PostToolUse","tool_name":"Write","tool_input":{}}"#,
                r#"{"hook_event_name":"PostToolUse","tool_name":"apply_patch","tool_input":{}}"#,
            ] {
                assert_eq!(hook.parse(input), Ok(Invocation::Ignore));
            }
        }
    }
}
