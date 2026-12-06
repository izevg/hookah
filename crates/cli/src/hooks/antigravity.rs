//! Wire Antigravity's hook events and its per-conversation feedback to the use cases.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hookah_adapters::store::hook_feedback::HookFeedback;
use hookah_adapters::store::session_model;
use hookah_application::{StartRequest, StopRequest};
use hookah_harness::antigravity::{self, Event};
use hookah_harness::protocol::{Invocation, ModelHint, Response, blocking_report, merge_outcomes};

use crate::hooks::model::{self, ModelGate};
use crate::{run_invocation, warning};

/// Maximum time an Antigravity lifecycle hook spends scanning workspaces for nested `models`
/// filters, keeping well inside Antigravity's 5 s hook timeout whether or not feedback is queued.
const ANTIGRAVITY_SCAN_BUDGET: Duration = Duration::from_millis(3_500);

/// Outcome of peeking pending Antigravity edit feedback for `hookah config --hook antigravity`.
pub(crate) enum BeforeModelScopes {
    /// Queued feedback items exist; evaluate each distinct originating scope.
    Pending(Vec<PathBuf>),
    /// No pending feedback items exist, so the live hook evaluates zero scopes and returns `{}`.
    Empty,
    /// The feedback queue could not be read; the live hook warns and delivers nothing.
    Unavailable(String),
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
    let arrival_ns = session_model::now_ns();
    let payload = match antigravity::parse(stdin) {
        Ok(payload) => payload,
        Err(error) => return warning(error.to_string()),
    };
    if let Event::ShellCommand { command, root } = &payload.event {
        return shell_feedback(command, root, payload.roots.first(), &payload.session);
    }
    let Some(root) = payload.roots.first() else {
        model::refresh_antigravity_model(&payload.model, arrival_ns);
        return if matches!(payload.event, Event::Stop { .. }) {
            antigravity::stop(None)
        } else {
            antigravity::acknowledge()
        };
    };
    let gate = ModelGate::with_arrival("antigravity", &payload.model, arrival_ns);
    let feedback = || HookFeedback::antigravity(root, &payload.session);
    let scan_deadline = || Some(Instant::now() + ANTIGRAVITY_SCAN_BUDGET);
    match payload.event {
        Event::Start => {
            model::record_antigravity_model_until(
                &payload.roots,
                &payload.model,
                &gate,
                false,
                scan_deadline(),
            );
            let mut response = antigravity::acknowledge();
            for root in &payload.roots {
                let invocation =
                    Invocation::Start(StartRequest::new(root.clone(), &payload.session));
                antigravity::warn(&mut response, &run_invocation(&invocation, limit, &gate));
            }
            response
        }
        Event::Edit(request) => {
            model::refresh_antigravity_model(&payload.model, arrival_ns);
            let scope = model::edit_dir(&request).to_path_buf();
            if !gate.allows(&scope) {
                return antigravity::acknowledge();
            }
            let outcome = run_invocation(&Invocation::Edit(request), limit, &gate);
            let mut response = antigravity::acknowledge();
            antigravity::warn(&mut response, &outcome);
            if let Some(message) = antigravity::edit_feedback(&outcome)
                && let Err(error) = feedback().and_then(|store| store.push_scoped(message, scope))
            {
                response.stderr.push_str(&feedback_warning(error));
            }
            response
        }
        Event::BeforeModel => handle_before_model(
            root,
            &payload.roots,
            &payload.session,
            &payload.model,
            &gate,
            scan_deadline(),
            || {},
        ),
        Event::Stop { eligible: true } => {
            model::record_antigravity_model_until(
                &payload.roots,
                &payload.model,
                &gate,
                true,
                scan_deadline(),
            );
            let outcomes = payload
                .roots
                .iter()
                .map(|root| {
                    let request =
                        StopRequest::new(root).with_session(Some(payload.session.clone()));
                    let invocation = Invocation::Stop {
                        request,
                        already_continuing: false,
                    };
                    run_invocation(&invocation, limit, &gate)
                })
                .collect();
            let outcome = merge_outcomes(outcomes, limit);
            let report = blocking_report(&outcome);
            if report.is_none() && !gate.any_allowed() {
                return antigravity::stop(None);
            }
            let claim = feedback()
                .and_then(|store| store.claim_continuation(&payload.prompt, report.is_some()));
            let reason = match (&claim, report) {
                (Ok(true), Some(report)) => {
                    Some(format!("Fix these findings before finishing:\n{report}"))
                }
                _ => None,
            };
            let mut response = antigravity::stop_with_outcome(reason, &outcome);
            match (claim, report) {
                (Err(error), _) => response.stderr.push_str(&feedback_warning(error)),
                (Ok(false), Some(report)) => response.stderr.push_str(&format!("{report}\n")),
                _ => {}
            }
            response
        }
        Event::Stop { eligible: false } => {
            model::record_antigravity_model_until(
                &payload.roots,
                &payload.model,
                &gate,
                true,
                scan_deadline(),
            );
            antigravity::stop(None)
        }
        Event::ShellCommand { .. } => antigravity::acknowledge(),
        Event::Ignore => {
            model::refresh_antigravity_model(&payload.model, arrival_ns);
            antigravity::acknowledge()
        }
    }
}

fn shell_feedback(
    command: &str,
    cwd: &Path,
    workspace: Option<&PathBuf>,
    session: &str,
) -> Response {
    let Some(message) = super::shell::advisory(command, Some(cwd)) else {
        return antigravity::acknowledge();
    };
    let workspace =
        hookah_harness::protocol::canonical_dir(workspace.map_or(cwd, PathBuf::as_path));
    let mut response = antigravity::acknowledge();
    if let Err(error) = HookFeedback::antigravity(&workspace, session)
        .and_then(|store| store.push_advisory(message))
    {
        response.stderr = feedback_warning(error);
    }
    response
}

fn handle_before_model(
    root: &Path,
    roots: &[PathBuf],
    session: &str,
    model_hint: &ModelHint,
    gate: &ModelGate<'_>,
    scan_deadline: Option<Instant>,
    before_dequeue: impl FnOnce(),
) -> Response {
    let pending_scopes = HookFeedback::peek_antigravity_scopes(root, session).unwrap_or_default();
    for scope in &pending_scopes {
        gate.probe_restricted(scope);
    }
    let recorded =
        model::record_antigravity_model_until(roots, model_hint, gate, true, scan_deadline);
    before_dequeue();
    let response = match HookFeedback::antigravity(root, session)
        .and_then(|store| store.take_where(|scope| gate.allows(scope.unwrap_or(root))))
    {
        Ok(messages) if !messages.is_empty() => antigravity::inject(messages.join("\n")),
        Ok(_) => antigravity::acknowledge(),
        Err(error) => Response {
            stderr: feedback_warning(error),
            ..antigravity::acknowledge()
        },
    };
    if !recorded {
        model::record_antigravity_model_if_absent(model_hint, gate, true);
    }
    response
}

fn feedback_warning(error: std::io::Error) -> String {
    format!("hookah: antigravity could not relay feedback: {error}\n")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

            // Act
            let response = handle_before_model(
                &root,
                &roots,
                restricted_session,
                &restricted_hint,
                &restricted_gate,
                None,
                || {
                    HookFeedback::antigravity(&root, restricted_session)
                        .unwrap()
                        .push_scoped(
                            "delayed restricted finding".into(),
                            restricted_scope.clone(),
                        )
                        .unwrap();
                },
            );

            // Assert
            assert!(
                response.stdout.contains("delayed restricted finding"),
                "expected injected feedback, got: {}",
                response.stdout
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

            // Act
            let open_response = handle_before_model(
                &root,
                &roots,
                open_session,
                &open_hint,
                &open_gate,
                None,
                || {
                    HookFeedback::antigravity(&root, open_session)
                        .unwrap()
                        .push_scoped("delayed open finding".into(), open_scope.clone())
                        .unwrap();
                },
            );

            // Assert
            assert!(
                open_response.stdout.contains("delayed open finding"),
                "expected injected feedback, got: {}",
                open_response.stdout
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
