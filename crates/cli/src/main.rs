//! `hookah` binary entry point.
//!
//! Parses arguments, builds the object graph, runs the command, and maps the result to an exit
//! code. In `hook` mode everything runs inside the fail-open guard: a panic, an unreadable
//! payload, or any internal error yields a stderr warning and exit code 0. The only non-zero hook
//! exit is the deliberate 2 of a failing verdict.

mod args;
mod check;
mod config;
mod hooks;
mod recommend;
mod render;
mod setup;
mod slop;
mod ui;
mod update;
mod wiring;

use std::io::{Read, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use hookah_adapters::config::env::{Host, hints_enabled};
use hookah_application::{
    CheckEdit, CheckSession, ComputeBaseline, Outcome, ReadStatus, StartSession,
};
use hookah_domain::project::locate_project;
use hookah_harness::protocol::{Harness, Invocation, Response, canonical_dir, merge_outcomes};

use crate::args::{Cli, Command, HarnessKind, MaintenanceCommand};
use crate::render::Style;

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => return parse_error(e),
    };
    exit(dispatch(cli))
}

fn parse_error(e: clap::Error) -> ExitCode {
    // A malformed hook command line must not block the agent (clap would exit 2).
    let is_hook = std::env::args().nth(1).as_deref() == Some("hook");
    let code = if is_hook { 0 } else { e.exit_code() };
    let _ = if e.use_stderr() {
        writeln!(std::io::stderr(), "{e}")
    } else {
        writeln!(std::io::stdout(), "{e}")
    };

    exit(code)
}

fn dispatch(cli: Cli) -> i32 {
    let limit = cli.report_limit;
    match cli.command {
        Command::Check {
            changed,
            paths,
            root,
            json,
            strict,
            assist,
        } => check::run(
            &paths,
            root.as_deref(),
            changed,
            limit,
            json,
            check::mode_override(strict, assist),
        ),
        Command::Slop(args) => slop::run(args, limit),
        Command::Ui(args) => ui::run(args, limit),
        Command::Status { root, json } => status(root.as_deref(), json),
        Command::Hook { harness } => guarded_hook(harness, limit),
        Command::Plugin { harness, out } => setup::plugin(harness, out.as_deref()),
        Command::Setup(args) => setup::run(&args),
        Command::Uninstall(args) => setup::uninstall(&args),
        Command::Maintenance(command) => maintenance(command),
    }
}

fn maintenance(command: MaintenanceCommand) -> i32 {
    match command {
        MaintenanceCommand::Baseline {
            session,
            root,
            generation,
        } => baseline(&root, &session, generation.as_deref()),
        MaintenanceCommand::Update { check, background } => update::run(check, background),
        MaintenanceCommand::Config { path, model, hook } => {
            config::run(&path, model.as_deref(), hook)
        }
        MaintenanceCommand::Detect { path } => detect(&path),
        MaintenanceCommand::Recommend(args) => recommend::run(&args),
    }
}

fn exit(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// `hookah baseline`: the background job. Failures are recorded in the store; the exit code is
/// always 0, and publication contention emits a fail-open warning to stderr.
fn baseline(root: &Path, session: &str, generation: Option<&str>) -> i32 {
    let adapters = wiring::build();
    if let Err(err) = ComputeBaseline::new(adapters.ports()).run_claimed(root, session, generation)
        && err.message().contains("baseline publication")
    {
        let _ = writeln!(std::io::stderr(), "hookah: warning: {err}");
    }
    0
}

/// `hookah status`: the latest recorded outcome per project under `root`. Exit 0 whatever the
/// outcomes are: it reports, it does not judge.
fn status(root: Option<&Path>, json: bool) -> i32 {
    let canonical = canonical_dir(&absolute_dir(root));
    let adapters = wiring::build();
    let found = ReadStatus::new(adapters.ports()).run(&canonical);
    print_out(&if json {
        render::status_json(&canonical, &found)
    } else {
        render::status_text(&found)
    });
    0
}

/// `root`, or the current directory, as an absolute path.
fn absolute_dir(root: Option<&Path>) -> PathBuf {
    let dir = root.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    std::path::absolute(&dir).unwrap_or(dir)
}

/// `hookah detect`: print what would run for `path`.
fn detect(path: &Path) -> i32 {
    let adapters = wiring::build();
    let ports = adapters.ports();
    let file = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let style = Style::for_stdout();
    let found = match ports.locator.manifests_above(&file) {
        Ok(manifests) => locate_project(&file, &manifests),
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "hookah: locating project: {e}");
            return 1;
        }
    };
    let Some(project) = found else {
        print_out(&render::detection(style, None));
        return 0;
    };
    match adapters.detector().detect_traced(&project) {
        Ok((toolchain, origin)) => {
            print_out(&render::detection(
                style,
                Some((&project, &toolchain, origin)),
            ));
            0
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "hookah: detecting toolchain: {e}");
            1
        }
    }
}

/// Runs the hook and converts any panic into a non-blocking warning.
fn guarded_hook(harness: HarnessKind, limit: usize) -> i32 {
    panic::set_hook(Box::new(|_| {}));
    let result = panic::catch_unwind(AssertUnwindSafe(|| hook(harness, limit)));
    let response = result.unwrap_or_else(|_| Response {
        exit_code: 0,
        stdout: String::new(),
        stderr: "hookah: internal error, skipping checks\n".into(),
    });
    let _ = write!(std::io::stdout(), "{}", response.stdout);
    let _ = write!(std::io::stderr(), "{}", response.stderr);
    response.exit_code
}

/// `hookah hook <harness>`: payload on stdin, `Response` out. Errors fail open.
fn hook(harness: HarnessKind, limit: usize) -> Response {
    let mut stdin = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut stdin) {
        return warning(format!("cannot read hook payload: {e}"));
    }

    match hooks::adapter(harness) {
        Some(adapter) => run_harness(setup::target(harness).name(), adapter, &stdin, limit),
        None => hooks::antigravity::run(&stdin, limit),
    }
}

fn run_harness(name: &str, harness: &dyn Harness, stdin: &str, limit: usize) -> Response {
    let parsed = match harness.parse_event(stdin) {
        Ok(parsed) => parsed,
        Err(e) => return warning(e.to_string()),
    };
    if let Invocation::ShellCommand { command, cwd, .. } = &parsed.invocation {
        return hooks::shell::advisory(command, cwd.as_deref()).map_or_else(
            Response::silent,
            |text| {
                let mut outcome = Outcome::pass();
                outcome
                    .notices
                    .push(hookah_domain::verdict::Notice::Advisory(text));
                harness.render(&parsed.invocation, &outcome)
            },
        );
    }
    let invocation = parsed.invocation.canonical();
    let gate = hooks::model::ModelGate::new(name, &parsed.model);
    // Record/refresh the active session model at event arrival so slow checks on an older edit
    // cannot overwrite a newer model change that arrives while they run.
    hooks::model::record_session_model(name, &invocation, &parsed.model, &gate);
    let invocation = hooks::model::filter_edits(invocation, &gate);
    let outcome = run_invocation(&invocation, limit, &gate);
    harness.render(&invocation, &outcome)
}

fn run_invocation(
    invocation: &Invocation,
    limit: usize,
    gate: &hooks::model::ModelGate<'_>,
) -> Outcome {
    if matches!(
        invocation,
        Invocation::Ignore | Invocation::ShellCommand { .. }
    ) {
        return Outcome::pass();
    }
    let adapters = wiring::build();
    let ports = adapters.ports();
    match invocation {
        Invocation::Edit(request) => {
            let policy = check::resolve_policy(hooks::model::edit_dir(request), None);
            CheckEdit::new(ports, limit)
                .run_detailed(request, &policy)
                .outcome
        }
        Invocation::EditBatch(requests) => {
            let use_case = CheckEdit::new(ports, limit);
            merge_outcomes(
                requests
                    .iter()
                    .map(|r| {
                        let policy = check::resolve_policy(hooks::model::edit_dir(r), None);
                        use_case.run_detailed(r, &policy).outcome
                    })
                    .collect(),
                limit,
            )
        }
        Invocation::Stop { request, .. } => {
            let allow = |dir: &Path| gate.allows(dir);
            let policy_for = |dir: &Path| check::resolve_policy(dir, None);
            CheckSession::new(ports, limit)
                .with_budgets(wiring::budgets())
                .with_dir_filter(&allow)
                .run_detailed_with_policy(request, &policy_for)
                .outcome
        }
        Invocation::Start(request) => {
            let allow = |dir: &Path| gate.allows(dir);
            let host = Host::from_process();
            let hints = |dir: &Path| hints_enabled(Some(dir), &host);
            let mut outcome = StartSession::new(ports)
                .with_dir_filter(&allow)
                .with_hints_filter(&hints)
                .run(request);
            outcome.notices.extend(update::session_start_notice());
            outcome
        }
        Invocation::Ignore | Invocation::ShellCommand { .. } => Outcome::pass(),
    }
}

fn warning(message: String) -> Response {
    Response {
        exit_code: 0,
        stdout: String::new(),
        stderr: format!("hookah: warning: {message}; skipping checks\n"),
    }
}

fn print_out(text: &str) {
    let _ = write!(std::io::stdout(), "{text}");
}
