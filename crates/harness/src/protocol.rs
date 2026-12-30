//! Common harness protocol.
//!
//! - [`Harness`]: the trait every adapter implements: `parse(stdin) -> Invocation` and
//!   `render(invocation, outcome) -> Response`.
//! - [`Invocation`]: which use case a payload asks for.
//! - [`Response`]: what the CLI writes and returns (exit code, stdout, stderr).
//!
//! Also holds the shared fail-open rule: only `Verdict::Fail` may block the agent;
//! `Verdict::Degraded` never does. See [`blocking_report`].

use std::fmt;
use std::path::{Path, PathBuf};

use hookah_application::{EditRequest, Outcome, StartRequest, StopRequest};
use hookah_domain::path::normalize;
use hookah_domain::session::Phase;
use hookah_domain::toolchain::MissingTool;
use hookah_domain::verdict::{Notice, Report, Verdict};

/// What a harness payload asks `hookah` to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    /// A file was just edited: run the edit phase.
    Edit(EditRequest),
    /// Several files were edited by one tool call (for example one patch): run the edit phase
    /// on each and merge the outcomes with [`merge_outcomes`] before rendering.
    EditBatch(Vec<EditRequest>),
    /// The agent wants to stop: run the stop phase.
    Stop {
        /// The use case input.
        request: StopRequest,
        /// The harness says this stop attempt already follows a blocked stop. Blocking again
        /// could loop forever, so adapters must not block in this state.
        already_continuing: bool,
    },
    /// The agent session started: start the session baseline in the background. The answer
    /// must stay silent on stdout; some harnesses add a session-start hook's stdout to the model
    /// context.
    Start(StartRequest),
    /// A shell tool ran a command that may have written source files.
    ShellCommand {
        command: String,
        cwd: Option<PathBuf>,
        session: Option<String>,
    },
    /// An event `hookah` does not care about.
    Ignore,
}

impl Invocation {
    /// Resolves symlinks and aliases (`/var` vs `/private/var`) in every path the request
    /// carries, so they compare equal to the real paths that `git` reports in the stop phase and
    /// relativize cleanly. Paths that do not exist (yet) keep their lexical form.
    pub fn canonical(self) -> Self {
        let edit = |r: EditRequest| {
            EditRequest::new(canonical_file(&r.file), canonical_dir(&r.display_root))
                .with_session(r.session)
        };
        match self {
            Invocation::Edit(r) => Invocation::Edit(edit(r)),
            Invocation::EditBatch(rs) => Invocation::EditBatch(rs.into_iter().map(edit).collect()),
            Invocation::Stop {
                request,
                already_continuing,
            } => Invocation::Stop {
                request: StopRequest::new(canonical_dir(&request.root))
                    .with_display_root(canonical_dir(&request.display_root))
                    .with_session(request.session),
                already_continuing,
            },
            Invocation::Start(r) => {
                Invocation::Start(StartRequest::new(canonical_dir(&r.cwd), r.session))
            }
            Invocation::ShellCommand {
                command,
                cwd,
                session,
            } => Invocation::ShellCommand {
                command,
                cwd: cwd.as_deref().map(canonical_dir),
                session,
            },
            Invocation::Ignore => Invocation::Ignore,
        }
    }
}

/// Canonicalizes the longest existing prefix of `path` and appends the rest unchanged.
pub fn canonical_dir(path: &Path) -> PathBuf {
    let path = normalize(path);
    let mut rest = Vec::new();
    let mut head = path.as_path();
    loop {
        if let Ok(real) = dunce::canonicalize(head) {
            return rest.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                head = parent;
            }
            _ => return path,
        }
    }
}

/// Like [`canonical_dir`], but a symlinked file itself stays what it is.
fn canonical_file(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => canonical_dir(dir).join(name),
        _ => path.to_path_buf(),
    }
}

/// What the CLI writes and returns to the harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Process exit code.
    pub exit_code: i32,
    /// Text for standard output.
    pub stdout: String,
    /// Text for standard error.
    pub stderr: String,
}

impl Response {
    /// Exit 0 with nothing to say.
    pub fn silent() -> Self {
        Self {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }
    }
}

/// A payload that could not be understood. The CLI turns it into a warning and exit code 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadError(pub String);

impl fmt::Display for PayloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "malformed hook payload: {}", self.0)
    }
}

impl std::error::Error for PayloadError {}

/// Model metadata extracted from a harness hook payload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelHint {
    /// Model identifier reported directly in the payload, if any.
    pub model: Option<String>,
    /// Path to the session transcript file, used as a fallback to learn the active model when
    /// the payload omits `model`.
    pub transcript: Option<PathBuf>,
    /// Session identifier reported by the harness, used to correlate session-level model events.
    pub session: Option<String>,
    /// Absolute working directory of the session, if reported.
    pub cwd: Option<PathBuf>,
    /// All absolute workspace roots reported by multi-root harnesses (such as Cursor and
    /// Antigravity), preserving payload order.
    pub roots: Vec<PathBuf>,
    /// True when the event belongs to a subagent whose model is separate from the parent session.
    pub is_subagent: bool,
    /// True when the payload represents an explicit mid-session model switch (`PostModelSwitch`).
    pub model_switch: bool,
}

/// A parsed hook payload: the invocation and any model metadata it carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    /// What the payload asks `hookah` to do.
    pub invocation: Invocation,
    /// Model metadata reported by the harness.
    pub model: ModelHint,
}

/// Trims a raw model identifier and drops empty strings.
pub fn clean_model(model: Option<String>) -> Option<String> {
    model.and_then(|m| {
        let trimmed = m.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

/// Resolves an optional transcript path against `cwd` when relative, ignoring empty paths.
pub fn clean_transcript(path: Option<PathBuf>, cwd: Option<&Path>) -> Option<PathBuf> {
    let path = path.filter(|p| !p.as_os_str().is_empty())?;
    if path.is_absolute() {
        Some(path)
    } else {
        cwd.filter(|c| c.is_absolute()).map(|c| c.join(path))
    }
}

/// A driving adapter for one agent harness.
pub trait Harness {
    /// Parses the raw payload read from standard input, returning both the invocation and any
    /// model metadata it carried.
    fn parse_event(&self, stdin: &str) -> Result<Parsed, PayloadError>;

    /// Parses the raw payload read from standard input into an [`Invocation`].
    fn parse(&self, stdin: &str) -> Result<Invocation, PayloadError> {
        self.parse_event(stdin).map(|parsed| parsed.invocation)
    }

    /// Renders the use case outcome in this harness's protocol.
    fn render(&self, invocation: &Invocation, outcome: &Outcome) -> Response;
}

/// Builds a shell invocation without resolving the working directory on disk.
pub fn shell_invocation(
    command: Option<&str>,
    cwd: Option<PathBuf>,
    session: Option<String>,
) -> Invocation {
    match command.filter(|command| !command.trim().is_empty()) {
        Some(command) => Invocation::ShellCommand {
            command: command.to_owned(),
            cwd: cwd.filter(|path| path.is_absolute()),
            session: session.filter(|session| !session.is_empty()),
        },
        None => Invocation::Ignore,
    }
}

/// Delivers only advisory notices. A shell event can never block or report check results.
pub fn shell_response(outcome: &Outcome, render: impl FnOnce(String) -> String) -> Response {
    let notices = advisory_warnings(outcome);
    if notices.is_empty() {
        return Response::silent();
    }
    Response {
        stdout: render(notices.join("\n")),
        ..Response::silent()
    }
}

/// The PostToolUse response shared by the Claude-compatible hook protocols.
pub fn post_tool_advisory(outcome: &Outcome) -> Response {
    shell_response(outcome, |context| {
        let value = serde_json::json!({
            "hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": context}
        });
        format!("{value}\n")
    })
}

/// The session-start invocation for a payload's `cwd` and session id; both must be usable, or
/// the event is ignored (a baseline is keyed by the session and needs a directory to start in).
pub fn start_invocation(cwd: Option<PathBuf>, session: Option<String>) -> Invocation {
    match (
        cwd.filter(|c| c.is_absolute()),
        session.filter(|s| !s.is_empty()),
    ) {
        (Some(cwd), Some(session)) => Invocation::Start(StartRequest::new(cwd, session)),
        _ => Invocation::Ignore,
    }
}

/// The answer to a session start, the same for every harness: nothing on stdout, and any warning
/// or advisory on stderr. Never blocks.
pub fn start_response(outcome: &Outcome) -> Response {
    let mut warnings = degraded_warnings(outcome);
    warnings.extend(advisory_warnings(outcome));
    Response {
        exit_code: 0,
        stdout: String::new(),
        stderr: warnings.iter().map(|w| format!("{w}\n")).collect(),
    }
}

/// The report that may block the agent, if any. This is the shared fail-open rule: `Pass` and
/// `Degraded` verdicts never block.
pub fn blocking_report(outcome: &Outcome) -> Option<&Report> {
    match &outcome.verdict {
        Verdict::Fail(report) => Some(report),
        Verdict::Pass | Verdict::Degraded(_) => None,
    }
}

/// Merges per-file outcomes into one. A `Fail` in any file wins and combines all findings;
/// otherwise a `Degraded` reason wins over `Pass`. Notices are deduplicated in input order.
pub fn merge_outcomes(outcomes: Vec<Outcome>, limit: usize) -> Outcome {
    let mut findings = Vec::new();
    let mut degraded = None;
    let mut notices = Vec::new();
    for outcome in outcomes {
        match outcome.verdict {
            Verdict::Fail(report) => findings.extend(report.findings().iter().cloned()),
            Verdict::Degraded(reason) => degraded = degraded.or(Some(reason)),
            Verdict::Pass => {}
        }
        for notice in outcome.notices {
            if !notices.contains(&notice) {
                notices.push(notice);
            }
        }
    }
    let verdict = match (Report::new(findings, limit), degraded) {
        (Some(report), _) => Verdict::Fail(report),
        (None, Some(reason)) => Verdict::Degraded(reason),
        (None, None) => Verdict::Pass,
    };
    Outcome { verdict, notices }
}

/// The files a formatter rewrote.
pub fn rewritten_files(outcome: &Outcome) -> Vec<String> {
    outcome
        .notices
        .iter()
        .filter_map(|n| match n {
            Notice::FileRewritten(p) => Some(p.display().to_string()),
            Notice::Degraded(_)
            | Notice::MissingTool(_)
            | Notice::Update(_)
            | Notice::Advisory(_) => None,
        })
        .collect()
}

fn missing_tools(outcome: &Outcome) -> Vec<&MissingTool> {
    outcome
        .notices
        .iter()
        .filter_map(|n| match n {
            Notice::MissingTool(t) => Some(t),
            _ => None,
        })
        .collect()
}

/// Non-blocking advisory lines in their original order.
pub fn advisory_warnings(outcome: &Outcome) -> Vec<String> {
    outcome
        .notices
        .iter()
        .filter_map(|notice| match notice {
            Notice::Advisory(message) => Some(message.clone()),
            _ => None,
        })
        .collect()
}

/// Model context for a non-blocking session start: advisories only.
pub fn start_context(outcome: &Outcome) -> Option<String> {
    let lines = advisory_warnings(outcome);
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Model context for a non-blocking edit: rewrite notices followed by advisories.
pub fn edit_context(outcome: &Outcome) -> Option<String> {
    let files = rewritten_files(outcome);
    let mut lines = Vec::new();
    if !files.is_empty() {
        lines.push(format!(
            "hookah reformatted {}. Re-read before editing.",
            files.join(", ")
        ));
    }
    lines.extend(advisory_warnings(outcome));
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// One user-facing line per missing tool: `name (kind): hint`.
fn missing_line(t: &MissingTool) -> String {
    format!(
        "hookah: tool not installed: {} ({}): {}",
        t.name,
        t.kind.name(),
        t.hint
    )
}

/// Warnings meant for the user only: degradation and update notices, missing tools, and a degraded
/// verdict.
pub fn degraded_warnings(outcome: &Outcome) -> Vec<String> {
    let mut warnings: Vec<String> = outcome
        .notices
        .iter()
        .filter(|n| matches!(n, Notice::Degraded(_) | Notice::Update(_)))
        .map(ToString::to_string)
        .collect();
    let missing = missing_tools(outcome);
    if !missing.is_empty() {
        warnings.extend(missing.iter().map(|t| missing_line(t)));
    }
    if let Verdict::Degraded(reason) = &outcome.verdict {
        warnings.push(format!("hookah: checks incomplete: {reason}"));
    }
    warnings
}

/// User-facing warnings for a non-blocking stop, including advisories.
pub fn stop_warnings(outcome: &Outcome) -> Vec<String> {
    let mut warnings = degraded_warnings(outcome);
    warnings.extend(advisory_warnings(outcome));
    warnings
}

/// The directory paths are shown relative to: the payload `cwd` when absolute, else the file's
/// parent directory.
pub fn display_root(file: &Path, cwd: Option<&Path>) -> PathBuf {
    match cwd.filter(|c| c.is_absolute()) {
        Some(cwd) => cwd.to_path_buf(),
        None => file.parent().map(Path::to_path_buf).unwrap_or_default(),
    }
}

/// "1 problem" or "N problems".
pub fn problems(report: &Report) -> String {
    match report.findings().len() {
        1 => "1 problem".into(),
        n => format!("{n} problems"),
    }
}

/// Model-facing failure feedback. Findings and rewrite notices already carry their paths.
pub fn report_feedback(phase: Phase, report: &Report, outcome: &Outcome) -> String {
    let next = match phase {
        Phase::Edit => "continuing",
        Phase::Stop => "finishing",
    };
    format!(
        "hookah: {}. Fix before {next}.\n{}",
        problems(report),
        report_text(report, outcome)
    )
}

/// The report followed by every notice, one per line.
pub fn report_text(report: &Report, outcome: &Outcome) -> String {
    let mut text = format!("{report}\n");
    for notice in &outcome.notices {
        text.push_str(&format!("{notice}\n"));
    }
    text
}

/// Resolves `path` against `cwd` when relative.
pub fn resolve_path(path: &Path, cwd: Option<&Path>) -> Result<PathBuf, PayloadError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    match cwd.filter(|c| c.is_absolute()) {
        Some(cwd) => Ok(cwd.join(path)),
        None => Err(PayloadError(format!(
            "relative path {} without an absolute cwd",
            path.display()
        ))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use hookah_domain::finding::{Finding, Location, Severity};
    use hookah_domain::toolchain::CheckKind;

    use super::*;
    use crate::testing::abs;

    #[test]
    fn every_direct_shell_hook_parses_and_renders_a_non_blocking_advisory() {
        use crate::{claude, codex, cursor, hermes, kimi, openclaw, opencode, pi, qoder, zcode};

        let command = "printf x > src/a.rs";
        let hook = |tool, key: &str| {
            let mut value = serde_json::json!({
                "hook_event_name": "PostToolUse",
                "tool_name": tool,
                "tool_input": {},
            });
            value["tool_input"][key] = serde_json::json!(command);
            value
        };
        let cursor_shell =
            serde_json::json!({"hook_event_name": "afterShellExecution", "command": command});
        let cursor_post = serde_json::json!({
            "hook_event_name": "postToolUse", "tool_name": "Shell",
            "tool_input": {"command": command}
        });
        let plugin = serde_json::json!({"v": 1, "event": "shell", "command": command});
        for (harness, mut payload, channel) in [
            (
                &claude::Claude as &dyn Harness,
                hook("Bash", "command"),
                "/hookSpecificOutput/additionalContext",
            ),
            (
                &codex::Codex,
                hook("Bash", "command"),
                "/hookSpecificOutput/additionalContext",
            ),
            (
                &codex::Codex,
                hook("shell", "command"),
                "/hookSpecificOutput/additionalContext",
            ),
            (
                &codex::Codex,
                hook("exec_command", "cmd"),
                "/hookSpecificOutput/additionalContext",
            ),
            (
                &qoder::Qoder,
                hook("Bash", "command"),
                "/hookSpecificOutput/additionalContext",
            ),
            (
                &zcode::ZCode,
                hook("Bash", "command"),
                "/hookSpecificOutput/additionalContext",
            ),
            (&kimi::Kimi, hook("Shell", "command"), ""),
            (&cursor::Cursor, cursor_shell, "/additional_context"),
            (&cursor::Cursor, cursor_post, "/additional_context"),
            (&opencode::Opencode, plugin.clone(), "/model_text"),
            (&hermes::Hermes, plugin.clone(), "/model_text"),
            (&pi::Pi, plugin.clone(), "/model_text"),
            (&openclaw::Openclaw, plugin, "/model_text"),
        ] {
            payload["cwd"] = serde_json::json!(abs("/work"));
            payload["session_id"] = serde_json::json!("session");
            let invocation = harness.parse(&payload.to_string()).unwrap();
            assert_eq!(
                invocation,
                Invocation::ShellCommand {
                    command: command.into(),
                    cwd: Some(abs("/work")),
                    session: Some("session".into()),
                }
            );
            assert_eq!(
                harness.render(&invocation, &Outcome::pass()),
                Response::silent()
            );

            let mut outcome = failing("bad.rs");
            outcome
                .notices
                .push(Notice::Advisory("shell advisory".into()));
            let reply = harness.render(&invocation, &outcome);
            assert_eq!(reply.exit_code, 0);
            assert!(reply.stderr.is_empty());
            assert!(!reply.stdout.contains("bad.rs"));
            if channel.is_empty() {
                assert_eq!(reply.stdout.trim_end(), "shell advisory");
            } else {
                let response: serde_json::Value = serde_json::from_str(&reply.stdout).unwrap();
                assert_eq!(
                    response
                        .pointer(channel)
                        .and_then(serde_json::Value::as_str),
                    Some("shell advisory")
                );
                assert!(response.get("decision").is_none());
                assert_ne!(response["block"], true);
            }
        }
    }

    fn failing(path: &str) -> Outcome {
        let f = Finding::new(
            CheckKind::Lint,
            Severity::Error,
            Location::line(path, 1),
            "bad",
        );
        Outcome {
            verdict: Verdict::Fail(Report::new(vec![f], 20).unwrap()),
            notices: vec![],
        }
    }

    #[test]
    fn display_root_prefers_an_absolute_cwd_else_the_file_directory() {
        let file = abs("/w/src/a.rs");
        assert_eq!(display_root(&file, Some(&abs("/w"))), abs("/w"));
        assert_eq!(display_root(&file, Some(Path::new("rel"))), abs("/w/src"));
        assert_eq!(display_root(&file, None), abs("/w/src"));
    }

    #[test]
    fn silent_response_is_exit_zero_and_empty() {
        let r = Response::silent();
        assert_eq!(r.exit_code, 0);
        assert!(r.stdout.is_empty() && r.stderr.is_empty());
    }

    #[test]
    fn payload_error_names_the_problem() {
        assert_eq!(
            PayloadError("no file".into()).to_string(),
            "malformed hook payload: no file"
        );
    }

    #[test]
    fn merge_combines_findings_and_prefers_fail_over_degraded() {
        let merged = merge_outcomes(
            vec![failing("a.rs"), Outcome::degraded("slow"), failing("b.rs")],
            20,
        );
        match merged.verdict {
            Verdict::Fail(r) => assert_eq!(r.findings().len(), 2),
            other => panic!("expected fail, got {other:?}"),
        }
    }

    #[test]
    fn batch_reports_each_notice_once_in_order() {
        let missing = Notice::MissingTool(MissingTool::new(
            "ruff",
            CheckKind::Lint,
            "pip install ruff",
        ));
        let rewrite_a = Notice::FileRewritten("a.py".into());
        let rewrite_b = Notice::FileRewritten("b.py".into());

        let mut first = failing("a.py");
        first.notices = vec![missing.clone(), rewrite_a.clone()];
        let mut second = Outcome::pass();
        second.notices = vec![rewrite_b.clone(), missing.clone()];

        let merged = merge_outcomes(vec![first, second], 20);
        assert_eq!(merged.notices, [missing, rewrite_a, rewrite_b]);
    }

    #[test]
    fn advisories_join_edit_context_and_remain_separate_from_runtime_warnings() {
        let outcome = Outcome {
            verdict: Verdict::Pass,
            notices: vec![
                Notice::FileRewritten("a.rs".into()),
                Notice::Advisory("a.rs:3: Slop".into()),
                Notice::Advisory("+2 more".into()),
            ],
        };
        assert_eq!(advisory_warnings(&outcome), ["a.rs:3: Slop", "+2 more"]);
        assert_eq!(
            edit_context(&outcome).as_deref(),
            Some("hookah reformatted a.rs. Re-read before editing.\na.rs:3: Slop\n+2 more")
        );
        assert!(degraded_warnings(&outcome).is_empty());
    }

    #[test]

    fn advisory_responses_are_non_blocking_in_each_supported_phase() {
        use crate::{
            antigravity, claude, codex, cursor, hermes, kimi, openclaw, opencode, pi, qoder, zcode,
        };

        let edit = Invocation::Edit(EditRequest::new("/w/a.rs", "/w"));
        let stop = Invocation::Stop {
            request: StopRequest::new("/w"),
            already_continuing: false,
        };
        let advisory = "a.rs:3: Slop";
        for verdict in [
            Verdict::Pass,
            Verdict::Degraded("other check failed".into()),
        ] {
            let outcome = Outcome {
                verdict,
                notices: vec![Notice::Advisory(advisory.into())],
            };
            let edit_channel = |response: Response, expected: &str| {
                assert_eq!(response.exit_code, 0);
                assert!(response.stdout.contains(expected), "{response:?}");
                assert_eq!(response.stdout.matches(advisory).count(), 1, "{response:?}");
                assert!(!response.stderr.contains(advisory), "{response:?}");
                assert!(!response.stdout.contains(r#""block":true"#), "{response:?}");
                assert!(
                    !response.stdout.contains(r#""decision":"block""#),
                    "{response:?}"
                );
            };
            let stop_channel = |response: Response| {
                assert_eq!(response.exit_code, 0);
                assert!(
                    response.stdout.contains(advisory) || response.stderr.contains(advisory),
                    "{response:?}"
                );
                assert!(!response.stdout.contains(r#""block":true"#), "{response:?}");
                assert!(
                    !response.stdout.contains(r#""decision":"block""#),
                    "{response:?}"
                );
                assert!(
                    !response.stdout.contains(r#""decision":"continue""#),
                    "{response:?}"
                );
                assert!(
                    !response.stdout.contains("followup_message"),
                    "{response:?}"
                );
            };
            for harness in [
                &claude::Claude as &dyn Harness,
                &codex::Codex,
                &qoder::Qoder,
                &zcode::ZCode,
            ] {
                edit_channel(harness.render(&edit, &outcome), "additionalContext");
                stop_channel(harness.render(&stop, &outcome));
            }
            for harness in [
                &hermes::Hermes as &dyn Harness,
                &openclaw::Openclaw,
                &opencode::Opencode,
                &pi::Pi,
            ] {
                edit_channel(harness.render(&edit, &outcome), "model_text");
                let reply = harness.render(&stop, &outcome);
                let json: serde_json::Value = serde_json::from_str(&reply.stdout).unwrap();
                assert!(json["user_text"].as_str().unwrap().contains(advisory));
                assert!(json.get("model_text").is_none());
                stop_channel(reply);
            }
            edit_channel(kimi::Kimi.render(&edit, &outcome), advisory);
            assert_eq!(kimi::Kimi.render(&stop, &outcome), Response::silent());
            let cursor_edit = cursor::Cursor.render(&edit, &outcome);
            assert_eq!(cursor_edit.exit_code, 0);
            assert!(cursor_edit.stdout.is_empty());
            assert!(cursor_edit.stderr.contains(advisory));
            stop_channel(cursor::Cursor.render(&stop, &outcome));
            let antigravity_edit =
                antigravity::inject(antigravity::edit_feedback(&outcome).unwrap());
            edit_channel(antigravity_edit, "injectSteps");
            stop_channel(antigravity::stop_with_outcome(None, &outcome));
        }
    }

    #[test]
    fn missing_tool_stays_out_of_edit_context() {
        let o = Outcome {
            verdict: Verdict::Pass,
            notices: vec![Notice::MissingTool(MissingTool::new(
                "ruff",
                CheckKind::Lint,
                "pip install ruff",
            ))],
        };
        assert_eq!(edit_context(&o), None);
        assert_eq!(
            degraded_warnings(&o),
            ["hookah: tool not installed: ruff (lint): pip install ruff"]
        );
        assert_eq!(edit_context(&Outcome::pass()), None);
    }

    #[test]
    fn merge_degraded_beats_pass_and_empty_passes() {
        let d = merge_outcomes(vec![Outcome::pass(), Outcome::degraded("slow")], 20);
        assert_eq!(d.verdict, Verdict::Degraded("slow".into()));
        assert_eq!(merge_outcomes(vec![], 20).verdict, Verdict::Pass);
    }

    #[cfg(unix)]
    #[test]
    fn canonical_resolves_aliases_for_existing_and_missing_paths() {
        let base = std::env::temp_dir().join(format!("hookah-canon-{}", std::process::id()));
        let real = base.join("real");
        std::fs::create_dir_all(real.join("src")).unwrap();
        let alias = base.join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let real = dunce::canonicalize(real).unwrap();

        let edit = Invocation::Edit(EditRequest::new(alias.join("src/new.rs"), &alias)).canonical();
        assert_eq!(
            edit,
            Invocation::Edit(EditRequest::new(real.join("src/new.rs"), &real))
        );
        let stop = Invocation::Stop {
            request: StopRequest::new(alias.join("src/..")),
            already_continuing: false,
        }
        .canonical();
        assert_eq!(
            stop,
            Invocation::Stop {
                request: StopRequest::new(&real),
                already_continuing: false
            }
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn start_needs_an_absolute_cwd_and_a_session() {
        assert_eq!(
            start_invocation(Some(abs("/w")), Some("s".into())),
            Invocation::Start(StartRequest::new(abs("/w"), "s"))
        );
        assert_eq!(start_invocation(None, Some("s".into())), Invocation::Ignore);
        assert_eq!(
            start_invocation(Some("w".into()), Some("s".into())),
            Invocation::Ignore
        );
        assert_eq!(
            start_invocation(Some(abs("/w")), Some(String::new())),
            Invocation::Ignore
        );
        assert_eq!(start_invocation(Some(abs("/w")), None), Invocation::Ignore);
    }

    #[test]
    fn a_start_answer_is_silent_on_stdout_and_never_blocks() {
        assert_eq!(start_response(&Outcome::pass()), Response::silent());
        let r = start_response(&Outcome::degraded("no store"));
        assert_eq!(r.exit_code, 0);
        assert!(r.stdout.is_empty());
        assert_eq!(r.stderr, "hookah: checks incomplete: no store\n");
    }

    #[test]
    fn canonical_keeps_sessions_and_resolves_the_start_directory() {
        let edit = Invocation::Edit(
            EditRequest::new(abs("/w/a.rs"), abs("/w")).with_session(Some("s".into())),
        );
        assert_eq!(edit.clone().canonical(), edit);
        let batch = Invocation::EditBatch(vec![
            EditRequest::new(abs("/w/a.rs"), abs("/w")).with_session(Some("s".into())),
        ]);
        assert_eq!(batch.clone().canonical(), batch);
        let stop = Invocation::Stop {
            request: StopRequest::new(abs("/w")).with_session(Some("s".into())),
            already_continuing: false,
        };
        assert_eq!(stop.clone().canonical(), stop);
        let start = Invocation::Start(StartRequest::new(abs("/w/x/.."), "s"));
        assert_eq!(
            start.canonical(),
            Invocation::Start(StartRequest::new(abs("/w"), "s"))
        );
    }

    #[test]
    fn a_session_start_warns_the_user_about_an_update_on_stderr() {
        let mut outcome = Outcome::pass();
        outcome
            .notices
            .push(Notice::Update("hookah 2.0.0 is available".into()));
        assert_eq!(
            degraded_warnings(&outcome),
            ["hookah: hookah 2.0.0 is available"]
        );
        let response = start_response(&outcome);
        assert_eq!(response.exit_code, 0);
        assert!(response.stdout.is_empty());
        assert_eq!(response.stderr, "hookah: hookah 2.0.0 is available\n");
    }
}
