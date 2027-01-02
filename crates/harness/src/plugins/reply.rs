//! Versioned plugin output. Warnings stay separate from model feedback.
use hookah_application::Outcome;
use hookah_domain::session::Phase;
use serde::Serialize;

use crate::plugins::contract::VERSION;
use crate::protocol::{
    Invocation, Response, blocking_report, degraded_warnings, edit_context, problems,
    report_feedback, start_context, stop_warnings,
};

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Reply {
    v: u32,
    block: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_text: Option<String>,
}

/// Renders `outcome` for the versioned plugin protocol.
pub fn render(invocation: &Invocation, outcome: &Outcome) -> Response {
    let mut reply = Reply {
        v: VERSION,
        block: false,
        model_text: None,
        user_text: user_text(invocation, outcome),
    };
    match invocation {
        Invocation::ShellCommand { .. } => {
            return crate::protocol::shell_response(outcome, |text| {
                let value = serde_json::json!({"v": VERSION, "model_text": text});
                format!("{value}\n")
            });
        }
        Invocation::Ignore => {}
        Invocation::Start(_) => reply.model_text = start_context(outcome),
        Invocation::Edit(_) | Invocation::EditBatch(_) => match blocking_report(outcome) {
            Some(report) => {
                reply.block = true;
                reply.model_text = Some(report_feedback(Phase::Edit, report, outcome));
            }
            None => reply.model_text = edit_context(outcome),
        },
        Invocation::Stop {
            already_continuing, ..
        } => {
            if let Some(report) = blocking_report(outcome) {
                if *already_continuing {
                    reply.user_text = Some(format!(
                        "hookah: {} still failing; not blocking again.\n{report}",
                        problems(report)
                    ));
                } else {
                    reply.block = true;
                    reply.model_text = Some(report_feedback(Phase::Stop, report, outcome));
                }
            }
        }
    }
    Response {
        exit_code: 0,
        stdout: format!("{}\n", serde_json::to_string(&reply).unwrap_or_default()),
        stderr: String::new(),
    }
}

fn user_text(invocation: &Invocation, outcome: &Outcome) -> Option<String> {
    let warnings = match invocation {
        Invocation::Stop { .. } if blocking_report(outcome).is_none() => stop_warnings(outcome),
        _ => degraded_warnings(outcome),
    };
    (!warnings.is_empty()).then(|| warnings.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hookah_application::{EditRequest, StopRequest};
    use hookah_domain::finding::{Finding, Location, Severity};
    use hookah_domain::toolchain::CheckKind;
    use hookah_domain::verdict::{Notice, Report, Verdict};
    use serde_json::{Value, json};

    fn stop() -> Invocation {
        Invocation::Stop {
            request: StopRequest::new("/w"),
            already_continuing: false,
        }
    }

    fn passing_with_advisory() -> Outcome {
        Outcome {
            verdict: Verdict::Pass,
            notices: vec![Notice::Advisory("check complexity".into())],
        }
    }

    #[test]
    fn passing_stop_sends_advisory_only_to_user() -> serde_json::Result<()> {
        let response = render(&stop(), &passing_with_advisory());

        let reply: Value = serde_json::from_str(&response.stdout)?;
        assert_eq!(
            reply,
            json!({"v": 1, "block": false, "user_text": "check complexity"})
        );
        Ok(())
    }

    #[test]
    fn blocking_stop_only_warns_user_about_degradation() -> Result<(), Box<dyn std::error::Error>> {
        let finding = Finding::new(
            CheckKind::Lint,
            Severity::Error,
            Location::line("a.rs", 1),
            "unused variable",
        );
        let degraded = Notice::Degraded("timed out".into());
        let outcome = Outcome {
            verdict: Verdict::Fail(Report::new(vec![finding], 20).ok_or("missing report")?),
            notices: vec![
                Notice::Advisory("check complexity".into()),
                degraded.clone(),
            ],
        };

        let response = render(&stop(), &outcome);

        let reply: Value = serde_json::from_str(&response.stdout)?;
        assert_eq!(reply["block"], true);
        assert_eq!(reply["user_text"], degraded.to_string());
        Ok(())
    }

    #[test]
    fn passing_edit_sends_advisory_only_to_model() -> serde_json::Result<()> {
        let edit = Invocation::Edit(EditRequest::new("/w/a.rs", "/w"));

        let response = render(&edit, &passing_with_advisory());

        let reply: Value = serde_json::from_str(&response.stdout)?;
        assert_eq!(
            reply,
            json!({"v": 1, "block": false, "model_text": "check complexity"})
        );
        Ok(())
    }
}
