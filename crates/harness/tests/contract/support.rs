//! Shared specs, payload helpers, and contract assertions for harness tests.

use std::path::PathBuf;

use hookah_application::{EditRequest, Outcome, StartRequest, StopRequest};
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::toolchain::CheckKind;
use hookah_domain::verdict::{Notice, Report, Verdict};
use hookah_harness::protocol::{Harness, Invocation, Response};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockingMode {
    HardBlock,
    ContinueDirective,
    InjectedFeedback,
    AdvisoryOnly,
    None,
}

#[derive(Clone, Copy)]
pub struct Spec {
    pub plugin: bool,
    pub start: &'static str,
    pub edit: &'static str,
    pub batch: bool,
    pub stop0: &'static str,
    pub stop1: &'static str,
    pub shell: &'static str,
    pub ptr: &'static str,
}

pub const CLAUDE_SPEC: Spec = Spec {
    plugin: false,
    start: r#"{"hook_event_name":"SessionStart","session_id":"s","cwd":"/w","model":"M"}"#,
    edit: r#"{"hook_event_name":"PostToolUse","tool_name":"Write","session_id":"s","cwd":"/w","model":"M","tool_input":{"file_path":"src/a.rs"}}"#,
    batch: false,
    stop0: r#"{"hook_event_name":"Stop","session_id":"s","cwd":"/w","stop_hook_active":false}"#,
    stop1: r#"{"hook_event_name":"Stop","session_id":"s","cwd":"/w","stop_hook_active":true}"#,
    shell: r#"{"hook_event_name":"PostToolUse","tool_name":"Bash","cwd":"/w","session_id":"s","tool_input":{"command":"echo hi > src/a.rs"}}"#,
    ptr: "/hookSpecificOutput/additionalContext",
};

pub const CODEX_SPEC: Spec = Spec {
    edit: r#"{"hook_event_name":"PostToolUse","tool_name":"apply_patch","session_id":"s","cwd":"/w","model":"M","tool_input":{"command":"*** Begin Patch\n*** Add File: src/a.rs\n+x\n*** End Patch"}}"#,
    batch: true,
    ..CLAUDE_SPEC
};

pub const CURSOR_SPEC: Spec = Spec {
    plugin: false,
    start: r#"{"hook_event_name":"sessionStart","session_id":"s","workspace_roots":["/w"],"model":"M"}"#,
    edit: r#"{"hook_event_name":"afterFileEdit","conversation_id":"s","workspace_roots":["/w"],"model":"M","file_path":"src/a.rs"}"#,
    batch: false,
    stop0: r#"{"hook_event_name":"stop","conversation_id":"s","workspace_roots":["/w"],"status":"completed","loop_count":0}"#,
    stop1: r#"{"hook_event_name":"stop","conversation_id":"s","workspace_roots":["/w"],"status":"completed","loop_count":1}"#,
    shell: r#"{"hook_event_name":"afterShellExecution","command":"echo hi > src/a.rs","workspace_roots":["/w"],"session_id":"s"}"#,
    ptr: "/additional_context",
};

pub const KIMI_SPEC: Spec = Spec {
    edit: r#"{"hook_event_name":"PostToolUse","tool_name":"Write","session_id":"s","cwd":"/w","model":"M","tool_input":{"path":"src/a.rs"}}"#,
    stop0: r#"{"hook_event_name":"Stop","cwd":"/w"}"#,
    stop1: "",
    shell: r#"{"hook_event_name":"PostToolUse","tool_name":"Shell","cwd":"/w","session_id":"s","tool_input":{"command":"echo hi > src/a.rs"}}"#,
    ptr: "",
    ..CLAUDE_SPEC
};

pub const PLUGIN_SPEC: Spec = Spec {
    plugin: true,
    start: r#"{"v":1,"event":"start","cwd":"/w","session_id":"s","model":"M"}"#,
    edit: r#"{"v":1,"event":"edit","cwd":"/w","session_id":"s","model":"M","files":["src/a.rs"]}"#,
    batch: false,
    stop0: r#"{"v":1,"event":"stop","cwd":"/w","session_id":"s","already_continuing":false}"#,
    stop1: r#"{"v":1,"event":"stop","cwd":"/w","session_id":"s","already_continuing":true}"#,
    shell: r#"{"v":1,"event":"shell","cwd":"/w","session_id":"s","command":"echo hi > src/a.rs"}"#,
    ptr: "/model_text",
};

pub const BAD_CLAUDE_STOP: &str = r#"{"hook_event_name":"Stop"}"#;
pub const BAD_CLAUDE_EDIT: &str =
    r#"{"hook_event_name":"PostToolUse","tool_name":"Write","tool_input":{"file_path":"a.rs"}}"#;
pub const BAD_CODEX_EDIT: &str = r#"{"hook_event_name":"PostToolUse","tool_name":"apply_patch","tool_input":{"command":"*** Add File: a.rs"}}"#;
pub const BAD_CURSOR_STOP: &str = r#"{"hook_event_name":"stop","status":"completed"}"#;
pub const BAD_CURSOR_EDIT: &str = r#"{"hook_event_name":"afterFileEdit","file_path":"a.rs"}"#;
pub const BAD_KIMI_EDIT: &str =
    r#"{"hook_event_name":"PostToolUse","tool_name":"Write","tool_input":{"path":"a.rs"}}"#;
pub const BAD_PLUGIN_NO_V: &str = r#"{"event":"edit","cwd":"/w","files":["a.rs"]}"#;
pub const BAD_PLUGIN_V2: &str = r#"{"v":2,"event":"edit","cwd":"/w","files":["a.rs"]}"#;
pub const BAD_PLUGIN_STOP: &str = r#"{"v":1,"event":"stop"}"#;
pub const BAD_PLUGIN_EDIT: &str = r#"{"v":1,"event":"edit","files":["src/a.rs"]}"#;

pub const PLUGIN_SONNET: &str = "anthropic/claude-sonnet-4-6";
pub const PLUGIN_OPUS: &str = "anthropic/claude-opus-4-6";
pub const CLAUDE_SONNET: &str = "claude-sonnet-4-6";
pub const SHELL_ADVISORY: &str = "shell advisory";

pub fn outcome(verdict: Verdict, notices: Vec<Notice>) -> Outcome {
    Outcome { verdict, notices }
}

pub fn fail(notices: Vec<Notice>) -> Outcome {
    let finding = Finding::new(
        CheckKind::Lint,
        Severity::Error,
        Location::line("src/a.rs", 3),
        "unused",
    );
    outcome(
        Verdict::Fail(Report::new(vec![finding], 20).unwrap_or_else(|| panic!("report"))),
        notices,
    )
}

pub fn abs(path: &str) -> PathBuf {
    PathBuf::from(if cfg!(windows) && path.starts_with('/') {
        format!("C:{path}")
    } else {
        path.into()
    })
}

pub fn os(raw: &str) -> String {
    raw.replace("\"/", if cfg!(windows) { "\"C:/" } else { "\"/" })
}

pub fn fmt_m(template: &str, model: &str) -> String {
    os(&template.replace("\"M\"", &format!("\"{model}\"")))
}

pub fn json(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|e| panic!("{raw:?}: {e}"))
}

pub fn parse_ok(harness: &dyn Harness, raw: &str, name: &str) -> Invocation {
    harness
        .parse(&os(raw))
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

pub fn start_invocation() -> Invocation {
    Invocation::Start(StartRequest::new(abs("/w"), "s"))
}

pub fn edit_invocation(batch: bool) -> Invocation {
    let req = EditRequest::new(abs("/w/src/a.rs"), abs("/w")).with_session(Some("s".into()));
    if batch {
        Invocation::EditBatch(vec![req])
    } else {
        Invocation::Edit(req)
    }
}

pub fn stop_invocation() -> Invocation {
    Invocation::Stop {
        request: StopRequest::new(abs("/w")).with_session(Some("s".into())),
        already_continuing: false,
    }
}

pub fn synthetic_stop_invocation() -> Invocation {
    Invocation::Stop {
        request: StopRequest::new(abs("/w")),
        already_continuing: false,
    }
}

pub fn shell_invocation() -> Invocation {
    Invocation::ShellCommand {
        command: "echo hi > src/a.rs".into(),
        cwd: Some(abs("/w")),
        session: Some("s".into()),
    }
}

pub fn has(response: &Response, needle: &str) -> bool {
    response.stdout.contains(needle) || response.stderr.contains(needle)
}

pub fn classify_json(value: &Value) -> BlockingMode {
    let dec = value.get("decision").and_then(Value::as_str);
    let cont = matches!(dec, Some("block" | "continue"))
        || value.get("block").and_then(Value::as_bool) == Some(true)
        || value
            .get("followup_message")
            .and_then(Value::as_str)
            .is_some();
    if cont {
        return BlockingMode::ContinueDirective;
    }
    let ctx = value
        .pointer("/hookSpecificOutput/additionalContext")
        .and_then(Value::as_str)
        .is_some()
        || value.get("injectSteps").and_then(Value::as_array).is_some();
    if ctx {
        BlockingMode::InjectedFeedback
    } else {
        BlockingMode::None
    }
}

pub fn classify(response: &Response) -> BlockingMode {
    if response.exit_code == 2 {
        return BlockingMode::HardBlock;
    }
    if let Ok(value) = serde_json::from_str::<Value>(&response.stdout) {
        return classify_json(&value);
    }
    if !response.stdout.is_empty() {
        BlockingMode::InjectedFeedback
    } else if !response.stderr.is_empty() {
        BlockingMode::AdvisoryOnly
    } else {
        BlockingMode::None
    }
}

pub fn assert_degraded_safe(response: &Response, needle: &str, name: &str) {
    let non_blocking = !matches!(
        classify(response),
        BlockingMode::HardBlock | BlockingMode::ContinueDirective
    );
    assert!(
        response.exit_code == 0 && non_blocking && has(response, needle),
        "{name}: unexpected degraded response {response:?}"
    );
}

pub fn assert_start_pass(plugin: bool, response: &Response, name: &str) {
    assert_eq!(response.exit_code, 0, "{name}");
    assert!(response.stderr.is_empty(), "{name}");
    if !plugin {
        assert!(response.stdout.is_empty(), "{name}");
        return;
    }
    let value = json(&response.stdout);
    assert_eq!(value["block"], false, "{name}");
    assert!(value.get("model_text").is_none(), "{name}");
}

pub fn assert_start_degraded(plugin: bool, response: &Response, needle: &str, name: &str) {
    assert_eq!(response.exit_code, 0, "{name}");
    if !plugin {
        assert!(
            response.stdout.is_empty() && has(response, needle),
            "{name}"
        );
        return;
    }
    let value = json(&response.stdout);
    assert_eq!(value["block"], false, "{name}");
    assert!(value.get("model_text").is_none(), "{name}");
    assert!(
        value["user_text"].as_str().unwrap_or("").contains(needle),
        "{name}"
    );
}

pub fn assert_shell_advisory(ptr: &str, response: &Response, expected: &str, name: &str) {
    assert_eq!(response.exit_code, 0, "{name}");
    assert!(response.stderr.is_empty(), "{name}");
    assert!(!response.stdout.contains("unused"), "{name}");
    if ptr.is_empty() {
        assert_eq!(response.stdout.trim_end(), expected, "{name}");
        return;
    }
    let value = json(&response.stdout);
    let non_blocking = !matches!(
        classify_json(&value),
        BlockingMode::HardBlock | BlockingMode::ContinueDirective
    );
    assert_eq!(
        value.pointer(ptr).and_then(Value::as_str),
        Some(expected),
        "{name}"
    );
    assert!(non_blocking, "{name}");
}
