//! End-to-end tests of the `hookah` binary in hook mode.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run(args: &[&str], stdin: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hookah"));
    command
        .args(args)
        .env_remove("HOOKAH_MODELS")
        .env("HOOKAH_SHELL_GUARD", "on");
    run_process(&mut command, stdin)
}

fn run_process(command: &mut Command, stdin: &str) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hookah");
    // The child may exit before reading everything; ignore a broken pipe.
    let _ = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes());
    child.wait_with_output().expect("wait")
}

/// An absolute directory that does not exist. A Windows path needs a drive to count as absolute.
const NOWHERE: &str = if cfg!(windows) {
    "C:/nonexistent"
} else {
    "/nonexistent"
};

#[test]
fn edit_payload_outside_any_project_passes_silently() {
    let payload = format!(
        r#"{{"session_id":"s","cwd":"{NOWHERE}","hook_event_name":"PostToolUse",
        "tool_name":"Edit","tool_input":{{"file_path":"{NOWHERE}/a.rs"}}}}"#
    );
    let out = run(&["hook", "claude"], &payload);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

#[test]
fn stop_payload_passes() {
    let payload = format!(
        r#"{{"session_id":"s","cwd":"{NOWHERE}","hook_event_name":"Stop",
        "stop_hook_active":false}}"#
    );
    assert_eq!(run(&["hook", "claude"], &payload).status.code(), Some(0));
}

#[test]
fn garbage_payload_fails_open_with_a_warning() {
    let out = run(&["hook", "claude"], "not json at all");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah: warning"));
}

#[test]
fn shell_write_returns_one_model_advisory_without_running_checks() {
    let payload = r#"{"hook_event_name":"PostToolUse","tool_name":"Bash",
        "tool_input":{"command":"echo bad > 'src/a b.rs'"}}"#;
    let out = run(&["hook", "claude"], payload);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let context = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert_eq!(reply["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert!(!context.contains('\n'));
    assert!(context.contains("run 'hookah check 'src/a b.rs'' BY HAND"));
    assert!(context.ends_with("Use the edit tool next time."));
    assert!(reply.get("decision").is_none());
}

#[test]
fn shell_guard_honors_project_and_user_config_and_environment_precedence() {
    let root = std::env::temp_dir().join(format!("hookah-shell-config-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let project = root.join(".hookah.toml");
    let local = root.join(".hookah.local.toml");
    let user = root.join("user.toml");
    let payload = |command| {
        serde_json::json!({
            "cwd": root, "hook_event_name": "PostToolUse",
            "tool_name": "exec_command", "tool_input": {"cmd": command},
        })
        .to_string()
    };
    let run_shell = |command, setting: Option<&str>| {
        let mut process = Command::new(env!("CARGO_BIN_EXE_hookah"));
        process.args(["hook", "codex"]).env("HOOKAH_CONFIG", &user);
        if let Some(setting) = setting {
            process.env("HOOKAH_SHELL_GUARD", setting);
        } else {
            process.env_remove("HOOKAH_SHELL_GUARD");
        }
        let output = run_process(&mut process, &payload(command));
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        !output.stdout.is_empty()
    };
    let write = "echo x > a.rs";
    std::fs::write(&project, "models = []\n").unwrap();
    assert!(run_shell(write, None));
    assert!(!run_shell("echo '{}' > settings.json", Some("on")));

    std::fs::write(&user, "[shell_guard]\nenabled = false\n").unwrap();
    assert!(!run_shell(write, None));
    std::fs::write(&project, "[shell_guard]\nenabled = true\n").unwrap();
    assert!(run_shell(write, None));
    std::fs::write(&local, "[shell_guard]\nenabled = false\n").unwrap();
    assert!(!run_shell(write, None));
    for enabled in ["on", "1", "true"] {
        assert!(run_shell(write, Some(enabled)));
    }
    std::fs::write(&local, "[shell_guard]\nenabled = true\n").unwrap();
    for disabled in ["off", "0", "false"] {
        assert!(!run_shell(write, Some(disabled)));
    }
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn antigravity_delivers_the_shell_advisory_once_on_the_next_model_call() {
    let root = std::env::temp_dir().join(format!("hookah-shell-agy-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(".hookah.toml"), "models = []\n").unwrap();
    let agy = |mut payload: serde_json::Value| {
        payload["workspacePaths"] = serde_json::json!([root]);
        payload["conversationId"] = serde_json::json!("shell-test");
        let mut process = Command::new(env!("CARGO_BIN_EXE_hookah"));
        process
            .args(["hook", "antigravity"])
            .env_remove("HOOKAH_MODELS")
            .env("HOOKAH_CONFIG", root.join("user.toml"))
            .env("HOOKAH_CACHE_DIR", root.join("cache"))
            .env("HOOKAH_SHELL_GUARD", "on");
        let result = run_process(&mut process, &payload.to_string());
        assert_eq!(result.status.code(), Some(0));
        assert!(result.stderr.is_empty());
        result.stdout
    };

    let failed = serde_json::json!({
        "error": "command failed",
        "toolCall": {"name": "run_command", "args": {"CommandLine": "echo hi > failed.rs"}},
    });
    agy(failed);
    let ignored = serde_json::json!({
        "toolCall": {"name": "run_command", "args": {"CommandLine": "echo hi > README.md"}},
    });
    assert_eq!(agy(ignored), b"{}\n");

    let completed = serde_json::json!({
        "tool_call": {"name": "run_command", "args": {
            "commandLine": "echo x > a.rs", "cwd": root,
        }},
    });
    assert_eq!(agy(completed), b"{}\n");
    let before_model = serde_json::json!({"invocationNum": 2});
    let reply: serde_json::Value = serde_json::from_slice(&agy(before_model.clone())).unwrap();
    let advisory = reply["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(advisory.contains("run 'hookah check a.rs' BY HAND"));
    assert!(!advisory.contains("failed.rs"));
    assert!(!advisory.contains('\n'));
    assert_eq!(agy(before_model), b"{}\n");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn config_hook_explains_shell_advisories_bypass_model_filters() {
    let claude = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "echo hi > a.rs"},
        "cwd": NOWHERE,
        "model": "unknown-model",
    });
    let antigravity = serde_json::json!({
        "conversationId": "shell-config-test",
        "workspacePaths": [NOWHERE],
        "toolCall": {"name": "run_command", "args": {"CommandLine": "echo hi > a.rs"}},
        "modelName": "unknown-model",
    });
    for (harness, payload) in [("claude", claude), ("antigravity", antigravity)] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hookah"));
        command
            .args(["config", "--hook", harness])
            .env("HOOKAH_MODELS", "other-model");
        let out = run_process(&mut command, &payload.to_string());
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("event: shell\n"), "{text}");
        assert!(
            text.contains("models: bypassed for shell advisories"),
            "{text}"
        );
        assert!(text.contains("[shell_guard]"), "{text}");
        assert!(!text.contains("decision: skip"), "{text}");
    }
}

#[test]
fn codex_garbage_fails_open_and_unrelated_tool_is_ignored() {
    let out = run(&["hook", "codex"], "not json at all");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah: warning"));
    let bash = r#"{"cwd":"/nonexistent","hook_event_name":"PostToolUse","tool_name":"Bash",
        "tool_input":{"command":"ls"}}"#;
    let out = run(&["hook", "codex"], bash);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
}

#[test]
fn qoder_garbage_fails_open_and_unrelated_tool_is_ignored() {
    let out = run(&["hook", "qoder"], "not json at all");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah: warning"));
    let bash = r#"{"cwd":"/nonexistent","hook_event_name":"PostToolUse","tool_name":"Bash",
        "tool_input":{"command":"ls"}}"#;
    let out = run(&["hook", "qoder"], bash);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
}

#[test]
fn cursor_garbage_fails_open_and_unrelated_events_are_ignored() {
    let out = run(&["hook", "cursor"], "not json at all");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah: warning"));
    let shell = r#"{"hook_event_name":"beforeShellExecution","workspace_roots":["/nonexistent"],
        "command":"ls"}"#;
    let out = run(&["hook", "cursor"], shell);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
}

#[test]
fn kimi_garbage_fails_open_and_unrelated_tool_is_ignored() {
    let out = run(&["hook", "kimi"], "not json at all");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah: warning"));
    let bash = r#"{"cwd":"/nonexistent","hook_event_name":"PostToolUse","tool_name":"Bash",
        "tool_input":{"command":"ls"}}"#;
    let out = run(&["hook", "kimi"], bash);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
}

#[test]
fn opencode_garbage_and_stale_versions_fail_open() {
    let out = run(&["hook", "opencode"], "not json at all");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah: warning"));
    let stale = r#"{"v":9,"event":"edit","cwd":"/nonexistent","files":["a.ts"]}"#;
    let out = run(&["hook", "opencode"], stale);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("reinstall the plugin"));
}

#[test]
fn opencode_edit_and_stop_answer_with_json() {
    let edit = format!(
        r#"{{"v":1,"event":"edit","cwd":"{NOWHERE}","files":["a.ts"],
        "session_id":"s","already_continuing":false}}"#
    );
    let out = run(&["hook", "opencode"], &edit);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        r#"{"v":1,"block":false}"#
    );
    let stop = format!(r#"{{"v":1,"event":"stop","cwd":"{NOWHERE}","already_continuing":true}}"#);
    let out = run(&["hook", "opencode"], &stop);
    assert_eq!(out.status.code(), Some(0));
    // Not a repository: the stop phase degrades, which warns the user and never blocks.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with(r#"{"v":1,"block":false,"user_text":"hookah: checks incomplete"#));
}

#[test]
fn hermes_garbage_and_stale_versions_fail_open() {
    let out = run(&["hook", "hermes"], "not json at all");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah: warning"));
    let stale = r#"{"v":9,"event":"edit","cwd":"/nonexistent","files":["a.py"]}"#;
    let out = run(&["hook", "hermes"], stale);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah setup hermes"));
}

#[test]
fn hermes_edit_start_and_stop_answer_with_json() {
    let edit =
        format!(r#"{{"v":1,"event":"edit","cwd":"{NOWHERE}","files":["a.py"],"session_id":"s"}}"#);
    let out = run(&["hook", "hermes"], &edit);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        r#"{"v":1,"block":false}"#
    );
    let start = format!(r#"{{"v":1,"event":"start","cwd":"{NOWHERE}","session_id":"s"}}"#);
    let out = run(&["hook", "hermes"], &start);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        r#"{"v":1,"block":false}"#
    );
    let stop = format!(r#"{{"v":1,"event":"stop","cwd":"{NOWHERE}","already_continuing":true}}"#);
    let out = run(&["hook", "hermes"], &stop);
    assert_eq!(out.status.code(), Some(0));
    // Not a repository: the stop phase degrades, which warns the user and never blocks.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with(r#"{"v":1,"block":false,"user_text":"hookah: checks incomplete"#));
}

#[test]
fn plugin_hermes_prints_the_embedded_source() {
    let out = run(&["plugin", "hermes"], "");
    assert_eq!(out.status.code(), Some(0));
    let source = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        source,
        include_str!("../../harness/src/plugins/hermes/plugin.py")
    );
}

#[test]
fn pi_garbage_and_stale_versions_fail_open() {
    let out = run(&["hook", "pi"], "not json at all");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah: warning"));
    let stale = r#"{"v":9,"event":"edit","cwd":"/nonexistent","files":["a.ts"]}"#;
    let out = run(&["hook", "pi"], stale);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("reinstall the extension"));
}

#[test]
fn pi_edit_start_and_stop_answer_with_json() {
    let edit = format!(
        r#"{{"v":1,"event":"edit","cwd":"{NOWHERE}","files":["a.ts"],
        "session_id":"s","already_continuing":false}}"#
    );
    let quiet = r#"{"v":1,"block":false}"#;
    let out = run(&["hook", "pi"], &edit);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), quiet);
    let start = format!(r#"{{"v":1,"event":"start","cwd":"{NOWHERE}","session_id":"s"}}"#);
    let out = run(&["hook", "pi"], &start);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), quiet);
    let stop = format!(r#"{{"v":1,"event":"stop","cwd":"{NOWHERE}","already_continuing":true}}"#);
    let out = run(&["hook", "pi"], &stop);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with(r#"{"v":1,"block":false,"user_text":"hookah: checks incomplete"#));
}

#[test]
fn plugin_pi_refuses_out_because_it_is_one_file() {
    let out = run(&["plugin", "pi", "--out", "somewhere"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("the Pi extension is one file"));
}

#[test]
fn plugin_pi_prints_the_embedded_source() {
    let out = run(&["plugin", "pi"], "");
    assert_eq!(out.status.code(), Some(0));
    let source = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        source,
        include_str!("../../harness/src/plugins/pi/extension.ts")
    );
}

#[test]
fn plugin_opencode_prints_the_embedded_source() {
    let out = run(&["plugin", "opencode"], "");
    assert_eq!(out.status.code(), Some(0));
    let source = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        source,
        include_str!("../../harness/src/plugins/opencode/plugin.ts")
    );
    assert!(run(&["plugin", "nonsense"], "").status.code() != Some(0));
}

#[test]
fn bad_hook_arguments_fail_open() {
    assert_eq!(run(&["hook", "nonsense"], "").status.code(), Some(0));
}

#[test]
fn detect_reports_no_project() {
    let out = run(&["detect", "/nonexistent/a.rs"], "");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("no project found"));
}

#[test]
fn check_passes_when_nothing_is_wrong() {
    let out = run(&["check", "/nonexistent/a.rs"], "");
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn bad_check_arguments_exit_nonzero() {
    assert_ne!(run(&["check"], "").status.code(), Some(0));
}

#[test]
fn openclaw_speaks_the_plugin_contract_and_fails_open() {
    let out = run(&["hook", "openclaw"], "not json at all");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah: warning"));
    let stale = r#"{"v":9,"event":"edit","cwd":"/nonexistent","files":["a.ts"]}"#;
    let out = run(&["hook", "openclaw"], stale);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah plugin openclaw"));
    let quiet = r#"{"v":1,"block":false}"#;
    let edit = format!(
        r#"{{"v":1,"event":"edit","cwd":"{NOWHERE}","files":["{NOWHERE}/a.ts"],
        "session_id":"s","already_continuing":false}}"#
    );
    let out = run(&["hook", "openclaw"], &edit);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), quiet);
    let start = format!(r#"{{"v":1,"event":"start","cwd":"{NOWHERE}","session_id":"s"}}"#);
    let out = run(&["hook", "openclaw"], &start);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), quiet);
}

#[test]
fn plugin_openclaw_prints_the_embedded_source_and_refuses_out() {
    let out = run(&["plugin", "openclaw"], "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        include_str!("../../harness/src/plugins/openclaw/plugin.js")
    );
    let out = run(&["plugin", "openclaw", "--out", "somewhere"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("hookah setup openclaw"));
}

fn run_antigravity_with_trace(trace_target: &std::ffi::OsStr, session: &str) -> Output {
    let payload = serde_json::json!({
        "conversationId": session,
        "workspacePaths": [],
        "hookEventName": "SessionStart",
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_hookah"));
    command
        .args(["hook", "antigravity"])
        .env("HOOKAH_HOOK_TRACE", trace_target)
        .env_remove("HOOKAH_MODELS");
    run_process(&mut command, &payload.to_string())
}

#[test]
fn antigravity_hook_trace_env_writes_jsonl_to_file_without_polluting_stdout() {
    let dir = std::env::temp_dir().join(format!("hookah-agy-trace-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let trace_path = dir.join("trace.jsonl");

    let out = run_antigravity_with_trace(trace_path.as_os_str(), "env-trace-file");
    let stdout_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let trace_raw = std::fs::read_to_string(&trace_path).unwrap();
    let trace_json: serde_json::Value = serde_json::from_str(trace_raw.trim()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert_eq!(stdout_json, serde_json::json!({}));
    assert_eq!(trace_json["hookEventName"], "SessionStart");
    assert_eq!(trace_json["session"], "env-trace-file");
    assert_eq!(trace_json["event"], "ignore");
    assert_eq!(trace_json["decision"], "acknowledge");
    assert_eq!(trace_json["reason"], "missing_roots");
}

#[test]
fn antigravity_hook_trace_env_writes_jsonl_to_stderr_without_polluting_stdout() {
    let out = run_antigravity_with_trace(std::ffi::OsStr::new("stderr"), "env-trace-stderr");
    let stdout_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let stderr_text = String::from_utf8(out.stderr).unwrap();
    let trace_json: serde_json::Value = serde_json::from_str(stderr_text.trim()).unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout_json, serde_json::json!({}));
    assert_eq!(trace_json["hookEventName"], "SessionStart");
    assert_eq!(trace_json["session"], "env-trace-stderr");
    assert_eq!(trace_json["decision"], "acknowledge");
    assert_eq!(trace_json["reason"], "missing_roots");
}

#[cfg(unix)]
fn assert_clean_ack(out: Output) {
    let stdout_text = String::from_utf8(out.stdout).unwrap();
    let stdout_json: serde_json::Value = serde_json::from_str(&stdout_text).unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert_eq!(stdout_text, "{}\n");
    assert_eq!(stdout_json, serde_json::json!({}));
}

#[cfg(unix)]
#[test]
fn antigravity_hook_trace_env_rejects_dev_stdout_without_corrupting_stdout() {
    let out =
        run_antigravity_with_trace(std::ffi::OsStr::new("/dev/stdout"), "env-trace-dev-stdout");

    assert_clean_ack(out);
}

#[cfg(unix)]
#[test]
fn antigravity_hook_trace_env_rejects_dev_fd_one_without_corrupting_stdout() {
    let out = run_antigravity_with_trace(std::ffi::OsStr::new("/dev/fd/1"), "env-trace-dev-fd1");

    assert_clean_ack(out);
}

#[test]
fn recommend_cli_prints_json_and_rejects_unknown_ecosystem() {
    let out = run(&["recommend", "--ecosystem", "python", "--json"], "");
    assert_eq!(out.status.code(), Some(0));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["detected_ecosystems"], serde_json::json!([]));
    assert!(
        doc["disclaimer"]
            .as_str()
            .unwrap_or_default()
            .contains("sponsored")
    );
    assert_eq!(doc["stacks"][0]["id"], "python");
    let entries = doc["stacks"][0]["entries"].as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e["kind"] == "unused" && e["recommended"] == "Unref")
    );

    let bad = run(&["recommend", "--ecosystem", "cobol"], "");
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown ecosystem"));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("swift"));

    // Auto-detection scopes output to Node, while --all shows all eight ecosystems.
    let dir = std::env::temp_dir().join(format!("hookah-recommend-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("package.json"), r#"{"name":"app"}"#).unwrap();
    let dir_str = dir.to_string_lossy().into_owned();

    let scoped = run(&["recommend", "--root", &dir_str, "--json"], "");
    assert_eq!(scoped.status.code(), Some(0));
    let scoped_doc: serde_json::Value = serde_json::from_slice(&scoped.stdout).unwrap();
    assert_eq!(
        scoped_doc["detected_ecosystems"],
        serde_json::json!(["node"])
    );
    assert_eq!(scoped_doc["stacks"].as_array().unwrap().len(), 1);

    let all = run(&["recommend", "--root", &dir_str, "--all", "--json"], "");
    assert_eq!(all.status.code(), Some(0));
    let all_doc: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(all_doc["detected_ecosystems"], serde_json::json!([]));
    assert_eq!(all_doc["stacks"].as_array().unwrap().len(), 8);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn session_start_emits_harness_hint_and_respects_opt_out() {
    let dir = std::env::temp_dir().join(format!("hookah-session-hint-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("package.json"), r#"{"name":"empty-app"}"#).unwrap();

    let payload = serde_json::json!({
        "hook_event_name": "SessionStart",
        "session_id": "s-hint",
        "cwd": dir,
    })
    .to_string();

    // Default: emits model context hint for missing quality/testing harness.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
    cmd.args(["hook", "claude"])
        .env("HOOKAH_NO_UPDATE", "1")
        .env_remove("HOOKAH_NO_HINTS");
    let out = run_process(&mut cmd, &payload);
    assert_eq!(out.status.code(), Some(0));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let ctx = json["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert!(ctx.contains("hookah recommend"), "got: {json}");
    assert!(ctx.contains("node"), "got: {json}");

    // Opt-out via HOOKAH_NO_HINTS=1 suppresses the hint.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
    cmd.args(["hook", "claude"])
        .env("HOOKAH_NO_UPDATE", "1")
        .env("HOOKAH_NO_HINTS", "1");
    let out = run_process(&mut cmd, &payload);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        out.stdout.is_empty(),
        "got: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // Opt-out via [hints] enabled = false in .hookah.toml suppresses the hint.
    std::fs::write(dir.join(".hookah.toml"), "[hints]\nenabled = false\n").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
    cmd.args(["hook", "claude"])
        .env("HOOKAH_NO_UPDATE", "1")
        .env_remove("HOOKAH_NO_HINTS");
    let out = run_process(&mut cmd, &payload);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        out.stdout.is_empty(),
        "got: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
