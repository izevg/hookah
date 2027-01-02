//! Codex CLI hook response.
//!
//! Mapping, by invocation and verdict (all exit 0, JSON on stdout; `Stop` requires JSON):
//!
//! - Edit, `Fail`: `{"decision":"block","reason":...}`. The patch already ran; Codex replaces
//!   the tool result with the reason, so the model sees the report.
//! - Edit, `Pass` with a `FileRewritten` notice: `hookSpecificOutput.additionalContext` telling
//!   the model to re-read the file.
//! - Stop, `Fail`, first attempt: `{"decision":"block","reason":...}`; Codex starts a
//!   continuation turn with the reason as the prompt.
//! - Stop, `Fail`, `stop_hook_active == true`: do not block again (no loop). A `systemMessage`
//!   summarizes the failures for the user.
//! - `Degraded` (and degradation notices): `systemMessage` for the user only; never blocks.
//! - Anything else: no output.

use hookah_application::Outcome;
use serde_json::json;

use crate::hooks::verdict::{self, json_response};
use crate::protocol::{Invocation, Response, start_context, start_response};

/// Renders `outcome` for Codex CLI.
pub fn render(invocation: &Invocation, outcome: &Outcome) -> Response {
    match invocation {
        Invocation::ShellCommand { .. } => crate::protocol::post_tool_advisory(outcome),
        Invocation::Ignore => Response::silent(),
        Invocation::Start(_) => start(outcome),
        Invocation::Edit(_) | Invocation::EditBatch(_) => verdict::edit(outcome, block),
        Invocation::Stop {
            already_continuing, ..
        } => verdict::stop(outcome, *already_continuing, block),
    }
}

fn start(outcome: &Outcome) -> Response {
    let context = start_context(outcome);
    let mut rest = outcome.clone();
    rest.notices
        .retain(|n| !matches!(n, hookah_domain::verdict::Notice::Advisory(_)));
    let mut response = start_response(&rest);
    if let Some(context) = context {
        response.stdout = json_response(json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": context,
            }
        }))
        .stdout;
    }
    response
}

fn block(reason: String) -> Response {
    json_response(json!({"decision": "block", "reason": reason}))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use hookah_application::{EditRequest, StopRequest};
    use hookah_domain::finding::{Finding, Location, Severity};
    use hookah_domain::toolchain::CheckKind;
    use hookah_domain::verdict::{Notice, Report, Verdict};

    use super::*;
    use serde_json::Value;

    fn batch() -> Invocation {
        Invocation::EditBatch(vec![
            EditRequest::new(PathBuf::from("/w/a.rs"), PathBuf::from("/w")),
            EditRequest::new(PathBuf::from("/w/b.rs"), PathBuf::from("/w")),
        ])
    }

    fn stop(already_continuing: bool) -> Invocation {
        Invocation::Stop {
            request: StopRequest::new(PathBuf::from("/w")),
            already_continuing,
        }
    }

    fn failing(notices: Vec<Notice>) -> Outcome {
        let f = Finding::new(
            CheckKind::Lint,
            Severity::Error,
            Location::line("a.rs", 3),
            "unused variable",
        );
        Outcome {
            verdict: Verdict::Fail(Report::new(vec![f], 20).unwrap()),
            notices,
        }
    }

    fn stdout_json(r: &Response) -> Value {
        serde_json::from_str(&r.stdout).unwrap()
    }

    #[test]
    fn edit_fail_blocks_with_findings_and_rewrite_notice() {
        let o = failing(vec![Notice::FileRewritten("/w/a.rs".into())]);
        let r = render(&batch(), &o);
        assert_eq!(r.exit_code, 0);
        let v = stdout_json(&r);
        assert_eq!(v["decision"], "block");
        let reason = v["reason"].as_str().unwrap();
        assert_eq!(reason.matches("a.rs").count(), 2);
        assert!(!reason.contains("b.rs"));
        assert!(reason.contains("a.rs:3: unused variable"));
        assert!(reason.contains("re-read it before editing"));
    }

    #[test]
    fn single_edit_includes_the_finding() {
        let single = Invocation::Edit(EditRequest::new(
            PathBuf::from("/w/a.rs"),
            PathBuf::from("/w"),
        ));
        let r = render(&single, &failing(vec![]));
        let v = stdout_json(&r);
        assert!(
            v["reason"]
                .as_str()
                .unwrap()
                .contains("a.rs:3: unused variable")
        );
    }

    #[test]
    fn edit_pass_with_rewrite_adds_context() {
        let o = Outcome {
            verdict: Verdict::Pass,
            notices: vec![Notice::FileRewritten("/w/a.rs".into())],
        };
        let v = stdout_json(&render(&batch(), &o));
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        assert!(
            v["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .contains("Re-read")
        );
    }

    #[test]
    fn plain_pass_is_silent() {
        assert_eq!(render(&batch(), &Outcome::pass()), Response::silent());
        assert_eq!(render(&stop(false), &Outcome::pass()), Response::silent());
        assert_eq!(
            render(&Invocation::Ignore, &failing(vec![])),
            Response::silent()
        );
    }

    #[test]
    fn degraded_warns_the_user_only() {
        for inv in [batch(), stop(false)] {
            let r = render(&inv, &Outcome::degraded("clippy timed out"));
            assert_eq!(r.exit_code, 0);
            let v = stdout_json(&r);
            assert!(
                v["systemMessage"]
                    .as_str()
                    .unwrap()
                    .contains("clippy timed out")
            );
            assert!(v.get("decision").is_none());
        }
    }

    #[test]
    fn stop_fail_blocks_once() {
        let v = stdout_json(&render(&stop(false), &failing(vec![])));
        assert_eq!(v["decision"], "block");
        assert!(
            v["reason"]
                .as_str()
                .unwrap()
                .contains("Fix before finishing")
        );
    }

    #[test]
    fn stop_fail_when_already_continuing_does_not_block() {
        let v = stdout_json(&render(&stop(true), &failing(vec![])));
        assert!(v.get("decision").is_none());
        assert!(
            v["systemMessage"]
                .as_str()
                .unwrap()
                .contains("not blocking again")
        );
    }

    #[test]
    fn a_session_start_is_silent_on_stdout_and_warns_on_degradation() {
        let start = Invocation::Start(hookah_application::StartRequest::new("/w", "s"));
        assert_eq!(render(&start, &Outcome::pass()), Response::silent());
        let r = render(&start, &Outcome::degraded("no store"));
        assert_eq!(r.exit_code, 0);
        assert!(r.stdout.is_empty());
        assert!(r.stderr.contains("no store"));
    }

    #[test]
    fn a_session_start_delivers_advisory_as_model_context() {
        let start = Invocation::Start(hookah_application::StartRequest::new("/w", "s"));
        let mut outcome = Outcome::pass();
        outcome
            .notices
            .push(hookah_domain::verdict::Notice::Advisory(
                "run `hookah recommend`".into(),
            ));
        let r = render(&start, &outcome);
        assert_eq!(r.exit_code, 0);
        assert!(r.stderr.is_empty());
        let json: Value = serde_json::from_str(&r.stdout).unwrap();
        assert_eq!(
            json,
            json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": "run `hookah recommend`",
                }
            })
        );
    }
}
