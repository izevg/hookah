//! Unified adapter contract suite with one named branchless AAA test per harness invariant.

mod antigravity;
mod support;

use hookah_application::{Outcome, StopRequest};
use hookah_domain::verdict::{Notice, Verdict};
use hookah_harness::protocol::{Harness, Invocation, Response};

use crate::support::{
    BAD_CLAUDE_EDIT, BAD_CLAUDE_STOP, BAD_CODEX_EDIT, BAD_CURSOR_EDIT, BAD_CURSOR_STOP,
    BAD_KIMI_EDIT, BAD_PLUGIN_EDIT, BAD_PLUGIN_NO_V, BAD_PLUGIN_STOP, BAD_PLUGIN_V2, BlockingMode,
    CLAUDE_SONNET, CLAUDE_SPEC, CODEX_SPEC, CURSOR_SPEC, KIMI_SPEC, PLUGIN_OPUS, PLUGIN_SONNET,
    PLUGIN_SPEC, SHELL_ADVISORY, abs, assert_degraded_safe, assert_shell_advisory,
    assert_start_degraded, assert_start_pass, classify, edit_invocation, fail, fmt_m, has, os,
    outcome, parse_ok, shell_invocation, start_invocation, stop_invocation,
    synthetic_stop_invocation,
};

fn continuing_stop_invocation() -> Invocation {
    Invocation::Stop {
        request: StopRequest::new(abs("/w")).with_session(Some("s".into())),
        already_continuing: true,
    }
}

macro_rules! stop_section {
    ($name:ident, $harness:expr, $spec:expr, ignored) => {
        #[test]
        fn stop_is_ignored() {
            let invocation = parse_ok(&$harness, $spec.stop0, stringify!($name));

            assert_eq!(invocation, Invocation::Ignore);
        }

        #[test]
        fn synthetic_stop_fail_is_silent() {
            let invocation = synthetic_stop_invocation();

            let response = $harness.render(&invocation, &fail(vec![]));

            assert_eq!(response, Response::silent());
        }
    };
    ($name:ident, $harness:expr, $spec:expr, $stop_mode:expr) => {
        #[test]
        fn stop_parses_first_event() {
            let parsed = parse_ok(&$harness, $spec.stop0, stringify!($name));

            assert_eq!(parsed, stop_invocation());
        }

        #[test]
        fn stop_parses_continuing_event() {
            let parsed = parse_ok(&$harness, $spec.stop1, stringify!($name));

            assert_eq!(parsed, continuing_stop_invocation());
        }

        #[test]
        fn stop_fail_renders_expected_mode() {
            let inv = stop_invocation();

            let response = $harness.render(&inv, &fail(vec![]));

            assert_eq!(classify(&response), $stop_mode);
        }

        #[test]
        fn stop_degraded_never_blocks() {
            let inv = stop_invocation();

            let response = $harness.render(&inv, &Outcome::degraded("timeout"));

            assert_degraded_safe(&response, "timeout", stringify!($name));
        }

        #[test]
        fn stop_loop_guard_never_blocks_twice() {
            let inv = continuing_stop_invocation();

            let response = $harness.render(&inv, &fail(vec![]));

            let non_blocking = !matches!(
                classify(&response),
                BlockingMode::HardBlock | BlockingMode::ContinueDirective
            );
            assert_eq!(response.exit_code, 0);
            assert!(non_blocking);
        }
    };
}

macro_rules! harness_contract_suite {
    (
        $name:ident,
        $harness:expr,
        $spec:expr,
        $model:expr,
        edit: $edit_mode:expr,
        stop: $stop_mode:tt,
        bad: [$(($bad_name:ident, $bad_raw:expr)),* $(,)?]
    ) => {
        mod $name {
            use super::*;

            #[test]
            fn start_parses_event() {
                let raw = fmt_m($spec.start, $model);

                let event = $harness
                    .parse_event(&raw)
                    .unwrap_or_else(|e| panic!("{}: {e}", stringify!($name)));

                assert_eq!(event.invocation, start_invocation());
                assert_eq!(event.model.model.as_deref(), Some($model));
            }

            #[test]
            fn start_pass_renders_silent() {
                let inv = start_invocation();

                let response = $harness.render(&inv, &Outcome::pass());

                assert_start_pass($spec.plugin, &response, stringify!($name));
            }

            #[test]
            fn start_degraded_warns_without_blocking() {
                let inv = start_invocation();

                let response = $harness.render(&inv, &Outcome::degraded("no store"));

                assert_start_degraded($spec.plugin, &response, "no store", stringify!($name));
            }

            #[test]
            fn edit_parses_request_and_model() {
                let raw = fmt_m($spec.edit, $model);

                let event = $harness
                    .parse_event(&raw)
                    .unwrap_or_else(|e| panic!("{}: {e}", stringify!($name)));

                assert_eq!(event.invocation, edit_invocation($spec.batch));
                assert_eq!(event.model.model.as_deref(), Some($model));
            }

            #[test]
            fn edit_pass_exits_zero() {
                let inv = edit_invocation($spec.batch);

                let response = $harness.render(&inv, &Outcome::pass());

                assert_eq!(response.exit_code, 0);
            }

            #[test]
            fn edit_degraded_warns_without_blocking() {
                let inv = edit_invocation($spec.batch);

                let response = $harness.render(&inv, &Outcome::degraded("timeout"));

                assert_degraded_safe(&response, "timeout", stringify!($name));
            }

            #[test]
            fn edit_rewrite_asks_agent_to_reread() {
                let inv = edit_invocation($spec.batch);
                let rewritten = outcome(
                    Verdict::Pass,
                    vec![Notice::FileRewritten(abs("/w/src/a.rs"))],
                );

                let response = $harness.render(&inv, &rewritten);

                assert_eq!(response.exit_code, 0);
                assert_ne!(classify(&response), BlockingMode::ContinueDirective);
                assert!(has(&response, "Re-read"));
            }

            #[test]
            fn edit_fail_matches_blocking_mode() {
                let inv = edit_invocation($spec.batch);

                let response = $harness.render(&inv, &fail(vec![]));

                assert_eq!(classify(&response), $edit_mode);
                assert!(has(&response, "unused"));
            }

            stop_section!($name, $harness, $spec, $stop_mode);

            #[test]
            fn shell_parses_command_invocation() {
                let inv = parse_ok(&$harness, $spec.shell, stringify!($name));

                assert_eq!(inv, shell_invocation());
            }

            #[test]
            fn shell_pass_is_silent() {
                let inv = shell_invocation();

                let response = $harness.render(&inv, &Outcome::pass());

                assert_eq!(response, Response::silent());
            }

            #[test]
            fn shell_advisory_is_non_blocking() {
                let inv = shell_invocation();
                let advisory = fail(vec![Notice::Advisory(SHELL_ADVISORY.into())]);

                let response = $harness.render(&inv, &advisory);

                assert_shell_advisory($spec.ptr, &response, SHELL_ADVISORY, stringify!($name));
            }

            #[test]
            fn rejects_not_json() {
                let result = $harness.parse("not json");

                assert!(result.is_err_and(|e| !e.0.is_empty()));
            }

            $(
                #[test]
                fn $bad_name() {
                    let input = os($bad_raw);

                    let result = $harness.parse(&input);

                    assert!(result.is_err_and(|e| !e.0.is_empty()));
                }
            )*
        }
    };
}

macro_rules! plugin_contract_suite {
    ($name:ident, $harness:expr, $model:expr) => {
        harness_contract_suite!(
            $name, $harness, PLUGIN_SPEC, $model,
            edit: (BlockingMode::ContinueDirective), stop: (BlockingMode::ContinueDirective),
            bad: [
                (rejects_missing_version, BAD_PLUGIN_NO_V),
                (rejects_version_two, BAD_PLUGIN_V2),
                (rejects_incomplete_stop, BAD_PLUGIN_STOP),
                (rejects_incomplete_edit, BAD_PLUGIN_EDIT),
            ]
        );
    };
}

harness_contract_suite!(
    claude, hookah_harness::claude::Claude, CLAUDE_SPEC, CLAUDE_SONNET,
    edit: (BlockingMode::HardBlock), stop: (BlockingMode::HardBlock),
    bad: [(rejects_incomplete_stop, BAD_CLAUDE_STOP), (rejects_incomplete_edit, BAD_CLAUDE_EDIT)]
);
harness_contract_suite!(
    codex, hookah_harness::codex::Codex, CODEX_SPEC, "gpt-5",
    edit: (BlockingMode::ContinueDirective), stop: (BlockingMode::ContinueDirective),
    bad: [(rejects_incomplete_stop, BAD_CLAUDE_STOP), (rejects_incomplete_edit, BAD_CODEX_EDIT)]
);
harness_contract_suite!(
    cursor, hookah_harness::cursor::Cursor, CURSOR_SPEC, "claude-sonnet",
    edit: (BlockingMode::AdvisoryOnly), stop: (BlockingMode::ContinueDirective),
    bad: [(rejects_incomplete_stop, BAD_CURSOR_STOP), (rejects_incomplete_edit, BAD_CURSOR_EDIT)]
);
harness_contract_suite!(
    qoder, hookah_harness::qoder::Qoder, CLAUDE_SPEC, "qoder-1",
    edit: (BlockingMode::InjectedFeedback), stop: (BlockingMode::HardBlock),
    bad: [(rejects_incomplete_stop, BAD_CLAUDE_STOP), (rejects_incomplete_edit, BAD_CLAUDE_EDIT)]
);
harness_contract_suite!(
    zcode, hookah_harness::zcode::ZCode, CLAUDE_SPEC, "glm-4.5",
    edit: (BlockingMode::InjectedFeedback), stop: (BlockingMode::ContinueDirective),
    bad: [(rejects_incomplete_stop, BAD_CLAUDE_STOP), (rejects_incomplete_edit, BAD_CLAUDE_EDIT)]
);
harness_contract_suite!(
    kimi, hookah_harness::kimi::Kimi, KIMI_SPEC, "kimi-k2",
    edit: (BlockingMode::InjectedFeedback), stop: ignored,
    bad: [(rejects_incomplete_edit, BAD_KIMI_EDIT)]
);
plugin_contract_suite!(opencode, hookah_harness::opencode::Opencode, PLUGIN_SONNET);
plugin_contract_suite!(hermes, hookah_harness::hermes::Hermes, PLUGIN_OPUS);
plugin_contract_suite!(pi, hookah_harness::pi::Pi, "openai/gpt-5.3-codex");
plugin_contract_suite!(openclaw, hookah_harness::openclaw::Openclaw, PLUGIN_SONNET);
