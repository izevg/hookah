//! Qoder CLI hook payload.
//!
//! Parses the JSON on stdin:
//!
//! - `PostToolUse` with tool `Write` or `Edit` becomes an edit request for
//!   `tool_input.file_path` (documented for `Write`; `Edit` is assumed to match). Relative
//!   paths resolve against `cwd`. Other tools are ignored.
//! - `Stop` becomes a stop request rooted at `cwd`; `stop_hook_active` tells whether the turn
//!   is already driven by a Stop hook.
//! - `SessionStart` becomes a start request for `cwd` and `session_id`: it starts the baseline.
//! - `session_id` tags every edit and stop request, so they find the session's baseline.
//! - Any other event is ignored.

use std::path::PathBuf;

use serde::Deserialize;

use crate::hooks::json_hook::Payload;
use crate::protocol::{Invocation, Parsed, PayloadError};

#[derive(Deserialize)]
struct ToolInput {
    command: Option<String>,
    file_path: Option<PathBuf>,
}

/// Parses a Qoder CLI hook payload.
pub fn parse(stdin: &str) -> Result<Invocation, PayloadError> {
    parse_event(stdin).map(|parsed| parsed.invocation)
}

/// Parses a Qoder CLI hook payload along with its model metadata.
pub fn parse_event(stdin: &str) -> Result<Parsed, PayloadError> {
    Payload::<ToolInput>::parse_tool(stdin, |p, tool, input| match tool {
        "Bash" | "Shell" => Ok(p.shell(input.command.as_deref())),
        "Write" | "Edit" => p.edit(input.file_path.as_deref()),
        _ => Ok(Invocation::Ignore),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::testing::{abs, os_json};

    fn parse(json: &str) -> Result<Invocation, PayloadError> {
        super::parse(&os_json(json))
    }
    use hookah_application::{StartRequest, StopRequest};

    const WRITE: &str = r#"{
      "session_id": "abc123",
      "transcript_path": "/home/u/.qoder/projects/p/t.jsonl",
      "cwd": "/work/app",
      "hook_event_name": "PostToolUse",
      "permission_mode": "default",
      "tool_name": "Write",
      "tool_input": {"file_path": "/work/app/src/app.ts", "content": "export {}"},
      "tool_response": {"success": true},
      "tool_use_id": "toolu_01"
    }"#;

    fn edit_of(inv: Invocation) -> PathBuf {
        match inv {
            Invocation::Edit(r) => r.file,
            other => panic!("expected edit, got {other:?}"),
        }
    }

    #[test]
    fn write_is_an_edit() {
        assert_eq!(edit_of(parse(WRITE).unwrap()), abs("/work/app/src/app.ts"));
    }

    #[test]
    fn edit_tool_and_relative_path() {
        let json = r#"{"cwd":"/w/app","hook_event_name":"PostToolUse","tool_name":"Edit",
            "tool_input":{"file_path":"src/a.py","old_string":"a","new_string":"b"}}"#;
        assert_eq!(edit_of(parse(json).unwrap()), abs("/w/app/src/a.py"));
    }

    #[test]
    fn relative_path_without_cwd_is_malformed() {
        let json = r#"{"hook_event_name":"PostToolUse","tool_name":"Write",
            "tool_input":{"file_path":"a.py"}}"#;
        assert!(parse(json).is_err());
    }

    #[test]
    fn other_tools_and_events_are_ignored() {
        let read = r#"{"cwd":"/w","hook_event_name":"PostToolUse","tool_name":"Read",
            "tool_input":{"command":"ls"}}"#;
        assert_eq!(parse(read).unwrap(), Invocation::Ignore);
        let start = r#"{"cwd":"/w","hook_event_name":"SessionStart"}"#;
        assert_eq!(parse(start).unwrap(), Invocation::Ignore);
    }

    #[test]
    fn stop_carries_cwd_and_loop_flag() {
        let json = r#"{"session_id":"s","cwd":"/w/app","hook_event_name":"Stop",
            "stop_hook_active":true,"last_assistant_message":"done"}"#;
        assert_eq!(
            parse(json).unwrap(),
            Invocation::Stop {
                request: StopRequest::new(abs("/w/app")).with_session(Some("s".into())),
                already_continuing: true,
            }
        );
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(parse("not json").is_err());
    }

    #[test]
    fn session_start_needs_a_session_id_and_an_absolute_cwd() {
        let ok = r#"{"session_id":"ses 1","cwd":"/w/app","hook_event_name":"SessionStart","source":"startup"}"#;
        assert_eq!(
            parse(ok).unwrap(),
            Invocation::Start(StartRequest::new(abs("/w/app"), "ses 1"))
        );
        for json in [
            r#"{"cwd":"/w/app","hook_event_name":"SessionStart"}"#,
            r#"{"session_id":"","cwd":"/w/app","hook_event_name":"SessionStart"}"#,
            r#"{"session_id":"s","hook_event_name":"SessionStart"}"#,
            r#"{"session_id":"s","cwd":"rel","hook_event_name":"SessionStart"}"#,
        ] {
            assert_eq!(parse(json).unwrap(), Invocation::Ignore, "{json}");
        }
    }

    #[test]
    fn edits_carry_the_session_id() {
        let Invocation::Edit(r) = parse(WRITE).unwrap() else {
            panic!("expected edit");
        };
        assert_eq!(r.session.as_deref(), Some("abc123"));
    }

    #[test]
    fn extracts_model_hint_fields_and_ignores_absent_or_empty_session() {
        let full = os_json(
            r#"{"session_id":"abc123","transcript_path":"t.jsonl","cwd":"/work/app",
            "hook_event_name":"SessionStart","model":"qoder-1"}"#,
        );
        let parsed = parse_event(&full).unwrap();
        assert_eq!(
            parsed.invocation,
            Invocation::Start(StartRequest::new(abs("/work/app"), "abc123"))
        );
        assert_eq!(parsed.model.model.as_deref(), Some("qoder-1"));
        assert_eq!(parsed.model.transcript, Some(abs("/work/app/t.jsonl")));
        assert_eq!(parsed.model.session.as_deref(), Some("abc123"));
        assert_eq!(parsed.model.cwd, Some(abs("/work/app")));

        let absent = os_json(r#"{"cwd":"/work/app","hook_event_name":"Stop"}"#);
        assert_eq!(parse_event(&absent).unwrap().model.session, None);

        let empty = os_json(r#"{"session_id":"","cwd":"/work/app","hook_event_name":"Stop"}"#);
        assert_eq!(parse_event(&empty).unwrap().model.session, None);

        let relative_cwd = os_json(
            r#"{"session_id":"abc123","cwd":"rel","hook_event_name":"SessionStart","transcript_path":"t.jsonl"}"#,
        );
        let parsed = parse_event(&relative_cwd).unwrap();
        assert_eq!(parsed.model.cwd, None);
        assert_eq!(parsed.model.transcript, None);
    }
}
