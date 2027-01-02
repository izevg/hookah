//! Versioned plugin input shared by all four JSON clients.
use std::path::PathBuf;

use hookah_application::{EditRequest, StopRequest};
use serde::Deserialize;

use crate::protocol::{
    Invocation, ModelHint, Parsed, PayloadError, clean_model, display_root, resolve_path,
    start_invocation,
};

/// The contract version this build understands.
pub const VERSION: u32 = 1;

#[derive(Deserialize)]
struct Payload {
    v: u32,
    event: Event,
    command: Option<String>,
    cwd: Option<PathBuf>,
    session_id: Option<String>,
    model: Option<String>,
    #[serde(default)]
    files: Vec<PathBuf>,
    #[serde(default)]
    already_continuing: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Event {
    Start,
    Edit,
    Shell,
    Stop,
}

pub(super) fn parse(
    stdin: &str,
    kind: &str,
    install: impl std::fmt::Display,
) -> Result<Parsed, PayloadError> {
    let p: Payload = serde_json::from_str(stdin).map_err(|e| PayloadError(e.to_string()))?;
    if p.v != VERSION {
        return Err(PayloadError(format!(
            "unsupported {kind} contract version {} (expected {VERSION}); reinstall the {kind} \
             with `hookah {install}`",
            p.v
        )));
    }
    let model = ModelHint {
        model: clean_model(p.model.clone()),
        session: p.session_id.clone().filter(|s| !s.is_empty()),
        cwd: p.cwd.clone().filter(|c| c.is_absolute()),
        ..ModelHint::default()
    };
    let invocation = match p.event {
        Event::Start => start_invocation(p.cwd, p.session_id),
        Event::Edit => edit(&p)?,
        Event::Shell => {
            crate::protocol::shell_invocation(p.command.as_deref(), p.cwd, p.session_id)
        }
        Event::Stop => {
            let root = p
                .cwd
                .filter(|c| c.is_absolute())
                .ok_or_else(|| PayloadError("stop event without an absolute cwd".into()))?;
            Invocation::Stop {
                request: StopRequest::new(root).with_session(p.session_id),
                already_continuing: p.already_continuing,
            }
        }
    };
    Ok(Parsed { invocation, model })
}

fn edit(p: &Payload) -> Result<Invocation, PayloadError> {
    let mut requests = Vec::new();
    for path in &p.files {
        let file = resolve_path(path, p.cwd.as_deref())?;
        let root = display_root(&file, p.cwd.as_deref());
        requests.push(EditRequest::new(file, root).with_session(p.session_id.clone()));
    }
    Ok(match requests.len() {
        0 => Invocation::Ignore,
        1 => Invocation::Edit(requests.remove(0)),
        _ => Invocation::EditBatch(requests),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{hermes::Hermes, openclaw::Openclaw, opencode::Opencode, pi::Pi};
    use crate::protocol::Harness;

    #[test]
    fn incompatible_clients_get_their_own_reinstall_command() {
        for (plugin, kind, install) in [
            (&Hermes as &dyn Harness, "plugin", "setup hermes"),
            (&Openclaw, "plugin", "plugin openclaw"),
            (&Opencode, "plugin", "plugin opencode"),
            (&Pi, "extension", "plugin pi"),
        ] {
            assert_eq!(
                plugin.parse(r#"{"v":0,"event":"edit"}"#),
                Err(PayloadError(format!(
                    "unsupported {kind} contract version 0 (expected 1); reinstall the {kind} with `hookah {install}`"
                )))
            );
        }
    }
}
