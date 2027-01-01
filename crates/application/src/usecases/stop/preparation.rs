//! Ordered test preparation barrier for stop-phase test execution.
//!
//! Ensures prerequisite builds and post-build inspections complete cleanly before any test
//! executable runs. Any build, inspection, or finalization failure aborts immediately so a stale
//! test binary can never produce a false green result.

use std::time::Instant;

use hookah_domain::project::Project;
use hookah_domain::session::Phase;
use hookah_domain::toolchain::{CheckKind, TestPreparation, Tool};
use hookah_domain::verdict::CheckStatus;

use super::super::request::{RunLog, elapsed_ms, prefixed_error};
use crate::ports::{Ports, ProcessOutput};

struct PrepContext<'a> {
    ports: &'a Ports<'a>,
    project: &'a Project,
    tool: &'a Tool,
    targets: &'a [String],
}

/// Executes one stop-phase test tool through its preparation barrier.
///
/// Returns `true` only when at least one test tool actually ran. Preparation, build, inspection,
/// or finalization failures record a [`CheckKind::Test`] problem and return `false`.
pub(crate) fn run_prepared_test_tool(
    ports: &Ports<'_>,
    project: &Project,
    tool: &Tool,
    targets: &[String],
    log: &mut RunLog,
) -> bool {
    let preparation = match ports.detector.prepare_tests(project, tool, targets) {
        Ok(prep) => prep,
        Err(err) => {
            log.record_error(
                CheckKind::Test,
                &tool.name,
                targets.to_vec(),
                prefixed_error(&tool.name, &err.to_string()),
            );
            return false;
        }
    };
    let ctx = PrepContext {
        ports,
        project,
        tool,
        targets,
    };
    match preparation {
        TestPreparation::Direct => log.run_tool(ports, project, Phase::Stop, tool, targets),
        TestPreparation::Ordered { builds, inspect } => run_ordered(&ctx, &builds, &inspect, log),
    }
}

fn run_ordered(ctx: &PrepContext<'_>, builds: &[Tool], inspect: &[Tool], log: &mut RunLog) -> bool {
    if run_barrier_steps(ctx, builds, log).is_none() {
        return false;
    }
    let Some(repairs) = record_or_err(
        ctx,
        ctx.ports
            .detector
            .post_build_repairs(ctx.project, ctx.tool, ctx.targets),
        log,
    ) else {
        return false;
    };
    if run_barrier_steps(ctx, &repairs, log).is_none() {
        return false;
    }
    let Some(inspect_outputs) = run_barrier_steps(ctx, inspect, log) else {
        return false;
    };
    let Some(finalized) = record_or_err(
        ctx,
        ctx.ports
            .detector
            .finalize_tests(ctx.project, ctx.tool, ctx.targets, &inspect_outputs),
        log,
    ) else {
        return false;
    };
    if finalized.is_empty() {
        return false;
    }
    for finalized_tool in &finalized {
        let scoped = finalized_tool.for_phase(Phase::Stop);
        log.run_tool_direct(ctx.ports, ctx.project, &scoped, ctx.targets);
    }
    true
}

fn run_barrier_steps(
    ctx: &PrepContext<'_>,
    steps: &[Tool],
    log: &mut RunLog,
) -> Option<Vec<ProcessOutput>> {
    let mut outputs = Vec::with_capacity(steps.len());
    for step in steps {
        outputs.push(run_barrier_step(ctx.ports, step, ctx.targets, log)?);
    }
    Some(outputs)
}

fn record_or_err<T>(
    ctx: &PrepContext<'_>,
    result: Result<T, crate::error::PortError>,
    log: &mut RunLog,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(err) => {
            log.record_error(
                CheckKind::Test,
                &ctx.tool.name,
                ctx.targets.to_vec(),
                prefixed_error(&ctx.tool.name, &err.to_string()),
            );
            None
        }
    }
}

fn run_barrier_step(
    ports: &Ports<'_>,
    step: &Tool,
    targets: &[String],
    log: &mut RunLog,
) -> Option<ProcessOutput> {
    let started = Instant::now();
    let result = ports.runner.run(&step.command, &[]);
    let duration_ms = elapsed_ms(started);
    let scope = targets.to_vec();
    match result {
        Err(err) => {
            log.record_problem(
                CheckKind::Test,
                &step.name,
                CheckStatus::Error,
                duration_ms,
                scope,
                prefixed_error(&step.name, &err.to_string()),
            );
            None
        }
        Ok(out) if out.timed_out => {
            log.record_problem(
                CheckKind::Test,
                &step.name,
                CheckStatus::Timeout,
                duration_ms,
                scope,
                format!(
                    "{} timed out after {}s",
                    step.name,
                    step.command.timeout.as_secs()
                ),
            );
            None
        }
        Ok(out) if out.exit_code != Some(0) => {
            let detail = failure_detail(step, &out);
            log.record_problem(
                CheckKind::Test,
                &step.name,
                CheckStatus::Error,
                duration_ms,
                scope,
                detail,
            );
            None
        }
        Ok(out) => Some(out),
    }
}

const MAX_DIAGNOSTIC_CHARS: usize = 200;

fn failure_detail(step: &Tool, out: &ProcessOutput) -> String {
    if let Some(line) = first_diagnostic_line(out) {
        return prefixed_error(&step.name, &line);
    }
    match out.exit_code {
        Some(code) => format!("{} failed with exit code {code}", step.name),
        None => format!("{} terminated by signal", step.name),
    }
}

fn first_diagnostic_line(output: &ProcessOutput) -> Option<String> {
    let lines: Vec<String> = output
        .stderr
        .lines()
        .chain(output.stdout.lines())
        .map(sanitize_diagnostic_line)
        .filter(|line| !line.is_empty())
        .collect();
    let chosen = lines
        .iter()
        .find(|line| line.contains("fatal error:") || line.contains("error:"))
        .or_else(|| lines.first())?;
    Some(cap_line(chosen, MAX_DIAGNOSTIC_CHARS))
}

fn sanitize_diagnostic_line(raw: &str) -> String {
    let clean = strip_ansi(raw);
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn cap_line(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let trimmed: String = head.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{trimmed}...")
    } else {
        head
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    #[test]
    fn strips_csi_but_preserves_a_bare_escape_and_literal_brackets() {
        let cleaned = super::strip_ansi("a\u{1b}[31mb[bytes]\u{1b}c\u{1b}[0m");

        assert_eq!(cleaned, "ab[bytes]\u{1b}c");
    }
    use std::path::PathBuf;
    use std::time::Duration;

    use hookah_domain::light::CheckPolicy;
    use hookah_domain::project::Ecosystem;
    use hookah_domain::toolchain::{Arg, CommandSpec, MutationSelection, TestSelection};
    use hookah_domain::verdict::{CheckStatus, Verdict};

    use super::*;
    use crate::PortError;
    use crate::ports::fakes::{World, tool};
    use crate::usecases::check_session::CheckSession;
    use crate::usecases::request::StopRequest;

    fn literal_tool(name: &str, program: &str, arg: &str) -> Tool {
        Tool {
            name: name.into(),
            kind: CheckKind::Test,
            command: CommandSpec::new(
                program,
                vec![Arg::Literal(arg.into())],
                "/r",
                Duration::from_secs(10),
            ),
        }
    }

    fn cpp_world() -> World {
        let mut w = World::new("/r/CMakeLists.txt", vec![tool("ctest", CheckKind::Test)]);
        w.files = vec!["/r/src/foo.cpp".into()];
        w.selection = TestSelection::Targets(vec!["FooTest.DoesX".into()]);
        w
    }

    #[test]
    fn direct_preparation_delegates_to_specialize_and_runs_test() {
        let w = cpp_world();

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(run.outcome.verdict, Verdict::Pass);
        assert_eq!(w.calls(), ["ctest FooTest.DoesX"]);
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].status, CheckStatus::Pass);
    }

    #[test]
    fn ordered_preparation_runs_build_inspect_finalize_and_test_in_order() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake", "--build");
        let inspect = literal_tool("ctest-inspect", "ctest-list", "--show-only=json-v1");
        let final_test = literal_tool("ctest", "ctest-run", "-R");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![inspect],
            }),
        );
        w.run_outputs.insert(
            "ctest-list".into(),
            ProcessOutput {
                exit_code: Some(0),
                stdout: r#"{"tests":[{"name":"FooTest.DoesX"}]}"#.into(),
                stderr: String::new(),
                timed_out: false,
                output_incomplete: false,
            },
        );
        w.finalized_tests
            .insert("ctest".into(), Ok(vec![final_test]));

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(run.outcome.verdict, Verdict::Pass);
        assert_eq!(
            w.calls(),
            ["cmake ", "ctest-list ", "ctest-run FooTest.DoesX"]
        );
        assert_eq!(w.finalized_inspect_outputs.borrow().len(), 1);
        assert_eq!(
            w.finalized_inspect_outputs.borrow()[0][0].stdout,
            r#"{"tests":[{"name":"FooTest.DoesX"}]}"#
        );
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].status, CheckStatus::Pass);
    }

    #[test]
    fn build_non_zero_exit_records_test_error_and_never_runs_remaining_steps() {
        let mut w = cpp_world();
        let build_one = literal_tool("cmake-build-1", "cmake-1", "--build");
        let build_two = literal_tool("cmake-build-2", "cmake-2", "--build");
        let inspect = literal_tool("ctest-inspect", "ctest-list", "--show-only=json-v1");
        let final_test = literal_tool("ctest", "ctest-run", "-R");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build_one, build_two],
                inspect: vec![inspect],
            }),
        );
        w.run_outputs.insert(
            "cmake-1".into(),
            ProcessOutput {
                exit_code: Some(2),
                stdout: String::new(),
                stderr: "\n  src/foo.cpp:10: error: undeclared identifier\nmore lines".into(),
                timed_out: false,
                output_incomplete: false,
            },
        );
        w.finalized_tests
            .insert("ctest".into(), Ok(vec![final_test]));

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(w.calls(), ["cmake-1 "]);
        assert!(w.finalized_inspect_outputs.borrow().is_empty());
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].kind, CheckKind::Test);
        assert_eq!(run.checks[0].status, CheckStatus::Error);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("cmake-build-1: src/foo.cpp:10: error: undeclared identifier")
        );
        assert_eq!(
            run.outcome.verdict,
            Verdict::Degraded("cmake-build-1: src/foo.cpp:10: error: undeclared identifier".into())
        );
    }

    #[test]
    fn build_timeout_records_timeout_and_never_runs_inspect_or_test() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake", "--build");
        let inspect = literal_tool("ctest-inspect", "ctest-list", "--show-only=json-v1");
        let final_test = literal_tool("ctest", "ctest-run", "-R");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![inspect],
            }),
        );
        w.timeouts.push("cmake".into());
        w.finalized_tests
            .insert("ctest".into(), Ok(vec![final_test]));

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(w.calls(), ["cmake "]);
        assert!(w.finalized_inspect_outputs.borrow().is_empty());
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].kind, CheckKind::Test);
        assert_eq!(run.checks[0].status, CheckStatus::Timeout);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("cmake-build timed out after 10s")
        );
    }

    #[test]
    fn build_spawn_error_records_error_and_blocks_mutation() {
        let mut w = World::new(
            "/r/CMakeLists.txt",
            vec![
                tool("ctest", CheckKind::Test),
                tool("mut", CheckKind::Mutation),
            ],
        );
        w.files = vec!["/r/tests/foo_test.cpp".into()];
        w.test_files = vec!["/r/tests/foo_test.cpp".into()];
        w.selection = TestSelection::Targets(vec!["FooTest.DoesX".into()]);
        w.mutants = MutationSelection::Targets(vec!["src/foo.cpp".into()]);
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![literal_tool("cmake-build", "cmake", "--build")],
                inspect: vec![literal_tool(
                    "ctest-inspect",
                    "ctest-list",
                    "--show-only=json-v1",
                )],
            }),
        );
        w.run_fails.push("cmake".into());

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(w.calls(), ["cmake "]);
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].kind, CheckKind::Test);
        assert_eq!(run.checks[0].status, CheckStatus::Error);
    }

    #[test]
    fn inspect_failure_stops_before_finalize_and_never_runs_test() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake", "--build");
        let inspect = literal_tool("ctest-inspect", "ctest-list", "--show-only=json-v1");
        let final_test = literal_tool("ctest", "ctest-run", "-R");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![inspect],
            }),
        );
        w.run_outputs.insert(
            "ctest-list".into(),
            ProcessOutput {
                exit_code: Some(8),
                stdout: "No tests were found".into(),
                stderr: String::new(),
                timed_out: false,
                output_incomplete: false,
            },
        );
        w.finalized_tests
            .insert("ctest".into(), Ok(vec![final_test]));

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(w.calls(), ["cmake ", "ctest-list "]);
        assert!(w.finalized_inspect_outputs.borrow().is_empty());
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].kind, CheckKind::Test);
        assert_eq!(run.checks[0].status, CheckStatus::Error);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("ctest-inspect: No tests were found")
        );
    }

    #[test]
    fn prepare_tests_error_records_test_error_and_never_runs_test() {
        let mut w = cpp_world();
        w.test_preparations
            .insert("ctest".into(), Err(PortError::new("build dir missing")));

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert!(w.calls().is_empty());
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].kind, CheckKind::Test);
        assert_eq!(run.checks[0].status, CheckStatus::Error);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("ctest: build dir missing")
        );
    }

    #[test]
    fn finalize_tests_error_records_test_error_and_never_runs_test() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake", "--build");
        let inspect = literal_tool("ctest-inspect", "ctest-list", "--show-only=json-v1");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![inspect],
            }),
        );
        w.finalized_tests
            .insert("ctest".into(), Err(PortError::new("registration drift")));

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(w.calls(), ["cmake ", "ctest-list "]);
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].kind, CheckKind::Test);
        assert_eq!(run.checks[0].status, CheckStatus::Error);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("ctest: registration drift")
        );
    }

    #[test]
    fn finalize_tests_returning_empty_leaves_test_run_not_run() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake", "--build");
        let inspect = literal_tool("ctest-inspect", "ctest-list", "--show-only=json-v1");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![inspect],
            }),
        );
        w.finalized_tests.insert("ctest".into(), Ok(vec![]));
        let project = Project {
            root: PathBuf::from("/r"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let mut log = RunLog::for_project(PathBuf::from("."));
        let test_tool = tool("ctest", CheckKind::Test);

        let ran = run_prepared_test_tool(
            &w.ports(),
            &project,
            &test_tool,
            &["FooTest.DoesX".into()],
            &mut log,
        );

        assert!(!ran);
        assert_eq!(w.calls(), ["cmake ", "ctest-list "]);
        assert!(log.checks.is_empty());
        assert!(log.failures().is_empty());
    }

    #[test]
    fn build_failure_without_output_reports_exit_code() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake", "--build");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![],
            }),
        );
        w.run_outputs.insert(
            "cmake".into(),
            ProcessOutput {
                exit_code: Some(127),
                stdout: "   \n".into(),
                stderr: String::new(),
                timed_out: false,
                output_incomplete: false,
            },
        );

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(run.checks.len(), 1);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("cmake-build failed with exit code 127")
        );
    }

    #[test]
    fn build_failure_prefers_compiler_error_line_over_ninja_progress() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake", "--build");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![],
            }),
        );
        w.run_outputs.insert(
            "cmake".into(),
            ProcessOutput {
                exit_code: Some(1),
                stdout:
                    "[1/3] Building CXX object math.cpp.o\nsrc/math.cpp:5:37: error: expected ';'"
                        .into(),
                stderr: String::new(),
                timed_out: false,
                output_incomplete: false,
            },
        );

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("cmake-build: src/math.cpp:5:37: error: expected ';'")
        );
    }

    #[test]
    fn build_killed_by_signal_without_output_reports_signal_termination() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake", "--build");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![],
            }),
        );
        w.run_outputs.insert(
            "cmake".into(),
            ProcessOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                output_incomplete: false,
            },
        );

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(run.checks.len(), 1);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("cmake-build terminated by signal")
        );
    }

    #[test]
    fn build_failure_strips_ansi_compacts_whitespace_and_caps_long_output() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake", "--build");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![],
            }),
        );
        let long_tail = "x".repeat(400);
        w.run_outputs.insert(
            "cmake".into(),
            ProcessOutput {
                exit_code: Some(1),
                stdout: format!(
                    "\u{1b}[32m[1/2]\u{1b}[0m   building\n\u{1b}[1;31msrc/a.cpp:7:3:\u{1b}[0m   error:   boom {long_tail}\n"
                ),
                stderr: String::new(),
                timed_out: false,
                output_incomplete: false,
            },
        );

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        let reason = run.checks[0].reason.as_deref().unwrap();
        assert!(!reason.contains('\u{1b}'));
        assert!(reason.starts_with("cmake-build: src/a.cpp:7:3: error: boom "));
        assert!(reason.ends_with("..."));
        assert!(reason.len() <= "cmake-build: ".len() + 200);
    }

    #[test]
    fn post_build_repairs_run_through_runner_before_inspect_and_finalize() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake-1", "--build");
        let repair = literal_tool("cmake-build", "cmake-repair", "--build");
        let inspect = literal_tool("ctest-inspect", "ctest-list", "--show-only=json-v1");
        let final_test = literal_tool("ctest", "ctest-run", "-R");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![inspect],
            }),
        );
        w.post_build_repairs
            .insert("ctest".into(), Ok(vec![repair]));
        w.finalized_tests
            .insert("ctest".into(), Ok(vec![final_test]));

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(run.outcome.verdict, Verdict::Pass);
        assert_eq!(
            w.calls(),
            [
                "cmake-1 ",
                "cmake-repair ",
                "ctest-list ",
                "ctest-run FooTest.DoesX"
            ]
        );
    }

    #[test]
    fn post_build_repairs_failure_aborts_before_inspect_and_test() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake-1", "--build");
        let repair = literal_tool("cmake-build", "cmake-repair", "--build");
        let inspect = literal_tool("ctest-inspect", "ctest-list", "--show-only=json-v1");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![inspect],
            }),
        );
        w.post_build_repairs
            .insert("ctest".into(), Ok(vec![repair]));
        w.run_outputs.insert(
            "cmake-repair".into(),
            ProcessOutput {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "live/a.hpp:1:2: error: #error BROKEN".into(),
                timed_out: false,
                output_incomplete: false,
            },
        );

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(w.calls(), ["cmake-1 ", "cmake-repair "]);
        assert!(w.finalized_inspect_outputs.borrow().is_empty());
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].status, CheckStatus::Error);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("cmake-build: live/a.hpp:1:2: error: #error BROKEN")
        );
    }

    #[test]
    fn post_build_repairs_error_records_test_error_before_inspect() {
        let mut w = cpp_world();
        let build = literal_tool("cmake-build", "cmake-1", "--build");
        let inspect = literal_tool("ctest-inspect", "ctest-list", "--show-only=json-v1");
        w.test_preparations.insert(
            "ctest".into(),
            Ok(TestPreparation::Ordered {
                builds: vec![build],
                inspect: vec![inspect],
            }),
        );
        w.post_build_repairs
            .insert("ctest".into(), Err(PortError::new("unsafe object path")));

        let run = CheckSession::new(w.ports(), 20)
            .run_detailed(&StopRequest::new("/r"), &CheckPolicy::assist());

        assert_eq!(w.calls(), ["cmake-1 "]);
        assert!(w.finalized_inspect_outputs.borrow().is_empty());
        assert_eq!(run.checks.len(), 1);
        assert_eq!(run.checks[0].status, CheckStatus::Error);
        assert_eq!(
            run.checks[0].reason.as_deref(),
            Some("ctest: unsafe object path")
        );
    }
}
