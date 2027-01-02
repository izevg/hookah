use hookah_application::Outcome;
use hookah_domain::session::Phase;
use serde_json::json;

use crate::protocol::{
    Invocation, Response, blocking_report, degraded_warnings, edit_context, problems,
    report_feedback, start_response, stop_warnings,
};

pub(super) fn render(invocation: &Invocation, outcome: &Outcome) -> Response {
    let mut response = Response::silent();
    match invocation {
        Invocation::ShellCommand { .. } => return crate::protocol::post_tool_advisory(outcome),
        Invocation::Ignore => return response,
        Invocation::Start(_) => return start_response(outcome),
        Invocation::Edit(_) | Invocation::EditBatch(_) => {
            let context = blocking_report(outcome)
                .map(|report| report_feedback(Phase::Edit, report, outcome))
                .or_else(|| edit_context(outcome));
            if let Some(text) = context {
                response = crate::hooks::verdict::context(text);
            }
        }
        Invocation::Stop {
            already_continuing, ..
        } => {
            return stop(outcome, *already_continuing);
        }
    }
    append_warnings(response, degraded_warnings(outcome))
}

fn stop(outcome: &Outcome, continuing: bool) -> Response {
    let mut response = Response::silent();
    let Some(report) = blocking_report(outcome) else {
        return append_warnings(response, stop_warnings(outcome));
    };
    if continuing {
        response.stderr = format!("hookah: {} still failing.\n{report}\n", problems(report));
    } else {
        let reason = report_feedback(Phase::Stop, report, outcome);
        response =
            crate::hooks::verdict::json_response(json!({"decision": "block", "reason": reason}));
    }
    append_warnings(response, degraded_warnings(outcome))
}

fn append_warnings(mut response: Response, warnings: Vec<String>) -> Response {
    for warning in warnings {
        response.stderr.push_str(&warning);
        response.stderr.push('\n');
    }
    response
}
