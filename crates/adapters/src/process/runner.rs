//! Process runner.
//!
//! Implements `CheckRunner` with `std::process`. Each command starts as the root of a killable process tree (a
//! process group on Unix, a Job Object on Windows, see `tree`); on timeout the whole tree is killed, so child processes of a test runner do not linger. Stdout
//! and stderr are drained on separate threads so a full pipe can never block the child. Does not
//! interpret the output; ecosystem parsers do.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use hookah_application::error::PortError;
use hookah_application::ports::{CheckRunner, ProcessOutput};
use hookah_domain::toolchain::CommandSpec;

use super::tree::{Tree, spawn};

const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// How long to wait for the pipes to close after the process is gone (a stray grandchild may
/// keep them open).
const DRAIN_GRACE: Duration = Duration::from_secs(1);

/// Runs commands as child processes.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessRunner;

impl ProcessRunner {
    /// Runs `spec` bounded by an absolute wall-clock `deadline` covering both process execution
    /// and post-exit stdout/stderr pipe collection so stray descendants holding pipes open can
    /// never overrun a shared discovery budget.
    pub fn run_until(
        &self,
        spec: &CommandSpec,
        targets: &[String],
        deadline: Instant,
    ) -> Result<ProcessOutput, PortError> {
        let now = Instant::now();
        if now >= deadline {
            return Ok(ProcessOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: true,
                output_incomplete: false,
            });
        }
        let wait_deadline = (now + spec.timeout).min(deadline);
        self.run_bounded(spec, targets, wait_deadline, Some(deadline))
    }

    fn run_bounded(
        &self,
        spec: &CommandSpec,
        targets: &[String],
        wait_deadline: Instant,
        hard_drain_deadline: Option<Instant>,
    ) -> Result<ProcessOutput, PortError> {
        let mut command = Command::new(&spec.program);
        command
            .args(spec.expand_args(targets))
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&spec.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, tree) = spawn(&mut command)
            .map_err(|e| PortError::new(format!("cannot start `{}`: {e}", spec.program)))?;

        let out = drain(child.stdout.take());
        let err = drain(child.stderr.take());

        let (status, timed_out) = wait_until(&mut child, tree, wait_deadline)
            .map_err(|e| PortError::new(format!("waiting for `{}`: {e}", spec.program)))?;

        let default_drain = Instant::now() + DRAIN_GRACE;
        let drain_deadline = match hard_drain_deadline {
            Some(hard) => default_drain.min(hard),
            None => default_drain,
        };
        let (stdout, out_incomplete) = collect_until(out, drain_deadline);
        let (stderr, err_incomplete) = collect_until(err, drain_deadline);

        Ok(ProcessOutput {
            exit_code: if timed_out { None } else { status },
            stdout,
            stderr,
            timed_out,
            output_incomplete: out_incomplete || err_incomplete,
        })
    }
}

impl CheckRunner for ProcessRunner {
    fn run(&self, spec: &CommandSpec, targets: &[String]) -> Result<ProcessOutput, PortError> {
        let wait_deadline = Instant::now() + spec.timeout;
        self.run_bounded(spec, targets, wait_deadline, None)
    }
}

/// Reads a pipe to the end on its own thread, tracking any read error.
fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> mpsc::Receiver<(Vec<u8>, bool)> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let read_failed = match pipe {
            Some(mut p) => p.read_to_end(&mut buf).is_err(),
            None => false,
        };
        let _ = tx.send((buf, read_failed));
    });
    rx
}

fn collect_until(rx: mpsc::Receiver<(Vec<u8>, bool)>, deadline: Instant) -> (String, bool) {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let received = if remaining.is_zero() {
        rx.try_recv().ok()
    } else {
        rx.recv_timeout(remaining).ok()
    };
    match received {
        Some((bytes, read_failed)) => (String::from_utf8_lossy(&bytes).into_owned(), read_failed),
        None => (String::new(), true),
    }
}

/// Waits for the child; kills its process tree when `deadline` passes. Returns the exit code and
/// whether the timeout fired.
fn wait_until(
    child: &mut Child,
    mut tree: Tree,
    deadline: Instant,
) -> std::io::Result<(Option<i32>, bool)> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status.code(), false));
        }
        if Instant::now() >= deadline {
            tree.kill(child);
            let _ = child.wait();
            return Ok((None, true));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use hookah_domain::toolchain::Arg;

    use super::*;

    #[test]
    fn run_until_reports_incompleteness_when_only_one_pipe_stays_open() {
        let spec = CommandSpec::new(
            "sh",
            vec![
                Arg::Literal("-c".into()),
                Arg::Literal("sleep 2 >&- & sleep 0.05; printf ready".into()),
            ],
            std::env::temp_dir(),
            Duration::from_secs(5),
        );

        let out = ProcessRunner
            .run_until(&spec, &[], Instant::now() + Duration::from_millis(350))
            .unwrap();

        assert_eq!(out.exit_code, Some(0));
        assert_eq!(out.stdout, "ready");
        assert!(out.output_incomplete);
    }

    #[test]
    fn run_until_bounds_post_exit_pipe_drain_across_both_streams() {
        let dir = std::env::temp_dir();
        let spec = CommandSpec::new(
            "sh",
            vec![
                Arg::Literal("-c".into()),
                Arg::Literal("sleep 3 & echo ready".into()),
            ],
            &dir,
            Duration::from_secs(5),
        );
        let started = Instant::now();
        let deadline = started + Duration::from_millis(350);

        let out = ProcessRunner.run_until(&spec, &[], deadline).unwrap();
        let elapsed = started.elapsed();

        assert!(!out.timed_out);
        assert!(out.output_incomplete);
        assert!(
            elapsed < Duration::from_millis(1_100),
            "run_until must not wait independent 1s drain grace per stream (took {elapsed:?})"
        );
    }
}
