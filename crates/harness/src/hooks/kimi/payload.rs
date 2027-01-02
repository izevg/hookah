//! Kimi Code hook payload.
//!
//! Parses the JSON on stdin (snake_case fields):
//!
//! - `PostToolUse` with tool `Write` or `Edit` becomes an edit request for `tool_input.path`
//!   (the built-in tools take `path`, not `file_path`). The older names `WriteFile` and
//!   `StrReplaceFile` are accepted too. Relative paths resolve against `cwd`. Other tools are
//!   ignored.
//! - `SessionStart` (matchers `startup` and `resume`) becomes a start request for `cwd` and
//!   `session_id`: it starts the baseline. `session_id` also tags every edit request.
//! - Every other event, `Stop` included, is ignored: Kimi's `Stop` hook has no documented
//!   loop guard, so `hookah` does not block there.

use std::path::PathBuf;

use serde::Deserialize;

use crate::hooks::json_hook::Payload;
use crate::protocol::{Invocation, Parsed, PayloadError};

#[derive(Deserialize)]
struct ToolInput {
    command: Option<String>,
    path: Option<PathBuf>,
}

/// Parses a Kimi Code hook payload along with its model metadata.
pub fn parse_event(stdin: &str) -> Result<Parsed, PayloadError> {
    // Kimi has no stop guard. Ignore that field even if another harness supplied it.
    Payload::<ToolInput, serde::de::IgnoredAny>::parse(stdin, |p, event| {
        let ("PostToolUse", Some(input)) = (event, &p.tool_input) else {
            return Ok(Invocation::Ignore);
        };
        match p.tool_name.as_deref() {
            Some("Shell" | "Bash") => Ok(p.shell(input.command.as_deref())),
            Some("Write" | "Edit" | "WriteFile" | "StrReplaceFile") => {
                p.edit(input.path.as_deref())
            }
            _ => Ok(Invocation::Ignore),
        }
    })
}

/// Parses a Kimi Code hook payload.
pub fn parse(stdin: &str) -> Result<Invocation, PayloadError> {
    parse_event(stdin).map(|parsed| parsed.invocation)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::testing::{abs, os_json};

    fn parse(json: &str) -> Result<Invocation, PayloadError> {
        super::parse(&os_json(json))
    }
    use hookah_application::{EditRequest, StartRequest};

    const WRITE: &str = r#"{
      "hook_event_name": "PostToolUse",
      "session_id": "session_abc",
      "session_title": "Fix the login page",
      "client_type": "kimi_code_cli",
      "cwd": "/work/app",
      "tool_name": "Write",
      "tool_input": {"path": "src/login.py", "content": "x = 1"},
      "tool_call_id": "call_1"
    }"#;

    fn edit_of(inv: Invocation) -> PathBuf {
        match inv {
            Invocation::Edit(r) => r.file,
            other => panic!("expected edit, got {other:?}"),
        }
    }

    #[test]
    fn write_resolves_against_cwd() {
        assert_eq!(
            edit_of(parse(WRITE).unwrap()),
            abs("/work/app/src/login.py")
        );
    }

    #[test]
    fn edit_with_absolute_path() {
        let json = r#"{"hook_event_name":"PostToolUse","tool_name":"Edit",
            "tool_input":{"path":"/w/a.py","old_string":"a","new_string":"b"}}"#;
        assert_eq!(edit_of(parse(json).unwrap()), abs("/w/a.py"));
    }

    #[test]
    fn relative_path_without_cwd_is_malformed() {
        let json = r#"{"hook_event_name":"PostToolUse","tool_name":"Write",
            "tool_input":{"path":"a.py"}}"#;
        assert!(parse(json).is_err());
    }

    #[test]
    fn other_tools_and_events_are_ignored() {
        let read = r#"{"hook_event_name":"PostToolUse","cwd":"/w","tool_name":"Read",
            "tool_input":{"command":"ls"}}"#;
        assert_eq!(parse(read).unwrap(), Invocation::Ignore);
        let stop = r#"{"hook_event_name":"Stop","cwd":"/w"}"#;
        assert_eq!(parse(stop).unwrap(), Invocation::Ignore);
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
        assert_eq!(r.session.as_deref(), Some("session_abc"));
    }

    #[test]
    fn extracts_model_hints_across_recognized_events_and_cleans_session() {
        let start = os_json(
            r#"{"hook_event_name":"SessionStart","session_id":"ses-1","cwd":"/work/app",
            "model":"kimi-k2","transcript_path":"t.jsonl"}"#,
        );
        let parsed = parse_event(&start).unwrap();
        assert_eq!(
            parsed.invocation,
            Invocation::Start(StartRequest::new(abs("/work/app"), "ses-1"))
        );
        assert_eq!(parsed.model.model.as_deref(), Some("kimi-k2"));
        assert_eq!(parsed.model.transcript, Some(abs("/work/app/t.jsonl")));
        assert_eq!(parsed.model.session.as_deref(), Some("ses-1"));
        assert_eq!(parsed.model.cwd, Some(abs("/work/app")));

        for (tool, model) in [
            ("Write", "kimi-k2-0711"),
            ("Edit", "kimi-k2-0905"),
            ("WriteFile", "kimi-k2-thinking"),
            ("StrReplaceFile", "kimi-k2-turbo"),
        ] {
            let json = os_json(&format!(
                r#"{{"hook_event_name":"PostToolUse","session_id":"ses-1","cwd":"/work/app",
                "model":"{model}","transcript_path":"/work/app/t.jsonl",
                "tool_name":"{tool}","tool_input":{{"path":"src/a.py"}}}}"#
            ));
            let parsed = parse_event(&json).unwrap();
            assert_eq!(
                parsed.invocation,
                Invocation::Edit(
                    EditRequest::new(abs("/work/app/src/a.py"), abs("/work/app"))
                        .with_session(Some("ses-1".into()))
                ),
                "{tool}"
            );
            assert_eq!(parsed.model.model.as_deref(), Some(model), "{tool}");
            assert_eq!(
                parsed.model.transcript,
                Some(abs("/work/app/t.jsonl")),
                "{tool}"
            );
            assert_eq!(parsed.model.session.as_deref(), Some("ses-1"), "{tool}");
            assert_eq!(parsed.model.cwd, Some(abs("/work/app")), "{tool}");
        }

        let absent = os_json(r#"{"hook_event_name":"Stop","cwd":"/work/app","model":"kimi-k2"}"#);
        let parsed = parse_event(&absent).unwrap();
        assert_eq!(parsed.invocation, Invocation::Ignore);
        assert_eq!(parsed.model.session, None);
        assert_eq!(parsed.model.model.as_deref(), Some("kimi-k2"));

        let empty = os_json(r#"{"hook_event_name":"Stop","session_id":"","cwd":"/work/app"}"#);
        assert_eq!(parse_event(&empty).unwrap().model.session, None);

        let relative_cwd =
            os_json(r#"{"hook_event_name":"Stop","session_id":"ses-1","cwd":"rel"}"#);
        assert_eq!(parse_event(&relative_cwd).unwrap().model.cwd, None);
    }

    #[test]
    fn ignores_unrecognized_events_and_tools_even_when_tool_input_carries_a_path() {
        let wrong_tool = os_json(
            r#"{"hook_event_name":"PostToolUse","cwd":"/w","tool_name":"Read",
            "tool_input":{"path":"/w/a.py"}}"#,
        );
        assert_eq!(
            parse_event(&wrong_tool).unwrap().invocation,
            Invocation::Ignore
        );

        let wrong_event = os_json(
            r#"{"hook_event_name":"PreToolUse","cwd":"/w","tool_name":"Write",
            "tool_input":{"path":"/w/a.py"}}"#,
        );
        assert_eq!(
            parse_event(&wrong_event).unwrap().invocation,
            Invocation::Ignore
        );
    }
}
