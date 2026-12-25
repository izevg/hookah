//! Focused single-invariant contract tests for the Antigravity harness adapter.

use hookah_application::{EditRequest, Outcome};
use hookah_domain::verdict::{Notice, Verdict};
use hookah_harness::antigravity as ag;

use crate::support::{BlockingMode, abs, classify, fail, has, os, outcome};

fn parse_ag(raw: &str) -> ag::Payload {
    ag::parse(&os(raw)).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn antigravity_start_parses_event_and_model() {
    let raw = r#"{"conversationId":"s","workspacePaths":["/w"],"modelName":"gemini-4-neon-low"}"#;

    let payload = parse_ag(raw);

    assert_eq!(payload.event, ag::Event::Start);
    assert_eq!(payload.model.model.as_deref(), Some("gemini-4-neon-low"));
}

#[test]
fn antigravity_start_degraded_warns_and_acknowledges() {
    let mut response = ag::acknowledge();

    ag::warn(&mut response, &Outcome::degraded("no store"));

    assert_eq!(response.exit_code, 0);
    assert_eq!(response.stdout, "{}\n");
    assert!(has(&response, "no store"));
}

#[test]
fn antigravity_edit_parses_request() {
    let raw = r#"{"conversationId":"s","workspacePaths":["/w"],"stepIdx":1,"toolCall":{"name":"edit_file","args":{"Path":"src/a.rs"}}}"#;
    let expected = ag::Event::Edit(
        EditRequest::new(abs("/w/src/a.rs"), abs("/w")).with_session(Some("s".into())),
    );

    let payload = parse_ag(raw);

    assert_eq!(payload.event, expected);
}

#[test]
fn antigravity_edit_pass_produces_no_feedback() {
    let feedback = ag::edit_feedback(&Outcome::pass());

    assert!(feedback.is_none());
}

#[test]
fn antigravity_edit_degraded_produces_no_feedback() {
    let feedback = ag::edit_feedback(&Outcome::degraded("x"));

    assert!(feedback.is_none());
}

#[test]
fn antigravity_edit_rewrite_asks_agent_to_reread() {
    let rewritten = outcome(
        Verdict::Pass,
        vec![Notice::FileRewritten(abs("/w/src/a.rs"))],
    );

    let feedback = ag::edit_feedback(&rewritten).unwrap_or_else(|| panic!("rewrite feedback"));

    assert!(feedback.contains("Re-read"));
}

#[test]
fn antigravity_edit_fail_injects_feedback() {
    let feedback = ag::edit_feedback(&fail(vec![])).unwrap_or_else(|| panic!("fail feedback"));

    let response = ag::inject(feedback);

    assert_eq!(classify(&response), BlockingMode::InjectedFeedback);
}

#[test]
fn antigravity_stop_idle_payload_is_eligible() {
    let raw = r#"{"conversationId":"s","workspacePaths":["/w"],"executionNum":0,"fullyIdle":true,"terminationReason":"model_stop"}"#;

    let payload = parse_ag(raw);

    assert_eq!(
        payload.event,
        ag::Event::Stop {
            eligible: true,
            continuation_active: None,
        }
    );
}

#[test]
fn antigravity_stop_busy_payload_is_ineligible() {
    let raw = r#"{"conversationId":"s","workspacePaths":["/w"],"executionNum":0,"fullyIdle":false,"terminationReason":"model_stop"}"#;

    let payload = parse_ag(raw);

    assert_eq!(
        payload.event,
        ag::Event::Stop {
            eligible: false,
            continuation_active: None,
        }
    );
}

#[test]
fn antigravity_stop_degraded_is_silent_with_warning() {
    let response = ag::stop_with_outcome(None, &Outcome::degraded("timeout"));

    assert_eq!(classify(&response), BlockingMode::None);
    assert!(has(&response, "timeout"));
}

#[test]
fn antigravity_stop_eligible_continues_on_fail() {
    let response = ag::stop_with_outcome(Some("fix".into()), &fail(vec![]));

    assert_eq!(classify(&response), BlockingMode::ContinueDirective);
}

#[test]
fn antigravity_shell_parses_run_command() {
    let raw = r#"{"conversationId":"s","workspacePaths":["/w"],"stepIdx":1,"toolCall":{"name":"run_command","args":{"CommandLine":"echo hi > src/a.rs"}}}"#;
    let expected = ag::Event::ShellCommand {
        command: "echo hi > src/a.rs".into(),
        root: abs("/w"),
    };

    let payload = parse_ag(raw);

    assert_eq!(payload.event, expected);
}

#[test]
fn antigravity_rejects_not_json() {
    let result = ag::parse("not json");

    assert!(result.is_err());
}
