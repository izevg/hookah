use std::path::{Path, PathBuf};

use hookah_application::EditRequest;
use hookah_domain::path::normalize;
use serde::Deserialize;

use crate::protocol::{ModelHint, PayloadError, canonical_dir, clean_model, clean_transcript};

/// File-modifying tools recognized by Antigravity hooks.
const FILE_EDIT_TOOLS: &[&str] = &[
    "write_file",
    "edit_file",
    "write_to_file",
    "replace_file_content",
    "multi_replace_file_content",
];

/// The file and shell tools handled after execution.
pub const EDIT_TOOLS: &str = "^(write_file|edit_file|write_to_file|replace_file_content|multi_replace_file_content|run_command)$";

/// The events configured by setup, distinguished by `hookEventName` or event-specific fields.
#[derive(Debug, Eq, PartialEq)]
pub enum Event {
    /// Initialize the baselines.
    Start,
    /// Check a successful workspace edit and queue its response for the model.
    Edit(EditRequest),
    /// A shell tool completed successfully in a workspace.
    ShellCommand { command: String, root: PathBuf },
    /// Deliver queued edit feedback just before a model call.
    BeforeModel,
    /// Run the stop phase only when the conversation reaches an ordinary, fully idle stop.
    Stop {
        eligible: bool,
        continuation_active: Option<bool>,
    },
    /// Unrelated, failed, or non-workspace tool call.
    Ignore,
}

/// Parsed Antigravity event and the conversation it belongs to.
pub struct Payload {
    /// Raw `hookEventName` reported by Antigravity, if present.
    pub hook_event_name: Option<String>,
    /// Stable conversation identifier used to isolate baselines and feedback.
    pub session: String,
    /// Mounted workspace paths in the order Antigravity provided them.
    pub roots: Vec<PathBuf>,
    /// User input associated with the current turn, used to bound continuations.
    pub prompt: String,
    /// Model metadata carried by the payload, if any.
    pub model: ModelHint,
    /// What this hook should do.
    pub event: Event,
    /// Short diagnostic reason when an event is ignored or marked ineligible.
    pub drop_reason: Option<&'static str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    #[serde(alias = "hook_event_name")]
    hook_event_name: Option<String>,
    conversation_id: Option<String>,
    #[serde(default)]
    workspace_paths: Vec<PathBuf>,
    cwd: Option<PathBuf>,
    model_name: Option<String>,
    model: Option<String>,
    transcript_path: Option<PathBuf>,
    last_user_input: Option<String>,
    #[serde(alias = "tool_call")]
    tool_call: Option<ToolCall>,
    step_idx: Option<usize>,
    invocation_num: Option<usize>,
    execution_num: Option<usize>,
    termination_reason: Option<String>,
    fully_idle: Option<bool>,
    #[serde(alias = "continuation_active")]
    continuation_active: Option<bool>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct ToolCall {
    name: String,
    args: ToolArgs,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ToolArgs {
    #[serde(alias = "targetFile", alias = "target_file")]
    target_file: Option<PathBuf>,
    #[serde(alias = "commandLine", alias = "command_line")]
    command_line: Option<String>,
    #[serde(
        alias = "cwd",
        alias = "WorkingDirectory",
        alias = "workingDirectory",
        alias = "working_directory"
    )]
    cwd: Option<PathBuf>,
    #[serde(alias = "path")]
    path: Option<PathBuf>,
    #[serde(default, alias = "isArtifact", alias = "is_artifact")]
    is_artifact: bool,
    #[serde(default, alias = "artifactMetadata", alias = "artifact_metadata")]
    artifact_metadata: Option<serde_json::Value>,
}

/// Reads the native Antigravity contract, preferring `hookEventName` with heuristic fallback.
pub fn parse(stdin: &str) -> Result<Payload, PayloadError> {
    let input: Input = serde_json::from_str(stdin).map_err(|e| PayloadError(e.to_string()))?;
    let shell = input
        .tool_call
        .as_ref()
        .is_some_and(|tool| tool.name == "run_command");
    let roots = resolve_roots(&input.workspace_paths, input.cwd.as_deref(), shell);
    let session = input.conversation_id.clone().unwrap_or_default();
    let (event, drop_reason) = classify_event(&input, &session, &roots);
    let model = ModelHint {
        model: clean_model(input.model_name).or_else(|| clean_model(input.model)),
        transcript: clean_transcript(input.transcript_path, roots.first().map(PathBuf::as_path)),
        session: (!session.is_empty()).then(|| session.clone()),
        cwd: roots.first().cloned(),
        roots: roots.clone(),
        ..ModelHint::default()
    };
    Ok(Payload {
        hook_event_name: input.hook_event_name,
        session,
        roots,
        prompt: input.last_user_input.unwrap_or_default(),
        model,
        event,
        drop_reason,
    })
}

fn resolve_roots(workspace_paths: &[PathBuf], cwd: Option<&Path>, shell: bool) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for path in workspace_paths.iter().filter(|path| path.is_absolute()) {
        push_unique_root(&mut roots, path, shell);
    }
    if roots.is_empty()
        && let Some(cwd) = cwd.filter(|path| path.is_absolute())
    {
        push_unique_root(&mut roots, cwd, shell);
    }
    roots
}

fn push_unique_root(roots: &mut Vec<PathBuf>, path: &Path, shell: bool) {
    let root = if shell {
        normalize(path)
    } else {
        canonical_dir(path)
    };
    if !roots.contains(&root) {
        roots.push(root);
    }
}

fn classify_event(
    input: &Input,
    session: &str,
    roots: &[PathBuf],
) -> (Event, Option<&'static str>) {
    let event_name = input
        .hook_event_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    match event_name {
        Some("Stop") => classify_stop(input, session),
        Some("SessionStart") => with_context(session, roots, || (Event::Start, None)),
        Some("PreInvocation") => with_context(session, roots, || (Event::BeforeModel, None)),
        Some("PostToolUse") => {
            with_context(session, roots, || classify_tool(input, roots, session))
        }
        Some(_) => (Event::Ignore, Some("unhandled_hook_event")),
        None => classify_legacy_event(input, session, roots),
    }
}

fn classify_legacy_event(
    input: &Input,
    session: &str,
    roots: &[PathBuf],
) -> (Event, Option<&'static str>) {
    if input.execution_num.is_some() || input.fully_idle.is_some() {
        return classify_stop(input, session);
    }
    with_context(session, roots, || {
        if input.invocation_num.is_some() {
            (Event::BeforeModel, None)
        } else if input.tool_call.is_some() || input.step_idx.is_some() {
            classify_tool(input, roots, session)
        } else {
            (Event::Start, None)
        }
    })
}

fn with_context(
    session: &str,
    roots: &[PathBuf],
    on_valid: impl FnOnce() -> (Event, Option<&'static str>),
) -> (Event, Option<&'static str>) {
    if session.is_empty() {
        return (Event::Ignore, Some("missing_session"));
    }
    if roots.is_empty() {
        return (Event::Ignore, Some("missing_roots"));
    }
    on_valid()
}

fn classify_stop(input: &Input, session: &str) -> (Event, Option<&'static str>) {
    let reason = if session.is_empty() {
        Some("missing_session")
    } else if input.fully_idle != Some(true) {
        Some("not_fully_idle")
    } else if !matches!(
        input.termination_reason.as_deref(),
        Some("model_stop" | "NO_TOOL_CALL")
    ) {
        Some("ineligible_termination_reason")
    } else if !input.error.as_deref().is_none_or(str::is_empty) {
        Some("stop_error")
    } else {
        None
    };
    (
        Event::Stop {
            eligible: reason.is_none(),
            continuation_active: input.continuation_active,
        },
        reason,
    )
}

fn classify_tool(input: &Input, roots: &[PathBuf], session: &str) -> (Event, Option<&'static str>) {
    if !input.error.as_deref().is_none_or(str::is_empty) {
        return (Event::Ignore, Some("tool_error"));
    }
    let Some(tool) = input.tool_call.as_ref() else {
        return (Event::Ignore, Some("missing_tool_call"));
    };
    if tool.name == "run_command" {
        classify_shell(tool, roots, input.cwd.as_deref())
    } else {
        classify_edit(tool, roots, session)
    }
}

fn classify_shell(
    tool: &ToolCall,
    roots: &[PathBuf],
    input_cwd: Option<&Path>,
) -> (Event, Option<&'static str>) {
    let Some(primary) = roots.first() else {
        return (Event::Ignore, Some("missing_roots"));
    };
    let Some(command) = tool
        .args
        .command_line
        .as_ref()
        .filter(|command| !command.trim().is_empty())
    else {
        return (Event::Ignore, Some("blank_command"));
    };
    let base = input_cwd
        .filter(|path| path.is_absolute())
        .map_or_else(|| primary.clone(), normalize);
    let root = tool
        .args
        .cwd
        .as_ref()
        .map_or_else(|| base.clone(), |cwd| normalize(&base.join(cwd)));
    (
        Event::ShellCommand {
            command: command.clone(),
            root,
        },
        None,
    )
}

fn classify_edit(
    tool: &ToolCall,
    roots: &[PathBuf],
    session: &str,
) -> (Event, Option<&'static str>) {
    if tool.args.is_artifact || tool.args.artifact_metadata.is_some() {
        return (Event::Ignore, Some("artifact_edit"));
    }
    if !FILE_EDIT_TOOLS.contains(&tool.name.as_str()) {
        return (Event::Ignore, Some("unsupported_tool"));
    }
    let Some(raw_path) = tool
        .args
        .target_file
        .as_ref()
        .or(tool.args.path.as_ref())
        .filter(|p| p.file_name().is_some())
    else {
        return (Event::Ignore, Some("missing_file_path"));
    };
    let Some(file) = resolve_edit_file(raw_path, roots) else {
        return (Event::Ignore, Some("missing_file_path"));
    };
    let Some(root) = roots
        .iter()
        .filter(|root| file.starts_with(root))
        .max_by_key(|root| root.components().count())
    else {
        return (Event::Ignore, Some("outside_workspace"));
    };
    (
        Event::Edit(EditRequest::new(file, root).with_session(Some(session.into()))),
        None,
    )
}

fn resolve_edit_file(raw_path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let path = if raw_path.is_absolute() {
        normalize(raw_path)
    } else {
        // Relative tool paths refer to the primary workspace.
        normalize(&roots.first()?.join(raw_path))
    };
    Some(canonical_dir(path.parent()?).join(path.file_name()?))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testing::{abs, os_json};

    fn decode(fields: &str) -> Payload {
        parse(&os_json(&format!(
            r#"{{"conversationId":"s","workspacePaths":["/w","/w/deep","/other"],{fields}}}"#
        )))
        .unwrap()
    }

    #[test]
    fn only_absolute_workspaces_and_identified_conversations_are_checked() {
        let start = parse(&os_json(
            r#"{"conversationId":"s","workspacePaths":["/w","rel","/w"]}"#,
        ))
        .unwrap();
        assert_eq!(start.event, Event::Start);
        assert_eq!(start.roots, [abs("/w")]);

        let unidentified = parse(&os_json(r#"{"workspacePaths":["/w"]}"#)).unwrap();
        assert_eq!(unidentified.event, Event::Ignore);
        let relative = parse(r#"{"conversationId":"s","workspacePaths":["rel"]}"#).unwrap();
        assert_eq!(relative.event, Event::Ignore);
    }

    #[test]
    fn idle_stop_without_a_conversation_is_ineligible() {
        let input = os_json(
            r#"{"workspacePaths":["/w"],"fullyIdle":true,"terminationReason":"model_stop"}"#,
        );

        let parsed = parse(&input).unwrap();

        assert_eq!(
            parsed.event,
            Event::Stop {
                eligible: false,
                continuation_active: None,
            }
        );
    }

    #[test]
    fn tool_call_and_model_invocation_use_distinct_payload_fields() {
        let edit = decode(r#""toolCall":{"name":"edit_file","args":{"Path":"a.rs"}}"#);
        assert!(matches!(edit.event, Event::Edit(_)));
        let before = decode(r#""invocationNum":0"#);
        assert_eq!(before.event, Event::BeforeModel);
    }

    #[test]
    fn documented_and_current_tools_resolve_paths_in_the_owning_workspace() {
        for (name, field, path, root) in [
            ("write_file", "Path", "a.rs", "/w"),
            ("edit_file", "Path", "/other/a.rs", "/other"),
            ("write_to_file", "TargetFile", "/w/a.rs", "/w"),
            (
                "replace_file_content",
                "TargetFile",
                "/w/deep/a.rs",
                "/w/deep",
            ),
            ("multi_replace_file_content", "TargetFile", "/w/a.rs", "/w"),
        ] {
            let payload = decode(&format!(
                r#""stepIdx":1,"toolCall":{{"name":"{name}","args":{{"{field}":"{path}"}}}}"#
            ));
            let path = if path == "a.rs" { "/w/a.rs" } else { path };
            assert_eq!(
                payload.event,
                Event::Edit(EditRequest::new(abs(path), abs(root)).with_session(Some("s".into())))
            );
        }
    }

    #[test]
    fn failed_artifact_and_outside_workspace_edits_are_ignored() {
        for fields in [
            r#""stepIdx":1,"error":"failed","toolCall":{"name":"edit_file","args":{"Path":"a.rs"}}"#,
            r#""stepIdx":1,"toolCall":{"name":"write_to_file","args":{"TargetFile":"a.rs","IsArtifact":true}}"#,
            r#""stepIdx":1,"toolCall":{"name":"write_file","args":{"Path":"../outside.rs"}}"#,
            r#""stepIdx":1,"toolCall":{"name":"view_file","args":{"Path":"a.rs"}}"#,
            r#""stepIdx":1"#,
        ] {
            assert_eq!(decode(fields).event, Event::Ignore);
        }
    }

    #[test]
    fn stop_is_eligible_for_idle_no_tool_call_with_empty_error() {
        let parsed = decode(
            r#""executionNum":0,"fullyIdle":true,"terminationReason":"NO_TOOL_CALL","error":"""#,
        );

        assert_eq!(
            parsed.event,
            Event::Stop {
                eligible: true,
                continuation_active: None,
            }
        );
    }

    #[test]
    fn stop_is_eligible_for_idle_model_stop() {
        let parsed =
            decode(r#""executionNum":0,"fullyIdle":true,"terminationReason":"model_stop""#);

        assert_eq!(
            parsed.event,
            Event::Stop {
                eligible: true,
                continuation_active: None,
            }
        );
    }

    #[test]
    fn stop_is_ineligible_when_runtime_error_is_present() {
        let parsed = decode(
            r#""executionNum":0,"fullyIdle":true,"terminationReason":"model_stop","error":"failed""#,
        );

        assert_eq!(
            parsed.event,
            Event::Stop {
                eligible: false,
                continuation_active: None,
            }
        );
    }

    #[test]
    fn stop_is_ineligible_when_not_fully_idle() {
        let parsed =
            decode(r#""executionNum":0,"fullyIdle":false,"terminationReason":"model_stop""#);

        assert_eq!(
            parsed.event,
            Event::Stop {
                eligible: false,
                continuation_active: None,
            }
        );
    }

    #[test]
    fn stop_is_ineligible_for_error_termination_reason() {
        let parsed = decode(r#""executionNum":0,"fullyIdle":true,"terminationReason":"error""#);

        assert_eq!(
            parsed.event,
            Event::Stop {
                eligible: false,
                continuation_active: None,
            }
        );
    }

    #[test]
    fn reads_native_model_name_on_session_start() {
        let parsed = decode(r#""modelName":"gemini-4-neon-low""#);

        assert_eq!(parsed.event, Event::Start);
        assert_eq!(parsed.model.model.as_deref(), Some("gemini-4-neon-low"));
    }

    #[test]
    fn reads_native_model_name_on_pre_invocation() {
        let parsed = decode(r#""invocationNum":1,"modelName":"gemini-4-neon-low""#);

        assert_eq!(parsed.event, Event::BeforeModel);
        assert_eq!(parsed.model.model.as_deref(), Some("gemini-4-neon-low"));
    }

    #[test]
    fn reads_native_model_name_on_stop() {
        let parsed = decode(
            r#""executionNum":0,"fullyIdle":true,"terminationReason":"model_stop","modelName":"gemini-4-neon-low""#,
        );

        assert_eq!(
            parsed.event,
            Event::Stop {
                eligible: true,
                continuation_active: None,
            }
        );
        assert_eq!(parsed.model.model.as_deref(), Some("gemini-4-neon-low"));
    }

    #[test]
    fn falls_back_to_model_when_model_name_is_blank() {
        let parsed = decode(r#""modelName":"  ","model":"gemini-4-pro""#);

        assert_eq!(parsed.model.model.as_deref(), Some("gemini-4-pro"));
    }

    #[test]
    fn extracts_model_hint_fields_and_cleans_absent_or_empty_session() {
        // Arrange / Act
        let parsed = parse(&os_json(
            r#"{"conversationId":"s","workspacePaths":["/w","/other"],"modelName":"gemini-4-neon-low","transcriptPath":"t.jsonl"}"#,
        ))
        .unwrap();

        // Assert
        assert_eq!(parsed.model.model.as_deref(), Some("gemini-4-neon-low"));
        assert_eq!(parsed.model.transcript, Some(abs("/w/t.jsonl")));
        assert_eq!(parsed.model.session.as_deref(), Some("s"));
        assert_eq!(parsed.model.cwd, Some(abs("/w")));
        assert_eq!(parsed.model.roots, vec![abs("/w"), abs("/other")]);

        // Absent and empty conversationId both yield no session hint.
        let absent = parse(&os_json(r#"{"workspacePaths":["/w"]}"#)).unwrap();
        assert_eq!(absent.model.session, None);
        assert_eq!(absent.model.cwd, Some(abs("/w")));
        assert_eq!(absent.model.roots, vec![abs("/w")]);

        let empty = parse(&os_json(r#"{"conversationId":"","workspacePaths":["/w"]}"#)).unwrap();
        assert_eq!(empty.model.session, None);

        // Relative-only workspace paths leave cwd, roots, and relative transcript unset.
        let relative =
            parse(r#"{"conversationId":"s","workspacePaths":["rel"],"transcriptPath":"t.jsonl"}"#)
                .unwrap();
        assert_eq!(relative.model.session.as_deref(), Some("s"));
        assert_eq!(relative.model.cwd, None);
        assert!(relative.model.roots.is_empty());
        assert_eq!(relative.model.transcript, None);
    }

    #[test]
    fn run_command_parses_non_blank_commands_and_ignores_blank_ones() {
        let shell = decode(
            r#""stepIdx":1,"toolCall":{"name":"run_command","args":{"CommandLine":"echo x > a.rs","Cwd":"sub"}}"#,
        );
        assert_eq!(
            shell.event,
            Event::ShellCommand {
                command: "echo x > a.rs".into(),
                root: abs("/w/sub"),
            }
        );

        let blank =
            decode(r#""stepIdx":1,"toolCall":{"name":"run_command","args":{"CommandLine":"   "}}"#);
        assert_eq!(blank.event, Event::Ignore);
    }

    #[test]
    fn hook_event_name_dispatches_session_start() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"SessionStart"}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.event, Event::Start);
        assert_eq!(parsed.hook_event_name.as_deref(), Some("SessionStart"));
        assert_eq!(parsed.drop_reason, None);
    }

    #[test]
    fn hook_event_name_dispatches_pre_invocation_without_invocation_num() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PreInvocation"}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.event, Event::BeforeModel);
        assert_eq!(parsed.drop_reason, None);
    }

    #[test]
    fn hook_event_name_dispatches_post_tool_use_edit() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"edit_file","args":{"Path":"/w/src/lib.rs"}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::Edit(
                EditRequest::new(abs("/w/src/lib.rs"), abs("/w")).with_session(Some("s".into()))
            )
        );
        assert_eq!(parsed.drop_reason, None);
    }

    #[test]
    fn hook_event_name_dispatches_stop_with_continuation_active_false() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"Stop","fullyIdle":true,"terminationReason":"NO_TOOL_CALL","continuationActive":false}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::Stop {
                eligible: true,
                continuation_active: Some(false),
            }
        );
        assert_eq!(parsed.drop_reason, None);
    }

    #[test]
    fn hook_event_name_dispatches_stop_with_continuation_active_true() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"Stop","executionNum":1,"fullyIdle":true,"terminationReason":"NO_TOOL_CALL","continuationActive":true}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::Stop {
                eligible: true,
                continuation_active: Some(true),
            }
        );
        assert_eq!(parsed.drop_reason, None);
    }

    #[test]
    fn hook_event_name_ignores_post_invocation_even_when_invocation_num_is_present() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostInvocation","invocationNum":0,"initialNumSteps":1}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.event, Event::Ignore);
        assert_eq!(parsed.drop_reason, Some("unhandled_hook_event"));
    }

    #[test]
    fn hook_event_name_ignores_pre_tool_use_even_when_tool_call_is_present() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PreToolUse","stepIdx":3,"toolCall":{"name":"edit_file","args":{"Path":"/w/a.rs"}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.event, Event::Ignore);
        assert_eq!(parsed.drop_reason, Some("unhandled_hook_event"));
    }

    #[test]
    fn cwd_fallback_resolves_workspace_when_workspace_paths_is_empty() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":[],"cwd":"/w","hookEventName":"PostToolUse","toolCall":{"name":"edit_file","args":{"Path":"src/lib.rs"}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.roots, vec![abs("/w")]);
        assert_eq!(parsed.model.cwd, Some(abs("/w")));
        assert_eq!(
            parsed.event,
            Event::Edit(
                EditRequest::new(abs("/w/src/lib.rs"), abs("/w")).with_session(Some("s".into()))
            )
        );
    }

    #[test]
    fn cwd_fallback_resolves_workspace_when_workspace_paths_only_contains_relative_entries() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["relative"],"cwd":"/w","hookEventName":"PreInvocation","invocationNum":0}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.roots, vec![abs("/w")]);
        assert_eq!(parsed.event, Event::BeforeModel);
    }

    #[test]
    fn relative_cwd_fallback_still_ignores_when_workspace_paths_is_empty() {
        let raw = r#"{"conversationId":"s","workspacePaths":[],"cwd":"relative","hookEventName":"SessionStart"}"#;

        let parsed = parse(raw).unwrap();

        assert!(parsed.roots.is_empty());
        assert_eq!(parsed.event, Event::Ignore);
        assert_eq!(parsed.drop_reason, Some("missing_roots"));
    }

    #[test]
    fn tool_args_accepts_camel_case_target_file() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"write_to_file","args":{"targetFile":"/w/a.rs"}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::Edit(EditRequest::new(abs("/w/a.rs"), abs("/w")).with_session(Some("s".into())))
        );
    }

    #[test]
    fn tool_args_accepts_snake_case_target_file() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"replace_file_content","args":{"target_file":"/w/a.rs"}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::Edit(EditRequest::new(abs("/w/a.rs"), abs("/w")).with_session(Some("s".into())))
        );
    }

    #[test]
    fn tool_args_accepts_lowercase_path() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"edit_file","args":{"path":"/w/a.rs"}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::Edit(EditRequest::new(abs("/w/a.rs"), abs("/w")).with_session(Some("s".into())))
        );
    }

    #[test]
    fn tool_args_ignores_camel_case_is_artifact() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"write_to_file","args":{"targetFile":"/w/a.rs","isArtifact":true}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.event, Event::Ignore);
        assert_eq!(parsed.drop_reason, Some("artifact_edit"));
    }

    #[test]
    fn tool_args_ignores_snake_case_is_artifact() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"write_to_file","args":{"target_file":"/w/a.rs","is_artifact":true}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.event, Event::Ignore);
        assert_eq!(parsed.drop_reason, Some("artifact_edit"));
    }

    #[test]
    fn tool_args_ignores_agy_164_artifact_metadata_writes() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"write_file","args":{"Path":"/w/plan.md","ArtifactMetadata":{"Summary":"plan","UserFacing":true,"RequestFeedback":false}}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.event, Event::Ignore);
        assert_eq!(parsed.drop_reason, Some("artifact_edit"));
    }

    #[test]
    fn tool_args_ignores_camel_case_artifact_metadata() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"write_file","args":{"Path":"/w/plan.md","artifactMetadata":{}}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.event, Event::Ignore);
        assert_eq!(parsed.drop_reason, Some("artifact_edit"));
    }

    #[test]
    fn tool_args_ignores_snake_case_artifact_metadata() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"write_file","args":{"Path":"/w/plan.md","artifact_metadata":{}}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(parsed.event, Event::Ignore);
        assert_eq!(parsed.drop_reason, Some("artifact_edit"));
    }

    #[test]
    fn tool_args_accepts_snake_case_command_line_and_working_directory() {
        let raw = os_json(
            r#"{"conversationId":"s","workspacePaths":["/w"],"hookEventName":"PostToolUse","toolCall":{"name":"run_command","args":{"command_line":"echo ok","working_directory":"sub"}}}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::ShellCommand {
                command: "echo ok".into(),
                root: abs("/w/sub"),
            }
        );
    }

    #[test]
    fn live_agy_164_edit_file_post_tool_use_fixture_parses_to_edit() {
        let raw = os_json(
            r#"{"artifactDirectoryPath":"/brain/s","conversationId":"5255b1ed-e3f1-4050-b65e-ab52d6d72d40","cwd":"/w","error":"","hookEventName":"PostToolUse","lastUserInput":"edit hello","modelName":"gemini-4-neon-high","result":"Made 1 replacement in /w/src/lib.rs starting at line 1 (+1/-1 lines).","rootConversationId":"5255b1ed-e3f1-4050-b65e-ab52d6d72d40","stepIdx":3,"toolCall":{"args":{"Path":"/w/src/lib.rs","Replacement":"b","Target":"a"},"id":"call_1","name":"edit_file"},"transcriptPath":"/brain/s/transcript_full.jsonl","workspacePaths":["/w"]}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::Edit(
                EditRequest::new(abs("/w/src/lib.rs"), abs("/w"))
                    .with_session(Some("5255b1ed-e3f1-4050-b65e-ab52d6d72d40".into()))
            )
        );
        assert_eq!(parsed.model.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(parsed.drop_reason, None);
    }

    #[test]
    fn live_agy_164_write_file_post_tool_use_fixture_parses_to_edit() {
        let raw = os_json(
            r#"{"artifactDirectoryPath":"/brain/s","conversationId":"5255b1ed-e3f1-4050-b65e-ab52d6d72d40","cwd":"/w","error":"","hookEventName":"PostToolUse","lastUserInput":"create file","modelName":"gemini-4-neon-high","result":"Created file.","rootConversationId":"5255b1ed-e3f1-4050-b65e-ab52d6d72d40","stepIdx":4,"toolCall":{"args":{"Content":"created","Path":"/w/created.rs"},"id":"call_2","name":"write_file"},"transcriptPath":"/brain/s/transcript_full.jsonl","workspacePaths":["/w"]}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::Edit(
                EditRequest::new(abs("/w/created.rs"), abs("/w"))
                    .with_session(Some("5255b1ed-e3f1-4050-b65e-ab52d6d72d40".into()))
            )
        );
    }

    #[test]
    fn live_agy_164_run_command_post_tool_use_fixture_parses_to_shell_command() {
        let raw = os_json(
            r#"{"artifactDirectoryPath":"/brain/s","conversationId":"5255b1ed-e3f1-4050-b65e-ab52d6d72d40","cwd":"/w","error":"","hookEventName":"PostToolUse","lastUserInput":"run echo","modelName":"gemini-4-neon-high","result":"Command exited with code 0.\n","rootConversationId":"5255b1ed-e3f1-4050-b65e-ab52d6d72d40","stepIdx":5,"toolCall":{"args":{"CommandLine":"echo probe-ok","WaitMsBeforeAsync":5000,"toolSummary":"Echo probe status"},"id":"call_3","name":"run_command"},"transcriptPath":"/brain/s/transcript_full.jsonl","workspacePaths":["/w"]}"#,
        );

        let parsed = parse(&raw).unwrap();

        assert_eq!(
            parsed.event,
            Event::ShellCommand {
                command: "echo probe-ok".into(),
                root: abs("/w"),
            }
        );
    }

    #[test]
    fn edit_tools_matcher_contains_every_file_edit_tool_and_run_command() {
        assert_eq!(
            EDIT_TOOLS,
            format!("^({}|run_command)$", FILE_EDIT_TOOLS.join("|"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_command_keeps_symlinked_root_while_edits_canonicalize_it() {
        use std::os::unix::fs::symlink;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "hookah-ag-payload-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let real = base.join("real");
        let link = base.join("link");
        std::fs::create_dir_all(&real).unwrap();
        symlink(&real, &link).unwrap();

        let shell_input = format!(
            r#"{{"conversationId":"s","workspacePaths":[{root}],"stepIdx":1,"toolCall":{{"name":"run_command","args":{{"CommandLine":"echo x > a.rs"}}}}}}"#,
            root = serde_json::to_string(&link).unwrap(),
        );
        let shell = parse(&shell_input).unwrap();
        assert_eq!(shell.roots, vec![normalize(&link)]);
        assert_eq!(
            shell.event,
            Event::ShellCommand {
                command: "echo x > a.rs".into(),
                root: normalize(&link),
            }
        );

        let edit_input = format!(
            r#"{{"conversationId":"s","workspacePaths":[{root}],"stepIdx":1,"toolCall":{{"name":"edit_file","args":{{"Path":"a.rs"}}}}}}"#,
            root = serde_json::to_string(&link).unwrap(),
        );
        let edit = parse(&edit_input).unwrap();
        let canonical = canonical_dir(&real);
        assert_eq!(edit.roots, vec![canonical.clone()]);
        assert_eq!(
            edit.event,
            Event::Edit(
                EditRequest::new(canonical.join("a.rs"), canonical).with_session(Some("s".into()))
            )
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
