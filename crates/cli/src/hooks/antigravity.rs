//! Wire Antigravity's hook events and its per-conversation feedback to the use cases.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hookah_adapters::store::hook_feedback::HookFeedback;
use hookah_adapters::store::session_model;
use hookah_application::{EditRequest, Outcome, StartRequest, StopRequest};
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
        Self {
            response,
            decision,
            reason: None,
        }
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
    let payload = match antigravity::parse(stdin) {
        Ok(payload) => payload,
        Err(error) => {
            let message = error.to_string();
            let mut response = warning(message.clone());
            write_trace(
                trace.as_ref(),
                &mut response,
                json!({
                    "ts_ns": arrival_ns,
                    "hookEventName": null,
                    "event": "parse_error",
                    "session": "",
                    "roots": [],
                    "decision": "warning",
                    "reason": message,
                }),
            );
            return response;
        }
    };
    let mut outcome = dispatch_payload(&payload, limit, arrival_ns);
    write_trace(
        trace.as_ref(),
        &mut outcome.response,
        json!({
            "ts_ns": arrival_ns,
            "hookEventName": payload.hook_event_name,
            "event": event_name(&payload.event),
            "session": payload.session,
            "roots": payload.roots,
            "decision": outcome.decision,
            "reason": outcome.reason.or(payload.drop_reason),
        }),
    );
    outcome.response
}

fn dispatch_payload(payload: &Payload, limit: usize, arrival_ns: u128) -> TraceOutcome {
    if let Event::ShellCommand { command, root } = &payload.event {
        return shell_feedback(command, root, payload.roots.first(), &payload.session);
    }
    let Some(root) = payload.roots.first() else {
        model::refresh_antigravity_model(&payload.model, arrival_ns);
        return if matches!(payload.event, Event::Stop { .. }) {
            TraceOutcome::with_reason(antigravity::stop(None), "stop:allow", Some("missing_roots"))
        } else {
            TraceOutcome::with_reason(
                antigravity::acknowledge(),
                "acknowledge",
                Some("missing_roots"),
            )
        };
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
        antigravity::warn(&mut response, &run_invocation(&invocation, limit, ctx.gate));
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
    let already_continuing = continuation_active == Some(true);
    let outcomes = ctx
        .roots
        .iter()
        .map(|root| {
            let request = StopRequest::new(root).with_session(Some(ctx.session.to_owned()));
            let invocation = Invocation::Stop {
                request,
                already_continuing,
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
            let decision = if reason.is_some() {
                "stop:continue"
            } else {
                "stop:allow"
            };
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
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                let _ = file.write_all(line.as_bytes());
            }
        }
    }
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

    #[test]
    fn before_model_records_model_only_when_delayed_feedback_hits_restricted_scope() {
        const CHILD_DIR: &str = "HOOKAH_TEST_ANTIGRAVITY_DELAYED_DIR";
        if let Some(base) = std::env::var_os(CHILD_DIR) {
            let base = PathBuf::from(base);
            let root = base.join("unrestricted-root");
            let restricted_scope = base.join("restricted-scope");
            let open_scope = base.join("open-scope");
            fs::create_dir_all(&root).unwrap();
            fs::create_dir_all(&restricted_scope).unwrap();
            fs::create_dir_all(&open_scope).unwrap();
            fs::write(
                restricted_scope.join(".hookah.toml"),
                "models = [\"gemini-4-*\"]\n",
            )
            .unwrap();

            // Arrange: delayed feedback arrives after peek and before dequeue for a restricted
            // scope outside the scanned workspace root.
            let restricted_session = "ses-delayed-restricted";
            let restricted_hint = ModelHint {
                model: Some("gemini-4-neon-medium".into()),
                session: Some(restricted_session.into()),
                ..ModelHint::default()
            };
            let restricted_gate = ModelGate::with_arrival("antigravity", &restricted_hint, 1_000);
            let roots = vec![root.clone()];
            let restricted_ctx = HookContext {
                root: &root,
                roots: &roots,
                session: restricted_session,
                model: &restricted_hint,
                gate: &restricted_gate,
                arrival_ns: 1_000,
            };

            // Act
            let outcome = handle_before_model(&restricted_ctx, None, || {
                HookFeedback::antigravity(&root, restricted_session)
                    .unwrap()
                    .push_scoped(
                        "delayed restricted finding".into(),
                        restricted_scope.clone(),
                    )
                    .unwrap();
            });

            // Assert
            assert!(
                outcome
                    .response
                    .stdout
                    .contains("delayed restricted finding"),
                "expected injected feedback, got: {}",
                outcome.response.stdout
            );
            assert!(
                session_model::exists("antigravity", restricted_session),
                "fallback must persist session model when delayed feedback hits restricted scope"
            );
            assert_eq!(
                session_model::resolve("antigravity", Some(restricted_session), None, true)
                    .as_deref(),
                Some("gemini-4-neon-medium")
            );

            // Arrange: delayed feedback for an unrestricted scope must not create a session cache.
            let open_session = "ses-delayed-open";
            let open_hint = ModelHint {
                model: Some("gemini-4-neon-medium".into()),
                session: Some(open_session.into()),
                ..ModelHint::default()
            };
            let open_gate = ModelGate::with_arrival("antigravity", &open_hint, 2_000);
            let open_ctx = HookContext {
                root: &root,
                roots: &roots,
                session: open_session,
                model: &open_hint,
                gate: &open_gate,
                arrival_ns: 2_000,
            };

            // Act
            let open_outcome = handle_before_model(&open_ctx, None, || {
                HookFeedback::antigravity(&root, open_session)
                    .unwrap()
                    .push_scoped("delayed open finding".into(), open_scope.clone())
                    .unwrap();
            });

            // Assert
            assert!(
                open_outcome
                    .response
                    .stdout
                    .contains("delayed open finding"),
                "expected injected feedback, got: {}",
                open_outcome.response.stdout
            );
            assert!(
                !session_model::exists("antigravity", open_session),
                "unrestricted delayed feedback must not write a session-model cache file"
            );
            return;
        }

        // Isolate HOOKAH_CACHE_DIR and HOOKAH_CONFIG in a child test process.
        let dir = scratch("delayed-feedback");
        let cache = dir.join("cache");
        let test_name = "hooks::antigravity::tests::before_model_records_model_only_when_delayed_feedback_hits_restricted_scope";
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
}
