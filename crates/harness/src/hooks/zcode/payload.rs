use std::path::PathBuf;

use serde::Deserialize;

use crate::hooks::json_hook::Payload;
use crate::hooks::patch;
use crate::protocol::{Invocation, Parsed, PayloadError};

#[derive(Deserialize)]
struct ToolInput {
    command: Option<String>,
    file_path: Option<PathBuf>,
    patch_text: Option<String>,
}

pub(super) fn parse_event(stdin: &str) -> Result<Parsed, PayloadError> {
    // Only the snake_case keys are authoritative when both spellings are present.
    Payload::<ToolInput>::parse_tool(stdin, |p, tool, input| match tool {
        "Bash" | "Shell" => Ok(p.shell(input.command.as_deref())),
        "Write" | "Edit" => p.edit(
            input
                .file_path
                .as_deref()
                .filter(|path| !path.as_os_str().is_empty()),
        ),
        "ApplyPatch" => match &input.patch_text {
            Some(text) => patch::invocation(text, p.cwd.as_deref(), p.session_id.as_deref()),
            None => Ok(Invocation::Ignore),
        },
        _ => Ok(Invocation::Ignore),
    })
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
