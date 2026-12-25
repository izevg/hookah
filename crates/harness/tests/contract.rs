//! Unified adapter contract suite covering all 11 agent harnesses.

use std::path::PathBuf;

use hookah_application::{EditRequest, Outcome, StartRequest, StopRequest};
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::toolchain::CheckKind;
use hookah_domain::verdict::{Notice, Report, Verdict};
use hookah_harness::protocol::{Harness, Invocation, Response};
use hookah_harness::{
    antigravity as ag, claude, codex, cursor, hermes, kimi, openclaw, opencode, pi, qoder, zcode,
};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockingMode {
    HardBlock,
    ContinueDirective,
    InjectedFeedback,
    AdvisoryOnly,
    None,
}

use BlockingMode::{
    AdvisoryOnly as Adv, ContinueDirective as Cont, HardBlock as Hard, InjectedFeedback as Inj,
    None as Silent,
};

#[derive(Clone, Copy)]
struct Spec {
    plugin: bool,
    start: &'static str,
    edit: &'static str,
    batch: bool,
    stop0: &'static str,
    stop1: &'static str,
    shell: &'static str,
    ptr: &'static str,
    bad: &'static [&'static str],
}

const C_S: Spec = Spec {
    plugin: false,
    start: r#"{"hook_event_name":"SessionStart","session_id":"s","cwd":"/w","model":"M"}"#,
    edit: r#"{"hook_event_name":"PostToolUse","tool_name":"Write","session_id":"s","cwd":"/w","model":"M","tool_input":{"file_path":"src/a.rs"}}"#,
    batch: false,
    stop0: r#"{"hook_event_name":"Stop","session_id":"s","cwd":"/w","stop_hook_active":false}"#,
    stop1: r#"{"hook_event_name":"Stop","session_id":"s","cwd":"/w","stop_hook_active":true}"#,
    shell: r#"{"hook_event_name":"PostToolUse","tool_name":"Bash","cwd":"/w","session_id":"s","tool_input":{"command":"echo hi > src/a.rs"}}"#,
    ptr: "/hookSpecificOutput/additionalContext",
    bad: &[
        r#"{"hook_event_name":"Stop"}"#,
        r#"{"hook_event_name":"PostToolUse","tool_name":"Write","tool_input":{"file_path":"a.rs"}}"#,
    ],
};
const CX_S: Spec = Spec {
    edit: r#"{"hook_event_name":"PostToolUse","tool_name":"apply_patch","session_id":"s","cwd":"/w","model":"M","tool_input":{"command":"*** Begin Patch\n*** Add File: src/a.rs\n+x\n*** End Patch"}}"#,
    batch: true,
    bad: &[
        r#"{"hook_event_name":"Stop"}"#,
        r#"{"hook_event_name":"PostToolUse","tool_name":"apply_patch","tool_input":{"command":"*** Add File: a.rs"}}"#,
    ],
    ..C_S
};
const CU_S: Spec = Spec {
    plugin: false,
    start: r#"{"hook_event_name":"sessionStart","session_id":"s","workspace_roots":["/w"],"model":"M"}"#,
    edit: r#"{"hook_event_name":"afterFileEdit","conversation_id":"s","workspace_roots":["/w"],"model":"M","file_path":"src/a.rs"}"#,
    batch: false,
    stop0: r#"{"hook_event_name":"stop","conversation_id":"s","workspace_roots":["/w"],"status":"completed","loop_count":0}"#,
    stop1: r#"{"hook_event_name":"stop","conversation_id":"s","workspace_roots":["/w"],"status":"completed","loop_count":1}"#,
    shell: r#"{"hook_event_name":"afterShellExecution","command":"echo hi > src/a.rs","workspace_roots":["/w"],"session_id":"s"}"#,
    ptr: "/additional_context",
    bad: &[
        r#"{"hook_event_name":"stop","status":"completed"}"#,
        r#"{"hook_event_name":"afterFileEdit","file_path":"a.rs"}"#,
    ],
};
const KM_S: Spec = Spec {
    edit: r#"{"hook_event_name":"PostToolUse","tool_name":"Write","session_id":"s","cwd":"/w","model":"M","tool_input":{"path":"src/a.rs"}}"#,
    stop0: r#"{"hook_event_name":"Stop","cwd":"/w"}"#,
    stop1: "",
    shell: r#"{"hook_event_name":"PostToolUse","tool_name":"Shell","cwd":"/w","session_id":"s","tool_input":{"command":"echo hi > src/a.rs"}}"#,
    ptr: "",
    bad: &[r#"{"hook_event_name":"PostToolUse","tool_name":"Write","tool_input":{"path":"a.rs"}}"#],
    ..C_S
};
const P_S: Spec = Spec {
    plugin: true,
    start: r#"{"v":1,"event":"start","cwd":"/w","session_id":"s","model":"M"}"#,
    edit: r#"{"v":1,"event":"edit","cwd":"/w","session_id":"s","model":"M","files":["src/a.rs"]}"#,
    batch: false,
    stop0: r#"{"v":1,"event":"stop","cwd":"/w","session_id":"s","already_continuing":false}"#,
    stop1: r#"{"v":1,"event":"stop","cwd":"/w","session_id":"s","already_continuing":true}"#,
    shell: r#"{"v":1,"event":"shell","cwd":"/w","session_id":"s","command":"echo hi > src/a.rs"}"#,
    ptr: "/model_text",
    bad: &[
        r#"{"event":"edit","cwd":"/w","files":["a.rs"]}"#,
        r#"{"v":2,"event":"edit","cwd":"/w","files":["a.rs"]}"#,
        r#"{"v":1,"event":"stop"}"#,
        r#"{"v":1,"event":"edit","files":["src/a.rs"]}"#,
    ],
};

const PS: &str = "anthropic/claude-sonnet-4-6";
const PO: &str = "anthropic/claude-opus-4-6";
const CS: &str = "claude-sonnet-4-6";
type Row = (
    &'static str,
    &'static dyn Harness,
    &'static Spec,
    &'static str,
    BlockingMode,
    BlockingMode,
);

// Blocking capability manifest for the 10 Harness trait adapters; Antigravity is tested separately.
const ROWS: &[Row] = &[
    ("claude", &claude::Claude, &C_S, CS, Hard, Hard),
    ("codex", &codex::Codex, &CX_S, "gpt-5", Cont, Cont),
    ("cursor", &cursor::Cursor, &CU_S, "claude-sonnet", Adv, Cont),
    ("qoder", &qoder::Qoder, &C_S, "qoder-1", Inj, Hard),
    ("zcode", &zcode::ZCode, &C_S, "glm-4.5", Inj, Cont),
    ("kimi", &kimi::Kimi, &KM_S, "kimi-k2", Inj, Silent),
    ("opencode", &opencode::Opencode, &P_S, PS, Cont, Cont),
    ("hermes", &hermes::Hermes, &P_S, PO, Cont, Cont),
    ("pi", &pi::Pi, &P_S, "openai/gpt-5.3-codex", Cont, Cont),
    ("openclaw", &openclaw::Openclaw, &P_S, PS, Cont, Cont),
];
const AG_MODES: (BlockingMode, BlockingMode) = (Inj, Cont);

// Single Outcome constructor site to minimize merge friction with application changes.
fn outcome(verdict: Verdict, notices: Vec<Notice>) -> Outcome {
    Outcome { verdict, notices }
}
fn fail(notices: Vec<Notice>) -> Outcome {
    let f = Finding::new(
        CheckKind::Lint,
        Severity::Error,
        Location::line("src/a.rs", 3),
        "unused",
    );
    outcome(
        Verdict::Fail(Report::new(vec![f], 20).unwrap_or_else(|| panic!("report"))),
        notices,
    )
}
fn abs(p: &str) -> PathBuf {
    PathBuf::from(if cfg!(windows) && p.starts_with('/') {
        format!("C:{p}")
    } else {
        p.into()
    })
}
fn os(s: &str) -> String {
    s.replace("\"/", if cfg!(windows) { "\"C:/" } else { "\"/" })
}
fn fmt_m(t: &str, m: &str) -> String {
    os(&t.replace("\"M\"", &format!("\"{m}\"")))
}
fn json(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("{s:?}: {e}"))
}
fn parse_ok(h: &dyn Harness, raw: &str, n: &str) -> Invocation {
    h.parse(&os(raw)).unwrap_or_else(|e| panic!("{n}: {e}"))
}
fn has(r: &Response, needle: &str) -> bool {
    r.stdout.contains(needle) || r.stderr.contains(needle)
}

fn classify_json(v: &Value) -> BlockingMode {
    let dec = v.get("decision").and_then(Value::as_str);
    let cont = matches!(dec, Some("block" | "continue"))
        || v.get("block").and_then(Value::as_bool) == Some(true)
        || v.get("followup_message").and_then(Value::as_str).is_some();
    if cont {
        return Cont;
    }
    let ctx = v
        .pointer("/hookSpecificOutput/additionalContext")
        .and_then(Value::as_str)
        .is_some()
        || v.get("injectSteps").and_then(Value::as_array).is_some();
    if ctx { Inj } else { Silent }
}

fn classify(r: &Response) -> BlockingMode {
    if r.exit_code == 2 {
        return Hard;
    }
    if let Ok(v) = serde_json::from_str::<Value>(&r.stdout) {
        return classify_json(&v);
    }
    if !r.stdout.is_empty() {
        Inj
    } else if !r.stderr.is_empty() {
        Adv
    } else {
        Silent
    }
}

fn degraded_safe(n: &str, h: &dyn Harness, inv: &Invocation) {
    let r = h.render(inv, &Outcome::degraded("timeout"));
    assert!(
        r.exit_code == 0 && !matches!(classify(&r), Hard | Cont) && has(&r, "timeout"),
        "{n}"
    );
}

fn check_start_reply(n: &str, plugin: bool, ok: &Response, dg: &Response) {
    assert!(
        ok.exit_code == 0 && dg.exit_code == 0 && ok.stderr.is_empty(),
        "{n}"
    );
    if !plugin {
        assert!(
            ok.stdout.is_empty() && dg.stdout.is_empty() && has(dg, "no store"),
            "{n}"
        );
        return;
    }
    let (pv, dv) = (json(&ok.stdout), json(&dg.stdout));
    let clean = pv.get("model_text").is_none() && dv.get("model_text").is_none();
    assert!(pv["block"] == false && dv["block"] == false && clean, "{n}");
    assert!(
        dv["user_text"].as_str().unwrap_or("").contains("no store"),
        "{n}"
    );
}

#[test]
fn start_contract_all_trait_harnesses() {
    let want = Invocation::Start(StartRequest::new(abs("/w"), "s"));
    for &(n, h, p, m, _, _) in ROWS {
        let ev = h
            .parse_event(&fmt_m(p.start, m))
            .unwrap_or_else(|e| panic!("{n}: {e}"));
        assert!(
            ev.invocation == want && ev.model.model.as_deref() == Some(m),
            "{n}"
        );
        let ok = h.render(&ev.invocation, &Outcome::pass());
        let dg = h.render(&ev.invocation, &Outcome::degraded("no store"));
        check_start_reply(n, p.plugin, &ok, &dg);
    }
}

#[test]
fn edit_contract_all_trait_harnesses() {
    let note = Notice::FileRewritten(abs("/w/src/a.rs"));
    let rw_o = outcome(Verdict::Pass, vec![note]);
    for &(n, h, p, m, em, _) in ROWS {
        let raw = fmt_m(p.edit, m);
        let ev = h.parse_event(&raw).unwrap_or_else(|e| panic!("{n}: {e}"));
        let rq = EditRequest::new(abs("/w/src/a.rs"), abs("/w")).with_session(Some("s".into()));
        let want = if p.batch {
            Invocation::EditBatch(vec![rq])
        } else {
            Invocation::Edit(rq)
        };
        let ok = ev.invocation == want && ev.model.model.as_deref() == Some(m);
        assert!(
            ok && h.render(&ev.invocation, &Outcome::pass()).exit_code == 0,
            "{n}"
        );
        degraded_safe(n, h, &ev.invocation);
        let rw = h.render(&ev.invocation, &rw_o);
        let fl = h.render(&ev.invocation, &fail(vec![]));
        let rw_ok = rw.exit_code == 0 && classify(&rw) != Cont && has(&rw, "Re-read");
        assert!(rw_ok && classify(&fl) == em && has(&fl, "unused"), "{n}");
    }
}

#[test]
fn stop_contract_and_loop_prevention_all_trait_harnesses() {
    let base = StopRequest::new(abs("/w"));
    let syn = Invocation::Stop {
        request: base.clone(),
        already_continuing: false,
    };
    let req = base.with_session(Some("s".into()));
    let want = Invocation::Stop {
        request: req,
        already_continuing: false,
    };
    for &(n, h, p, _, _, sm) in ROWS {
        let first = parse_ok(h, p.stop0, n);
        if p.stop1.is_empty() {
            let quiet = h.render(&syn, &fail(vec![])) == Response::silent();
            assert!(first == Invocation::Ignore && quiet, "{n}");
            continue;
        }
        let blocked = classify(&h.render(&first, &fail(vec![]))) == sm;
        assert!(first == want && blocked, "{n}");
        degraded_safe(n, h, &first);
        let rep = h.render(&parse_ok(h, p.stop1, n), &fail(vec![]));
        assert!(
            rep.exit_code == 0 && !matches!(classify(&rep), Hard | Cont),
            "{n}"
        );
    }
}

#[test]
fn shell_command_contract_all_trait_harnesses() {
    let adv_msg = "shell advisory";
    let adv = fail(vec![Notice::Advisory(adv_msg.into())]);
    let cmd = "echo hi > src/a.rs".into();
    let want = Invocation::ShellCommand {
        command: cmd,
        cwd: Some(abs("/w")),
        session: Some("s".into()),
    };
    for &(n, h, p, _, _, _) in ROWS {
        let inv = parse_ok(h, p.shell, n);
        let quiet = h.render(&inv, &Outcome::pass()) == Response::silent();
        let r = h.render(&inv, &adv);
        let clean = r.exit_code == 0 && r.stderr.is_empty() && !r.stdout.contains("unused");
        assert!(inv == want && quiet && clean, "{n}");
        if p.ptr.is_empty() {
            assert_eq!(r.stdout.trim_end(), adv_msg, "{n}");
        } else {
            let v = json(&r.stdout);
            let txt = v.pointer(p.ptr).and_then(Value::as_str);
            assert!(
                txt == Some(adv_msg) && !matches!(classify_json(&v), Hard | Cont),
                "{n}"
            );
        }
    }
}

#[test]
fn malformed_payloads_return_errors() {
    for &(n, h, p, _, _, _) in ROWS {
        assert!(h.parse("not json").is_err_and(|e| !e.0.is_empty()), "{n}");
        for raw in p.bad {
            assert!(
                h.parse(&os(raw)).is_err_and(|e| !e.0.is_empty()),
                "{n}: {raw}"
            );
        }
    }
    assert!(ag::parse("not json").is_err());
}

#[test]
fn antigravity_contract_covers_lifecycle_and_degraded() {
    let p = |raw: &str| ag::parse(&os(raw)).unwrap_or_else(|e| panic!("{e}"));
    let st = p(r#"{"conversationId":"s","workspacePaths":["/w"],"modelName":"gemini-4-neon-low"}"#);
    assert!(st.event == ag::Event::Start && st.model.model.as_deref() == Some("gemini-4-neon-low"));
    let mut ack = ag::acknowledge();
    ag::warn(&mut ack, &Outcome::degraded("no store"));
    assert!(ack.exit_code == 0 && ack.stdout == "{}\n" && has(&ack, "no store"));
    let ed = p(
        r#"{"conversationId":"s","workspacePaths":["/w"],"stepIdx":1,"toolCall":{"name":"edit_file","args":{"Path":"src/a.rs"}}}"#,
    );
    let rq = EditRequest::new(abs("/w/src/a.rs"), abs("/w")).with_session(Some("s".into()));
    assert_eq!(ed.event, ag::Event::Edit(rq));
    assert!(
        ag::edit_feedback(&Outcome::pass()).is_none()
            && ag::edit_feedback(&Outcome::degraded("x")).is_none()
    );
    let rw = ag::edit_feedback(&outcome(
        Verdict::Pass,
        vec![Notice::FileRewritten(abs("/w/src/a.rs"))],
    ))
    .unwrap_or_else(|| panic!("rw"));
    let fb = ag::edit_feedback(&fail(vec![])).unwrap_or_else(|| panic!("fail"));
    assert!(rw.contains("Re-read") && classify(&ag::inject(fb)) == AG_MODES.0);
    let s0 = p(
        r#"{"conversationId":"s","workspacePaths":["/w"],"executionNum":0,"fullyIdle":true,"terminationReason":"model_stop"}"#,
    );
    let s1 = p(
        r#"{"conversationId":"s","workspacePaths":["/w"],"executionNum":0,"fullyIdle":false,"terminationReason":"model_stop"}"#,
    );
    assert!(
        s0.event == ag::Event::Stop { eligible: true }
            && s1.event == ag::Event::Stop { eligible: false }
    );
    let allow = ag::stop_with_outcome(None, &Outcome::degraded("timeout"));
    let cont = ag::stop_with_outcome(Some("fix".into()), &fail(vec![]));
    assert!(classify(&allow) == Silent && has(&allow, "timeout") && classify(&cont) == AG_MODES.1);
    let sh = p(
        r#"{"conversationId":"s","workspacePaths":["/w"],"stepIdx":1,"toolCall":{"name":"run_command","args":{"CommandLine":"echo hi > src/a.rs"}}}"#,
    );
    assert!(
        sh.event
            == ag::Event::ShellCommand {
                command: "echo hi > src/a.rs".into(),
                root: abs("/w")
            }
    );
}

#[test]
fn blocking_capability_manifest_matches_live_adapters() {
    let syn = Invocation::Stop {
        request: StopRequest::new(abs("/w")),
        already_continuing: false,
    };
    assert_eq!(ROWS.len() + 1, 11);
    for &(n, h, p, m, em, sm) in ROWS {
        let e = parse_ok(h, &fmt_m(p.edit, m), n);
        let st = if p.stop1.is_empty() {
            syn.clone()
        } else {
            parse_ok(h, p.stop0, n)
        };
        assert_eq!(
            (
                classify(&h.render(&e, &fail(vec![]))),
                classify(&h.render(&st, &fail(vec![])))
            ),
            (em, sm),
            "{n}"
        );
    }
    let fb = ag::edit_feedback(&fail(vec![])).unwrap_or_else(|| panic!("ag"));
    let st = ag::stop_with_outcome(Some("fix".into()), &fail(vec![]));
    assert_eq!((classify(&ag::inject(fb)), classify(&st)), AG_MODES);
}
