//! Read-only config inspection, including the model gate for a hook payload.
use crate::{args::HarnessKind, hooks, print_out, render, setup, wiring};
use hookah_adapters::config::env::{Host, resolve as resolve_env};
use hookah_application::{CheckSession, EditRequest, StartSession};
use hookah_domain::path::slashed;
use hookah_harness::antigravity;
use hookah_harness::protocol::{Invocation, ModelHint, Parsed, PayloadError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// `hookah config`: the config files and tool environment in effect for `path`, or with
/// `--hook <harness>`, a dry-run explanation of how a hook payload's model is resolved and filtered.
pub(super) fn run(path: &Path, check_model: Option<&str>, hook: Option<HarnessKind>) -> i32 {
    let target = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = if target.is_dir() {
        target
    } else {
        target.parent().map(Path::to_path_buf).unwrap_or(target)
    };
    if let Some(harness) = hook {
        return config_hook(harness, &dir);
    }
    let found = resolve_env(&dir, &Host::from_process());
    print_out(&render::config(&found, check_model));
    0
}

enum DiagnosticScopes {
    Evaluate(Vec<PathBuf>),
    ShellAdvisory,
    NoPendingFeedback,
    FeedbackUnavailable(String),
}

type Diagnostic = (&'static str, ModelHint, DiagnosticScopes);

fn parse(harness: HarnessKind, stdin: &str) -> Result<Diagnostic, PayloadError> {
    match hooks::adapter(harness) {
        Some(adapter) => adapter.parse_event(stdin).map(invocation_scopes),
        None => antigravity::parse(stdin).map(antigravity_scopes),
    }
}

fn antigravity_scopes(payload: antigravity::Payload) -> Diagnostic {
    let (event, scopes) = match payload.event {
        antigravity::Event::Start => (
            "start",
            DiagnosticScopes::Evaluate(discover_start_scopes(&payload.roots)),
        ),
        antigravity::Event::Edit(req) => (
            "edit",
            DiagnosticScopes::Evaluate(vec![hooks::model::edit_dir(&req).to_path_buf()]),
        ),
        antigravity::Event::ShellCommand { .. } => ("shell", DiagnosticScopes::ShellAdvisory),
        antigravity::Event::BeforeModel => (
            "before-model",
            feedback_scopes(&payload.roots, &payload.session),
        ),
        antigravity::Event::Stop { eligible: true, .. } => (
            "stop",
            DiagnosticScopes::Evaluate(discover_stop_scopes(&payload.roots)),
        ),
        antigravity::Event::Stop {
            eligible: false, ..
        } => (
            "stop (ineligible)",
            DiagnosticScopes::Evaluate(payload.roots),
        ),
        antigravity::Event::Ignore => ("ignore", DiagnosticScopes::Evaluate(payload.roots)),
    };

    (event, payload.model, scopes)
}

fn feedback_scopes(roots: &[PathBuf], session: &str) -> DiagnosticScopes {
    match hooks::antigravity::before_model_scopes(roots, session) {
        hooks::antigravity::BeforeModelScopes::Pending(scopes) => {
            DiagnosticScopes::Evaluate(scopes)
        }
        hooks::antigravity::BeforeModelScopes::Empty => DiagnosticScopes::NoPendingFeedback,
        hooks::antigravity::BeforeModelScopes::Unavailable(msg) => {
            DiagnosticScopes::FeedbackUnavailable(msg)
        }
    }
}

fn invocation_scopes(parsed: Parsed) -> Diagnostic {
    let invocation = parsed.invocation.canonical();
    let (event, scopes) = match &invocation {
        Invocation::Start(req) => (
            "start",
            discover_start_scopes(std::slice::from_ref(&req.cwd)),
        ),
        Invocation::Edit(req) => ("edit", vec![hooks::model::edit_dir(req).to_path_buf()]),
        Invocation::EditBatch(reqs) => ("edit", edit_scopes(reqs)),
        Invocation::Stop { request, .. } => (
            "stop",
            discover_stop_scopes(std::slice::from_ref(&request.root)),
        ),
        Invocation::ShellCommand { .. } => {
            return ("shell", parsed.model, DiagnosticScopes::ShellAdvisory);
        }
        Invocation::Ignore if parsed.model.model_switch => (
            "model-switch",
            parsed.model.cwd.clone().into_iter().collect(),
        ),
        Invocation::Ignore => ("ignore", parsed.model.cwd.clone().into_iter().collect()),
    };
    (event, parsed.model, DiagnosticScopes::Evaluate(scopes))
}

fn edit_scopes(reqs: &[EditRequest]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for req in reqs {
        let dir = hooks::model::edit_dir(req).to_path_buf();
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }

    dirs
}

fn config_hook(harness: HarnessKind, fallback_dir: &Path) -> i32 {
    let mut stdin = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut stdin) {
        let _ = writeln!(std::io::stderr(), "hookah: config: cannot read stdin: {e}");
        return 1;
    }

    let harness_name = setup::target(harness).name();
    let parsed = parse(harness, &stdin);
    let (event, hint, scopes) = match parsed {
        Ok(parts) => parts,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "hookah: config: {e}");
            return 1;
        }
    };
    let resolved = if matches!(scopes, DiagnosticScopes::ShellAdvisory) {
        None
    } else {
        hooks::model::resolve_model_with_source(harness_name, &hint).map(|(id, source)| {
            let label = match source {
                hooks::model::ModelSource::Payload => "payload".to_owned(),
                hooks::model::ModelSource::SessionCache => "session cache".to_owned(),
                hooks::model::ModelSource::Transcript(path) => {
                    format!("transcript: {}", slashed(&path))
                }
            };
            (id, label)
        })
    };
    let model_ref = resolved
        .as_ref()
        .map(|(id, source)| (id.as_str(), source.as_str()));
    match scopes {
        DiagnosticScopes::ShellAdvisory => {
            print_out(&format!(
                "harness: {harness_name}\nevent: {event}\nmodels: bypassed for shell advisories\nShell advisories use [shell_guard] and HOOKAH_SHELL_GUARD.\n"
            ));
        }
        DiagnosticScopes::NoPendingFeedback => {
            print_out(&render::hook_model_check_note(
                harness_name,
                event,
                model_ref,
                "no pending feedback",
                None,
            ));
        }
        DiagnosticScopes::FeedbackUnavailable(msg) => {
            print_out(&render::hook_model_check_note(
                harness_name,
                event,
                model_ref,
                "feedback unavailable",
                Some(&msg),
            ));
        }
        DiagnosticScopes::Evaluate(mut scopes) => {
            if scopes.is_empty() {
                scopes.push(fallback_dir.to_path_buf());
            }
            let host = Host::from_process();
            let evaluated: Vec<(&Path, _)> = scopes
                .iter()
                .map(|scope| (scope.as_path(), resolve_env(scope, &host)))
                .collect();
            print_out(&render::hook_model_check(
                harness_name,
                event,
                model_ref,
                &evaluated,
            ));
        }
    }
    0
}

fn discover_start_scopes(roots: &[PathBuf]) -> Vec<PathBuf> {
    let adapters = wiring::build();
    let start = StartSession::new(adapters.ports());
    let mut scopes = Vec::new();
    for root in roots {
        let found = start.discover_roots(root);
        if found.is_empty() {
            if !scopes.contains(root) {
                scopes.push(root.clone());
            }
        } else {
            for dir in found {
                if !scopes.contains(&dir) {
                    scopes.push(dir);
                }
            }
        }
    }
    scopes
}

fn discover_stop_scopes(roots: &[PathBuf]) -> Vec<PathBuf> {
    let adapters = wiring::build();
    let stop = CheckSession::new(adapters.ports(), 1);
    let mut scopes = Vec::new();
    for root in roots {
        for dir in stop.discover_scopes(root) {
            if !scopes.contains(&dir) {
                scopes.push(dir);
            }
        }
    }
    scopes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_scopes_keep_first_directory_order_without_repeating_siblings() {
        let requests =
            ["src/a.rs", "docs/b.md", "src/c.rs"].map(|file| EditRequest::new(file, "."));

        let scopes = edit_scopes(&requests);

        assert_eq!(scopes, [PathBuf::from("src"), PathBuf::from("docs")]);
    }

    #[test]
    fn stop_scopes_deduplicate_repeated_roots_without_changes() {
        let root = std::env::temp_dir().join(format!("hookah-no-project-{}", std::process::id()));

        let scopes = discover_stop_scopes(&[root.clone(), root.clone()]);

        assert_eq!(scopes, [root]);
    }

    #[test]
    fn missing_feedback_is_distinct_from_an_empty_list_of_scopes() {
        let scopes = feedback_scopes(&[], "session");

        assert!(matches!(scopes, DiagnosticScopes::NoPendingFeedback));
    }
}
