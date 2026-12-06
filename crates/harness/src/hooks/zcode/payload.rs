use std::path::PathBuf;

use hookah_application::{EditRequest, StopRequest};
use serde::Deserialize;

use crate::hooks::patch;
use crate::protocol::{
    Invocation, ModelHint, Parsed, PayloadError, clean_model, clean_transcript, display_root,
    resolve_path, start_invocation,
};

#[derive(Deserialize)]
struct Payload {
    // ZCode emits both spellings. Read only the documented snake_case keys so duplicates of
    // the same information do not cause a deserialization error.
    hook_event_name: Option<String>,
    session_id: Option<String>,
    cwd: Option<PathBuf>,
    model: Option<String>,
    transcript_path: Option<PathBuf>,
    tool_name: Option<String>,
    tool_input: Option<ToolInput>,
    stop_hook_active: Option<bool>,
}

#[derive(Deserialize)]
struct ToolInput {
    command: Option<String>,
    file_path: Option<PathBuf>,
    patch_text: Option<String>,
}

pub(super) fn parse_event(stdin: &str) -> Result<Parsed, PayloadError> {
    let payload: Payload = serde_json::from_str(stdin).map_err(|e| PayloadError(e.to_string()))?;
    let model = ModelHint {
        model: clean_model(payload.model.clone()),
        transcript: clean_transcript(payload.transcript_path.clone(), payload.cwd.as_deref()),
        session: payload.session_id.clone().filter(|s| !s.is_empty()),
        cwd: payload.cwd.clone().filter(|c| c.is_absolute()),
        ..ModelHint::default()
    };
    let invocation = match payload.hook_event_name.as_deref() {
        Some("PostToolUse") if matches!(payload.tool_name.as_deref(), Some("Bash" | "Shell")) => {
            crate::protocol::shell_invocation(
                payload
                    .tool_input
                    .as_ref()
                    .and_then(|input| input.command.as_deref()),
                payload.cwd.clone(),
                payload.session_id.clone(),
            )
        }
        Some("PostToolUse") => edit(&payload)?,
        Some("SessionStart") => start_invocation(payload.cwd, payload.session_id),
        Some("Stop") => {
            let root = payload
                .cwd
                .filter(|cwd| cwd.is_absolute())
                .ok_or_else(|| PayloadError("stop event without an absolute cwd".into()))?;
            Invocation::Stop {
                request: StopRequest::new(root).with_session(payload.session_id),
                already_continuing: payload.stop_hook_active.unwrap_or(false),
            }
        }
        _ => Invocation::Ignore,
    };
    Ok(Parsed { invocation, model })
}

fn edit(payload: &Payload) -> Result<Invocation, PayloadError> {
    let Some(input) = &payload.tool_input else {
        return Ok(Invocation::Ignore);
    };
    match payload.tool_name.as_deref() {
        Some("Write" | "Edit") => {
            let Some(path) = input
                .file_path
                .as_deref()
                .filter(|p| !p.as_os_str().is_empty())
            else {
                return Ok(Invocation::Ignore);
            };
            let file = resolve_path(path, payload.cwd.as_deref())?;
            let root = display_root(&file, payload.cwd.as_deref());
            Ok(Invocation::Edit(
                EditRequest::new(file, root).with_session(payload.session_id.clone()),
            ))
        }
        Some("ApplyPatch") => match &input.patch_text {
            Some(text) => {
                patch::invocation(text, payload.cwd.as_deref(), payload.session_id.as_deref())
            }
            None => Ok(Invocation::Ignore),
        },
        _ => Ok(Invocation::Ignore),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use hookah_application::StartRequest;

    use super::super::ZCode;
    use crate::protocol::{Harness, Invocation};
    use crate::testing::{abs, os_json};

    #[test]
    fn extracts_model_hint_fields_and_ignores_absent_or_empty_session() {
        let full = os_json(
            r#"{"hook_event_name":"SessionStart","session_id":"ses_1","cwd":"/w/app",
            "model":"glm-4.5","transcript_path":"t.jsonl"}"#,
        );
        let parsed = ZCode.parse_event(&full).unwrap();
        assert_eq!(
            parsed.invocation,
            Invocation::Start(StartRequest::new(abs("/w/app"), "ses_1"))
        );
        assert_eq!(parsed.model.model.as_deref(), Some("glm-4.5"));
        assert_eq!(parsed.model.transcript, Some(abs("/w/app/t.jsonl")));
        assert_eq!(parsed.model.session.as_deref(), Some("ses_1"));
        assert_eq!(parsed.model.cwd, Some(abs("/w/app")));

        let absent = os_json(r#"{"hook_event_name":"Stop","cwd":"/w/app"}"#);
        assert_eq!(ZCode.parse_event(&absent).unwrap().model.session, None);

        let empty = os_json(r#"{"hook_event_name":"Stop","session_id":"","cwd":"/w/app"}"#);
        assert_eq!(ZCode.parse_event(&empty).unwrap().model.session, None);

        let relative_cwd = os_json(
            r#"{"hook_event_name":"SessionStart","session_id":"ses_1","cwd":"rel","transcript_path":"t.jsonl"}"#,
        );
        let parsed = ZCode.parse_event(&relative_cwd).unwrap();
        assert_eq!(parsed.model.cwd, None);
        assert_eq!(parsed.model.transcript, None);
    }
}
