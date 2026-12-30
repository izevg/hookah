//! Wire Antigravity's hook events and its per-conversation feedback to the use cases.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hookah_adapters::store::hook_feedback::HookFeedback;
use hookah_adapters::store::session_model;
use hookah_application::{EditRequest, Outcome, StartRequest, StopRequest};
use hookah_domain::path::normalize;
use hookah_domain::verdict::Report;
use hookah_harness::antigravity::{self, Event, Payload};
use hookah_harness::protocol::{Invocation, ModelHint, Response, blocking_report, merge_outcomes};
use serde_json::json;

use crate::hooks::model::{self, ModelGate};
use crate::{run_invocation, warning};

/// Maximum time an Antigravity lifecycle hook spends scanning workspaces for nested `models`
/// filters, keeping well inside Antigravity's 10 s `PreInvocation` hook timeout.
const ANTIGRAVITY_SCAN_BUDGET: Duration = Duration::from_millis(3_500);

/// Environment variable enabling opt-in structured hook tracing.
const TRACE_ENV: &str = "HOOKAH_HOOK_TRACE";

/// Outcome of peeking pending Antigravity edit feedback for `hookah config --hook antigravity`.
pub(crate) enum BeforeModelScopes {
    /// Queued feedback items exist; evaluate each distinct originating scope.
    Pending(Vec<PathBuf>),
    /// No pending feedback items exist, so the live hook evaluates zero scopes and returns `{}`.
    Empty,
    /// The feedback queue could not be read; the live hook warns and delivers nothing.
    Unavailable(String),
}

struct HookContext<'a> {
    root: &'a Path,
    roots: &'a [PathBuf],
    session: &'a str,
    model: &'a ModelHint,
    gate: &'a ModelGate<'a>,
    arrival_ns: u128,
}

struct TraceOutcome {
    response: Response,
    decision: &'static str,
    reason: Option<&'static str>,
}

impl TraceOutcome {
    fn ok(response: Response, decision: &'static str) -> Self {
        Self::with_reason(response, decision, None)
    }

    fn with_reason(
        response: Response,
        decision: &'static str,
        reason: Option<&'static str>,
    ) -> Self {
        Self {
            response,
            decision,
            reason,
        }
    }
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum TraceTarget {
    Stderr,
    File(PathBuf),
}

pub(crate) fn before_model_scopes(roots: &[PathBuf], session: &str) -> BeforeModelScopes {
    let Some(root) = roots.first() else {
        return BeforeModelScopes::Empty;
    };
    match HookFeedback::peek_antigravity_scopes(root, session) {
        Ok(scopes) if !scopes.is_empty() => BeforeModelScopes::Pending(scopes),
        Ok(_) => BeforeModelScopes::Empty,
        Err(error) => BeforeModelScopes::Unavailable(feedback_warning(error).trim_end().to_owned()),
    }
}

pub(crate) fn run(stdin: &str, limit: usize) -> Response {
    let trace_setting = std::env::var(TRACE_ENV).ok();
    run_with_trace(stdin, limit, trace_setting.as_deref())
}

fn run_with_trace(stdin: &str, limit: usize, trace_setting: Option<&str>) -> Response {
    let arrival_ns = session_model::now_ns();
    let trace = trace_target(trace_setting);
    let (mut response, entry) = match antigravity::parse(stdin) {
        Ok(payload) => {
            let outcome = dispatch_payload(&payload, limit, arrival_ns);
            let entry = json!({
                "ts_ns": arrival_ns, "hookEventName": payload.hook_event_name,
                "event": event_name(&payload.event), "session": payload.session,
                "roots": payload.roots, "decision": outcome.decision,
                "reason": outcome.reason.or(payload.drop_reason),
            });
            (outcome.response, entry)
        }
        Err(error) => {
            let message = error.to_string();
            let entry = json!({
                "ts_ns": arrival_ns, "hookEventName": null, "event": "parse_error",
                "session": "", "roots": [], "decision": "warning", "reason": message,
            });
            (warning(message), entry)
        }
    };
    write_trace(trace.as_ref(), &mut response, entry);
    response
}

fn dispatch_payload(payload: &Payload, limit: usize, arrival_ns: u128) -> TraceOutcome {
    if let Event::ShellCommand { command, root } = &payload.event {
        return shell_feedback(command, root, payload.roots.first(), &payload.session);
    }
    let Some(root) = payload.roots.first() else {
        model::refresh_antigravity_model(&payload.model, arrival_ns);
        let (resp, dec) = if matches!(payload.event, Event::Stop { .. }) {
            (antigravity::stop(None), "stop:allow")
        } else {
            (antigravity::acknowledge(), "acknowledge")
        };
        return TraceOutcome::with_reason(resp, dec, Some("missing_roots"));
    };
    let gate = ModelGate::with_arrival("antigravity", &payload.model, arrival_ns);
    let ctx = HookContext {
        root,
        roots: &payload.roots,
        session: &payload.session,
        model: &payload.model,
        gate: &gate,
        arrival_ns,
    };
    match &payload.event {
        Event::Start => handle_start(&ctx, limit),
        Event::Edit(request) => handle_edit(&ctx, request, limit),
        Event::BeforeModel => handle_before_model(&ctx, scan_deadline(), || {}),
        Event::Stop {
            eligible,
            continuation_active,
        } => handle_stop(
            &ctx,
            &payload.prompt,
            *eligible,
            *continuation_active,
            limit,
        ),
        Event::ShellCommand { .. } => TraceOutcome::ok(antigravity::acknowledge(), "acknowledge"),
        Event::Ignore => {
            model::refresh_antigravity_model(ctx.model, ctx.arrival_ns);
            TraceOutcome::with_reason(
                antigravity::acknowledge(),
                "acknowledge",
                payload.drop_reason,
            )
        }
    }
}

fn scan_deadline() -> Option<Instant> {
    Some(Instant::now() + ANTIGRAVITY_SCAN_BUDGET)
}

fn event_name(event: &Event) -> &'static str {
    match event {
        Event::Start => "start",
        Event::Edit(_) => "edit",
        Event::ShellCommand { .. } => "shell",
        Event::BeforeModel => "before_model",
        Event::Stop { eligible: true, .. } => "stop",
        Event::Stop {
            eligible: false, ..
        } => "stop_ineligible",
        Event::Ignore => "ignore",
    }
}

fn handle_start(ctx: &HookContext<'_>, limit: usize) -> TraceOutcome {
    model::record_antigravity_model_until(ctx.roots, ctx.model, ctx.gate, false, scan_deadline());
    let mut response = antigravity::acknowledge();
    for root in ctx.roots {
        let invocation = Invocation::Start(StartRequest::new(root.clone(), ctx.session));
        let outcome = run_invocation(&invocation, limit, ctx.gate);
        antigravity::warn(&mut response, &outcome);
        if let Some(message) = hookah_harness::protocol::start_context(&outcome)
            && let Err(error) = HookFeedback::antigravity(ctx.root, ctx.session)
                .and_then(|store| store.push_scoped(message, root.clone()))
        {
            response.stderr.push_str(&feedback_warning(error));
        }
    }
    TraceOutcome::ok(response, "acknowledge")
}

fn handle_edit(ctx: &HookContext<'_>, request: &EditRequest, limit: usize) -> TraceOutcome {
    model::refresh_antigravity_model(ctx.model, ctx.arrival_ns);
    let scope = model::edit_dir(request).to_path_buf();
    if !ctx.gate.allows(&scope) {
        return TraceOutcome::with_reason(
            antigravity::acknowledge(),
            "acknowledge",
            Some("model_gate_denied"),
        );
    }
    let outcome = run_invocation(&Invocation::Edit(request.clone()), limit, ctx.gate);
    let mut response = antigravity::acknowledge();
    antigravity::warn(&mut response, &outcome);
    let Some(message) = antigravity::edit_feedback(&outcome) else {
        return TraceOutcome::ok(response, "acknowledge");
    };
    if let Err(error) = HookFeedback::antigravity(ctx.root, ctx.session)
        .and_then(|store| store.push_scoped(message, scope))
    {
        response.stderr.push_str(&feedback_warning(error));
        return TraceOutcome::with_reason(response, "acknowledge", Some("feedback_error"));
    }
    TraceOutcome::ok(response, "queue_feedback")
}

fn handle_stop(
    ctx: &HookContext<'_>,
    prompt: &str,
    eligible: bool,
    continuation_active: Option<bool>,
    limit: usize,
) -> TraceOutcome {
    model::record_antigravity_model_until(ctx.roots, ctx.model, ctx.gate, true, scan_deadline());
    if !eligible {
        return TraceOutcome::ok(antigravity::stop(None), "stop:allow");
    }
    let outcomes = ctx
        .roots
        .iter()
        .map(|root| {
            let request = StopRequest::new(root).with_session(Some(ctx.session.to_owned()));
            let invocation = Invocation::Stop {
                request,
                already_continuing: false,
            };
            run_invocation(&invocation, limit, ctx.gate)
        })
        .collect();
    let outcome = merge_outcomes(outcomes, limit);
    let report = blocking_report(&outcome);
    if report.is_none() && !ctx.gate.any_allowed() {
        return TraceOutcome::with_reason(
            antigravity::stop(None),
            "stop:allow",
            Some("model_gate_denied"),
        );
    }
    resolve_stop_outcome(ctx, prompt, continuation_active, report, &outcome)
}

fn resolve_stop_outcome(
    ctx: &HookContext<'_>,
    prompt: &str,
    continuation_active: Option<bool>,
    report: Option<&Report>,
    outcome: &Outcome,
) -> TraceOutcome {
    match continuation_active {
        Some(true) => {
            let mut response = antigravity::stop_with_outcome(None, outcome);
            let reason = report.map(|report| {
                response.stderr.push_str(&format!("{report}\n"));
                "continuation_active"
            });
            TraceOutcome::with_reason(response, "stop:allow", reason)
        }
        Some(false) => {
            let reason = report.map(|text| format!("Fix these findings before finishing:\n{text}"));
            let decision = reason.as_ref().map_or("stop:allow", |_| "stop:continue");
            TraceOutcome::ok(antigravity::stop_with_outcome(reason, outcome), decision)
        }
        None => resolve_legacy_stop_outcome(ctx, prompt, report, outcome),
    }
}

fn resolve_legacy_stop_outcome(
    ctx: &HookContext<'_>,
    prompt: &str,
    report: Option<&Report>,
    outcome: &Outcome,
) -> TraceOutcome {
    let claim = HookFeedback::antigravity(ctx.root, ctx.session)
        .and_then(|store| store.claim_continuation(prompt, report.is_some()));
    let reason = match (&claim, report) {
        (Ok(true), Some(report)) => Some(format!("Fix these findings before finishing:\n{report}")),
        _ => None,
    };
    let mut response = antigravity::stop_with_outcome(reason, outcome);
    match (claim, report) {
        (Err(error), _) => {
            response.stderr.push_str(&feedback_warning(error));
            TraceOutcome::with_reason(response, "stop:allow", Some("feedback_error"))
        }
        (Ok(false), Some(report)) => {
            response.stderr.push_str(&format!("{report}\n"));
            TraceOutcome::with_reason(response, "stop:allow", Some("continuation_already_claimed"))
        }
        (Ok(true), Some(_)) => TraceOutcome::ok(response, "stop:continue"),
        (_, None) => TraceOutcome::ok(response, "stop:allow"),
    }
}

fn shell_feedback(
    command: &str,
    cwd: &Path,
    workspace: Option<&PathBuf>,
    session: &str,
) -> TraceOutcome {
    let Some(message) = super::shell::advisory(command, Some(cwd)) else {
        return TraceOutcome::ok(antigravity::acknowledge(), "acknowledge");
    };
    let workspace =
        hookah_harness::protocol::canonical_dir(workspace.map_or(cwd, PathBuf::as_path));
    let mut response = antigravity::acknowledge();
    if let Err(error) = HookFeedback::antigravity(&workspace, session)
        .and_then(|store| store.push_advisory(message))
    {
        response.stderr = feedback_warning(error);
        return TraceOutcome::with_reason(response, "acknowledge", Some("feedback_error"));
    }
    TraceOutcome::ok(response, "queue_advisory")
}

fn handle_before_model(
    ctx: &HookContext<'_>,
    scan_deadline: Option<Instant>,
    before_dequeue: impl FnOnce(),
) -> TraceOutcome {
    let pending_scopes =
        HookFeedback::peek_antigravity_scopes(ctx.root, ctx.session).unwrap_or_default();
    for scope in &pending_scopes {
        ctx.gate.probe_restricted(scope);
    }
    let recorded =
        model::record_antigravity_model_until(ctx.roots, ctx.model, ctx.gate, true, scan_deadline);
    before_dequeue();
    let outcome = match HookFeedback::antigravity(ctx.root, ctx.session)
        .and_then(|store| store.take_where(|scope| ctx.gate.allows(scope.unwrap_or(ctx.root))))
    {
        Ok(messages) if !messages.is_empty() => {
            TraceOutcome::ok(antigravity::inject(messages.join("\n")), "inject")
        }
        Ok(_) => TraceOutcome::ok(antigravity::acknowledge(), "acknowledge"),
        Err(error) => TraceOutcome::with_reason(
            Response {
                stderr: feedback_warning(error),
                ..antigravity::acknowledge()
            },
            "acknowledge",
            Some("feedback_error"),
        ),
    };
    if !recorded {
        model::record_antigravity_model_if_absent(ctx.model, ctx.gate, true);
    }
    outcome
}

fn trace_target(value: Option<&str>) -> Option<TraceTarget> {
    let trimmed = value?.trim();
    if trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
        return None;
    }
    if trimmed == "1" || trimmed.eq_ignore_ascii_case("stderr") {
        Some(TraceTarget::Stderr)
    } else {
        Some(TraceTarget::File(PathBuf::from(trimmed)))
    }
}

fn write_trace(target: Option<&TraceTarget>, response: &mut Response, entry: serde_json::Value) {
    let Some(target) = target else {
        return;
    };
    let line = format!("{entry}\n");
    match target {
        TraceTarget::Stderr => response.stderr.push_str(&line),
        TraceTarget::File(path) => {
            if let Some(mut file) = open_trace_file(path) {
                let _ = file.write_all(line.as_bytes());
            }
        }
    }
}

fn is_special_mount(path: &Path) -> bool {
    path.starts_with("/dev") || path.starts_with("/proc")
}

fn is_device_trace_path(path: &Path) -> bool {
    let joined = (!path.is_absolute())
        .then(|| std::env::current_dir().ok().map(|cwd| cwd.join(path)))
        .flatten();
    if is_special_mount(&normalize(joined.as_deref().unwrap_or(path))) {
        return true;
    }
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::canonicalize(parent).is_ok_and(|dir| is_special_mount(&dir))
}

fn open_trace_file(path: &Path) -> Option<File> {
    if is_device_trace_path(path) {
        return None;
    }
    // Check lstat before opening so symlinks, FIFOs, and devices are rejected without blocking.
    let reject = match fs::symlink_metadata(path) {
        Ok(meta) => !meta.file_type().is_file(),
        Err(error) => error.kind() != ErrorKind::NotFound,
    };
    if reject {
        return None;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    file.metadata().ok()?.file_type().is_file().then_some(file)
}

fn feedback_warning(error: std::io::Error) -> String {
    format!("hookah: antigravity could not relay feedback: {error}\n")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hookah_domain::finding::{Finding, Location, Severity};
    use hookah_domain::toolchain::CheckKind;
    use hookah_domain::verdict::Verdict;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hookah-antigravity-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn failing_outcome() -> Outcome {
        let finding = Finding::new(
            CheckKind::Test,
            Severity::Error,
            Location::line("src/lib.rs", 2),
            "unused variable `x`",
        );
        Outcome {
            verdict: Verdict::Fail(Report::new(vec![finding], 20).unwrap()),
            notices: Vec::new(),
        }
    }

    #[test]
    fn resolve_stop_outcome_blocks_loop_when_continuation_active_is_true() {
        let root = scratch("stop-cont-true");
        let roots = vec![root.clone()];
        let hint = ModelHint::default();
        let gate = ModelGate::with_arrival("antigravity", &hint, 1_000);
        let ctx = HookContext {
            root: &root,
            roots: &roots,
            session: "ses-cont-true",
            model: &hint,
            gate: &gate,
            arrival_ns: 1_000,
        };
        let outcome = failing_outcome();
        let report = blocking_report(&outcome);

        let result = resolve_stop_outcome(&ctx, "different prompt", Some(true), report, &outcome);
        let stdout_json: serde_json::Value = serde_json::from_str(&result.response.stdout).unwrap();
        let _ = fs::remove_dir_all(&root);

        assert_eq!(result.decision, "stop:allow");
        assert_eq!(result.reason, Some("continuation_active"));
        assert_eq!(stdout_json, json!({"decision": "allow"}));
        assert!(result.response.stderr.contains("unused variable `x`"));
    }

    #[test]
    fn resolve_stop_outcome_continues_when_continuation_active_is_false() {
        let root = scratch("stop-cont-false");
        let roots = vec![root.clone()];
        let hint = ModelHint::default();
        let gate = ModelGate::with_arrival("antigravity", &hint, 1_000);
        let ctx = HookContext {
            root: &root,
            roots: &roots,
            session: "ses-cont-false",
            model: &hint,
            gate: &gate,
            arrival_ns: 1_000,
        };
        let outcome = failing_outcome();
        let report = blocking_report(&outcome);

        let result = resolve_stop_outcome(&ctx, "prompt", Some(false), report, &outcome);
        let stdout_json: serde_json::Value = serde_json::from_str(&result.response.stdout).unwrap();
        let _ = fs::remove_dir_all(&root);

        assert_eq!(result.decision, "stop:continue");
        assert_eq!(result.reason, None);
        assert_eq!(stdout_json["decision"], "continue");
        assert!(
            stdout_json["reason"]
                .as_str()
                .unwrap()
                .contains("unused variable `x`")
        );
    }

    #[test]
    fn resolve_stop_outcome_uses_legacy_prompt_guard_when_continuation_active_is_none() {
        let root = scratch("stop-cont-none");
        let roots = vec![root.clone()];
        let hint = ModelHint::default();
        let gate = ModelGate::with_arrival("antigravity", &hint, 1_000);
        let ctx = HookContext {
            root: &root,
            roots: &roots,
            session: "ses-cont-none",
            model: &hint,
            gate: &gate,
            arrival_ns: 1_000,
        };
        let outcome = failing_outcome();
        let report = blocking_report(&outcome);

        let first = resolve_stop_outcome(&ctx, "same prompt", None, report, &outcome);
        let second = resolve_stop_outcome(&ctx, "same prompt", None, report, &outcome);
        let first_json: serde_json::Value = serde_json::from_str(&first.response.stdout).unwrap();
        let second_json: serde_json::Value = serde_json::from_str(&second.response.stdout).unwrap();
        let _ = fs::remove_dir_all(&root);

        assert_eq!(first.decision, "stop:continue");
        assert_eq!(first_json["decision"], "continue");
        assert_eq!(second.decision, "stop:allow");
        assert_eq!(second.reason, Some("continuation_already_claimed"));
        assert_eq!(second_json, json!({"decision": "allow"}));
        assert!(second.response.stderr.contains("unused variable `x`"));
    }

    #[test]
    fn hook_trace_file_logs_drop_reason_without_polluting_stdout() {
        let dir = scratch("trace-file");
        let trace_path = dir.join("hook-trace.jsonl");
        let raw = r#"{"conversationId":"ses-trace","workspacePaths":[],"hookEventName":"PostToolUse","toolCall":{"name":"edit_file","args":{"Path":"a.rs"}}}"#;

        let response = run_with_trace(raw, 20, Some(trace_path.to_str().unwrap()));
        let trace_line = fs::read_to_string(&trace_path).unwrap();
        let trace_json: serde_json::Value = serde_json::from_str(trace_line.trim()).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(response.exit_code, 0);
        assert_eq!(response.stdout, "{}\n");
        assert!(response.stderr.is_empty());
        assert_eq!(trace_json["hookEventName"], "PostToolUse");
        assert_eq!(trace_json["event"], "ignore");
        assert_eq!(trace_json["session"], "ses-trace");
        assert_eq!(trace_json["decision"], "acknowledge");
        assert_eq!(trace_json["reason"], "missing_roots");
    }

    #[test]
    fn hook_trace_stderr_mode_writes_only_to_stderr() {
        let raw =
            r#"{"conversationId":"ses-stderr","workspacePaths":[],"hookEventName":"SessionStart"}"#;

        let response = run_with_trace(raw, 20, Some("stderr"));
        let trace_json: serde_json::Value = serde_json::from_str(response.stderr.trim()).unwrap();

        assert_eq!(response.exit_code, 0);
        assert_eq!(response.stdout, "{}\n");
        assert_eq!(trace_json["hookEventName"], "SessionStart");
        assert_eq!(trace_json["session"], "ses-stderr");
        assert_eq!(trace_json["reason"], "missing_roots");
    }

    #[test]
    fn hook_trace_fails_open_when_target_path_is_unwritable() {
        let dir = scratch("trace-unwritable");
        let raw = r#"{"conversationId":"ses-failopen","workspacePaths":[],"hookEventName":"SessionStart"}"#;

        let response = run_with_trace(raw, 20, Some(dir.to_str().unwrap()));
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(response.exit_code, 0);
        assert_eq!(response.stdout, "{}\n");
        assert!(response.stderr.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn hook_trace_rejects_symlink_without_writing_through_it() {
        use std::os::unix::fs::symlink;

        let dir = scratch("trace-symlink");
        let target = dir.join("real-target.jsonl");
        let link = dir.join("trace-link.jsonl");
        fs::write(&target, "").unwrap();
        symlink(&target, &link).unwrap();
        let raw = r#"{"conversationId":"ses-symlink","workspacePaths":[],"hookEventName":"SessionStart"}"#;

        let response = run_with_trace(raw, 20, Some(link.to_str().unwrap()));
        let target_contents = fs::read_to_string(&target).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(response.exit_code, 0);
        assert_eq!(response.stdout, "{}\n");
        assert!(response.stderr.is_empty());
        assert!(target_contents.is_empty());
    }

    #[cfg(unix)]
    fn create_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("spawn mkfifo");
        assert!(status.success(), "mkfifo failed for {}", path.display());
    }

    #[cfg(unix)]
    fn run_with_trace_timeout(stdin: &str, trace_path: &str, timeout: Duration) -> Response {
        let stdin = stdin.to_owned();
        let trace_path = trace_path.to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let response = run_with_trace(&stdin, 20, Some(&trace_path));
            let _ = tx.send(response);
        });
        rx.recv_timeout(timeout)
            .expect("trace writer must reject FIFO without blocking")
    }

    #[cfg(unix)]
    #[test]
    fn hook_trace_rejects_fifo_without_blocking() {
        let dir = scratch("trace-fifo");
        let fifo_path = dir.join("trace.fifo");
        create_fifo(&fifo_path);
        let raw =
            r#"{"conversationId":"ses-fifo","workspacePaths":[],"hookEventName":"SessionStart"}"#;

        let started = Instant::now();
        let response =
            run_with_trace_timeout(raw, fifo_path.to_str().unwrap(), Duration::from_millis(500));
        let elapsed = started.elapsed();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(response.exit_code, 0);
        assert_eq!(response.stdout, "{}\n");
        assert!(response.stderr.is_empty());
        assert!(elapsed < Duration::from_millis(500));
    }

    fn run_isolated_child(test_name: &str, name: &str, body: impl FnOnce(&Path)) {
        const CHILD_DIR: &str = "HOOKAH_TEST_ANTIGRAVITY_DELAYED_DIR";
        if let Some(base) = std::env::var_os(CHILD_DIR) {
            body(&PathBuf::from(base));
            return;
        }
        let dir = scratch(name);
        let cache = dir.join("cache");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name])
            .env(CHILD_DIR, &dir)
            .env("HOOKAH_CACHE_DIR", &cache)
            .env("HOOKAH_CONFIG", dir.join("no-user-config.toml"))
            .env_remove("HOOKAH_MODELS")
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn run_delayed_before_model(
        root: &Path,
        scope: &Path,
        session: &str,
        arrival_ns: u128,
        message: &str,
    ) -> TraceOutcome {
        let hint = ModelHint {
            model: Some("gemini-4-neon-medium".into()),
            session: Some(session.into()),
            ..ModelHint::default()
        };
        let gate = ModelGate::with_arrival("antigravity", &hint, arrival_ns);
        let roots = vec![root.to_path_buf()];
        let ctx = HookContext {
            root,
            roots: &roots,
            session,
            model: &hint,
            gate: &gate,
            arrival_ns,
        };
        let queued_scope = scope.to_path_buf();
        let queued_message = message.to_owned();
        handle_before_model(&ctx, None, move || {
            HookFeedback::antigravity(root, session)
                .unwrap()
                .push_scoped(queued_message, queued_scope)
                .unwrap();
        })
    }

    #[test]
    fn before_model_records_model_when_delayed_feedback_hits_restricted_scope() {
        run_isolated_child(
            "hooks::antigravity::tests::before_model_records_model_when_delayed_feedback_hits_restricted_scope",
            "delayed-restricted",
            |base| {
                let root = base.join("unrestricted-root");
                let restricted_scope = base.join("restricted-scope");
                fs::create_dir_all(&root).unwrap();
                fs::create_dir_all(&restricted_scope).unwrap();
                fs::write(
                    restricted_scope.join(".hookah.toml"),
                    "models = [\"gemini-4-*\"]\n",
                )
                .unwrap();

                let outcome = run_delayed_before_model(
                    &root,
                    &restricted_scope,
                    "ses-delayed-restricted",
                    1_000,
                    "delayed restricted finding",
                );

                assert!(
                    outcome
                        .response
                        .stdout
                        .contains("delayed restricted finding"),
                    "expected injected feedback, got: {}",
                    outcome.response.stdout
                );
                assert!(
                    session_model::exists("antigravity", "ses-delayed-restricted"),
                    "fallback must persist session model when delayed feedback hits restricted scope"
                );
                assert_eq!(
                    session_model::resolve(
                        "antigravity",
                        Some("ses-delayed-restricted"),
                        None,
                        true
                    )
                    .as_deref(),
                    Some("gemini-4-neon-medium")
                );
            },
        );
    }

    #[test]
    fn before_model_skips_model_cache_when_delayed_feedback_hits_open_scope() {
        run_isolated_child(
            "hooks::antigravity::tests::before_model_skips_model_cache_when_delayed_feedback_hits_open_scope",
            "delayed-open",
            |base| {
                let root = base.join("unrestricted-root");
                let open_scope = base.join("open-scope");
                fs::create_dir_all(&root).unwrap();
                fs::create_dir_all(&open_scope).unwrap();

                let outcome = run_delayed_before_model(
                    &root,
                    &open_scope,
                    "ses-delayed-open",
                    2_000,
                    "delayed open finding",
                );

                assert!(
                    outcome.response.stdout.contains("delayed open finding"),
                    "expected injected feedback, got: {}",
                    outcome.response.stdout
                );
                assert!(
                    !session_model::exists("antigravity", "ses-delayed-open"),
                    "unrestricted delayed feedback must not write a session-model cache file"
                );
            },
        );
    }

    #[test]
    fn scan_deadline_bounds_workspace_scan_within_antigravity_budget() {
        let before = Instant::now();

        let deadline = scan_deadline();
        let after = Instant::now();

        assert!(deadline.is_some_and(|at| {
            at >= before + ANTIGRAVITY_SCAN_BUDGET && at <= after + ANTIGRAVITY_SCAN_BUDGET
        }));
    }

    #[test]
    fn trace_target_disables_tracing_for_blank_zero_and_false_values() {
        let blank = trace_target(Some("   "));
        let zero = trace_target(Some("0"));
        let false_upper = trace_target(Some("FALSE"));

        assert_eq!(blank, None);
        assert_eq!(zero, None);
        assert_eq!(false_upper, None);
    }

    #[test]
    fn trace_target_maps_one_stderr_and_file_paths() {
        let one = trace_target(Some("1"));
        let stderr_upper = trace_target(Some("STDERR"));
        let file = trace_target(Some(" /tmp/hookah.jsonl "));

        assert_eq!(one, Some(TraceTarget::Stderr));
        assert_eq!(stderr_upper, Some(TraceTarget::Stderr));
        assert_eq!(
            file,
            Some(TraceTarget::File(PathBuf::from("/tmp/hookah.jsonl")))
        );
    }

    #[test]
    fn is_special_mount_matches_dev_and_proc_only() {
        let dev = is_special_mount(Path::new("/dev/fd/1"));
        let proc = is_special_mount(Path::new("/proc/self/fd/1"));
        let regular = is_special_mount(Path::new("/tmp/hook-trace.jsonl"));

        assert!(dev);
        assert!(proc);
        assert!(!regular);
    }

    #[cfg(unix)]
    #[test]
    fn is_device_trace_path_rejects_absolute_dev_and_proc_paths() {
        let dev = is_device_trace_path(Path::new("/dev/fd/1"));
        let proc = is_device_trace_path(Path::new("/proc/self/fd/1"));
        let regular = is_device_trace_path(Path::new("/tmp/hook-trace.jsonl"));

        assert!(dev);
        assert!(proc);
        assert!(!regular);
    }

    #[cfg(unix)]
    #[test]
    fn is_device_trace_path_rejects_relative_traversal_into_special_mount() {
        let depth = std::env::current_dir().unwrap().components().count();
        let relative =
            PathBuf::from("../".repeat(depth)).join("dev/nonexistent-hookah-trace/out.jsonl");

        let rejected = is_device_trace_path(&relative);

        assert!(rejected);
    }

    #[cfg(unix)]
    #[test]
    fn is_device_trace_path_rejects_file_under_symlink_to_dev() {
        use std::os::unix::fs::symlink;

        let dir = scratch("trace-dev-parent-link");
        let dev_link = dir.join("dev-link");
        symlink("/dev", &dev_link).unwrap();
        let target = dev_link.join("stdout");

        let rejected = is_device_trace_path(&target);
        let _ = fs::remove_dir_all(&dir);

        assert!(rejected);
    }
}
