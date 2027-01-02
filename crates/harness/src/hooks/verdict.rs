//! JSON context and warnings shared by Claude-compatible hooks.
use hookah_application::Outcome;
use hookah_domain::session::Phase;
use serde_json::{Value, json};

use crate::protocol::{
    Response, blocking_report, degraded_warnings, edit_context, problems, report_feedback,
    stop_warnings,
};

pub(super) fn edit(outcome: &Outcome, block: fn(String) -> Response) -> Response {
    match blocking_report(outcome) {
        Some(report) => block(report_feedback(Phase::Edit, report, outcome)),
        None => allow(outcome, true),
    }
}

pub(super) fn stop(outcome: &Outcome, continuing: bool, block: fn(String) -> Response) -> Response {
    match blocking_report(outcome) {
        Some(report) if !continuing => block(report_feedback(Phase::Stop, report, outcome)),
        Some(report) => json_response(json!({
            "systemMessage": format!(
                "hookah: {} still failing; not blocking again.\n{report}",
                problems(report)
            ),
        })),
        None => allow(outcome, false),
    }
}

pub(super) fn context(text: String) -> Response {
    json_response(json!({
        "hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": text}
    }))
}

pub(super) fn block(stderr: String) -> Response {
    Response {
        exit_code: 2,
        stdout: String::new(),
        stderr,
    }
}

/// Non-blocking output: model context for rewritten files (edit phase only) and a user warning
/// for degradation.
fn allow(outcome: &Outcome, edit_phase: bool) -> Response {
    let mut out = serde_json::Map::new();
    if edit_phase && let Some(context) = edit_context(outcome) {
        out.insert(
            "hookSpecificOutput".into(),
            json!({"hookEventName": "PostToolUse", "additionalContext": context}),
        );
    }
    let warnings = if edit_phase {
        degraded_warnings(outcome)
    } else {
        stop_warnings(outcome)
    };
    if !warnings.is_empty() {
        out.insert("systemMessage".into(), Value::String(warnings.join("\n")));
    }
    if out.is_empty() {
        Response::silent()
    } else {
        json_response(Value::Object(out))
    }
}

pub(super) fn json_response(value: Value) -> Response {
    Response {
        exit_code: 0,
        stdout: format!("{value}\n"),
        stderr: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{claude::Claude, codex::Codex};
    use crate::protocol::{Harness, Invocation};
    use hookah_application::{EditRequest, StopRequest};
    use hookah_domain::verdict::Notice;

    #[test]
    fn only_edits_send_rewrite_and_advisory_context_to_the_model() {
        let mut outcome = Outcome::degraded("timeout");
        outcome.notices = vec![
            Notice::FileRewritten("changed.rs".into()),
            Notice::Advisory("review".into()),
        ];
        let edit = Invocation::Edit(EditRequest::new("changed.rs", "."));
        let stop = Invocation::Stop {
            request: StopRequest::new("."),
            already_continuing: false,
        };
        let warning = "hookah: checks incomplete: timeout";
        for hook in [&Claude as &dyn Harness, &Codex] {
            assert_eq!(
                hook.render(&edit, &outcome),
                json_response(json!({
                    "hookSpecificOutput": {
                        "hookEventName":"PostToolUse",
                        "additionalContext":"hookah reformatted changed.rs. Re-read before editing.\nreview",
                    },
                    "systemMessage": warning,
                }))
            );
            assert_eq!(
                hook.render(&stop, &outcome),
                json_response(json!({"systemMessage": format!("{warning}\nreview")}))
            );
        }
    }
}
