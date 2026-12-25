use hookah_application::Outcome;
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::light::{FindingWaiver, PolicyWaiver};
use hookah_domain::toolchain::CheckKind;
use hookah_domain::verdict::{CheckRecord, CheckStatus, Notice, Report};

use super::*;

#[test]
fn render_json_v1_contains_all_contract_fields() {
    let mut policy = CheckPolicy::strict();
    policy.waivers.push(PolicyWaiver {
        check: CheckKind::Mutation,
        reason: "nightly CI".into(),
    });
    let report = Report::new(
        vec![Finding::new(
            CheckKind::Lint,
            Severity::Error,
            Location::line("src/lib.rs", 4),
            "unused variable",
        )],
        20,
    )
    .unwrap();
    let mut waived = CheckRecord::new(".", CheckKind::Mutation, "mutation", CheckStatus::Skipped)
        .with_reason("over budget");
    waived.waived = true;
    let run = CheckRun {
        outcome: Outcome {
            verdict: Verdict::Fail(report),
            notices: vec![Notice::Degraded("budget notice".into())],
        },
        checks: vec![
            CheckRecord::new(".", CheckKind::Lint, "clippy", CheckStatus::Fail)
                .with_duration_ms(15)
                .with_scope(vec!["src/lib.rs".into()])
                .with_findings_count(1),
            waived,
        ],
        policy,
        scope: vec![PathBuf::from("src/lib.rs")],
    };

    let text = render_json(Phase::Stop, &run);
    assert!(text.ends_with('\n'));
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["v"], 1);
    assert_eq!(doc["hookah_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(doc["phase"], "stop");
    assert_eq!(doc["mode"], "strict");
    assert_eq!(doc["verdict"], "fail");
    assert_eq!(doc["scope"], json!(["src/lib.rs"]));
    assert_eq!(doc["checks"][0]["project"], ".");
    assert_eq!(doc["checks"][0]["kind"], "lint");
    assert_eq!(doc["checks"][0]["tool"], "clippy");
    assert_eq!(doc["checks"][0]["status"], "fail");
    assert_eq!(doc["checks"][0]["duration_ms"], 15);
    assert_eq!(doc["checks"][0]["findings_count"], 1);
    assert_eq!(doc["checks"][0]["reason"], Value::Null);
    assert_eq!(doc["checks"][0]["waived"], false);
    assert_eq!(doc["checks"][1]["status"], "skipped");
    assert_eq!(doc["checks"][1]["waived"], true);
    assert_eq!(doc["findings"], json!(["src/lib.rs:4: unused variable"]));
    assert_eq!(doc["notices"], json!(["hookah: budget notice"]));
    assert_eq!(
        doc["waivers"],
        json!([{"check": "mutation", "reason": "nightly CI"}])
    );
}

#[test]
fn mode_override_strict_flag_returns_strict() {
    let actual = mode_override(true, false);

    assert_eq!(actual, Some(PolicyMode::Strict));
}

#[test]
fn mode_override_assist_flag_returns_assist() {
    let actual = mode_override(false, true);

    assert_eq!(actual, Some(PolicyMode::Assist));
}

#[test]
fn mode_override_without_flags_returns_none() {
    let actual = mode_override(false, false);

    assert_eq!(actual, None);
}

#[test]
fn render_json_emits_distinct_builtin_and_external_slop_records() {
    let run = CheckRun {
        outcome: Outcome::pass(),
        checks: vec![
            CheckRecord::new(".", CheckKind::Slop, "hookah-slop", CheckStatus::Pass),
            CheckRecord::new(".", CheckKind::Slop, "pyscn", CheckStatus::Fail)
                .with_findings_count(2),
            CheckRecord::new(".", CheckKind::Slop, "polyscan", CheckStatus::Error)
                .with_reason("exit 2"),
        ],
        policy: CheckPolicy::assist(),
        scope: vec![PathBuf::from("src/lib.rs")],
    };

    let text = render_json(Phase::Stop, &run);
    let doc: Value = serde_json::from_str(&text).unwrap();

    assert_eq!(doc["v"], 1);
    assert_eq!(doc["verdict"], "pass");
    assert_eq!(doc["checks"][0]["tool"], "hookah-slop");
    assert_eq!(doc["checks"][0]["status"], "pass");
    assert_eq!(doc["checks"][1]["tool"], "pyscn");
    assert_eq!(doc["checks"][1]["status"], "fail");
    assert_eq!(doc["checks"][1]["findings_count"], 2);
    assert_eq!(doc["checks"][2]["tool"], "polyscan");
    assert_eq!(doc["checks"][2]["status"], "error");
    assert_eq!(doc["checks"][2]["reason"], "exit 2");
}

#[test]
fn combine_runs_returns_single_run_without_altering_its_policy() {
    let single = CheckRun {
        outcome: Outcome::pass(),
        checks: vec![CheckRecord::new(
            ".",
            CheckKind::Lint,
            "clippy",
            CheckStatus::Pass,
        )],
        policy: CheckPolicy::assist(),
        scope: vec![PathBuf::from("src/only.rs")],
    };

    let combined = combine_runs(vec![single], 20, Some(PolicyMode::Strict));

    assert_eq!(combined.policy.mode, PolicyMode::Assist);
    assert_eq!(combined.scope, vec![PathBuf::from("src/only.rs")]);
    assert_eq!(combined.checks.len(), 1);
    assert_eq!(combined.outcome.verdict, Verdict::Pass);
}

#[test]
fn combine_runs_merges_multiple_runs_and_deduplicates_scope_and_policy_entries() {
    let shared_waiver = PolicyWaiver {
        check: CheckKind::Mutation,
        reason: "nightly CI".into(),
    };
    let extra_waiver = PolicyWaiver {
        check: CheckKind::Typecheck,
        reason: "legacy module".into(),
    };
    let shared_finding_waiver = FindingWaiver::rule("slop/*");
    let extra_finding_waiver = FindingWaiver::rule("clippy/*");
    let first = CheckRun {
        outcome: Outcome::pass(),
        checks: vec![CheckRecord::new(
            ".",
            CheckKind::Format,
            "rustfmt",
            CheckStatus::Pass,
        )],
        policy: CheckPolicy {
            mode: PolicyMode::Assist,
            required_checks: vec![CheckKind::Lint, CheckKind::Test],
            waivers: vec![shared_waiver.clone()],
            finding_waivers: vec![shared_finding_waiver.clone()],
        },
        scope: vec![PathBuf::from("src/a.rs"), PathBuf::from("src/shared.rs")],
    };
    let failure = Report::new(
        vec![Finding::new(
            CheckKind::Lint,
            Severity::Error,
            Location::line("src/b.rs", 7),
            "dead code",
        )],
        20,
    )
    .unwrap();
    let second = CheckRun {
        outcome: Outcome {
            verdict: Verdict::Fail(failure),
            notices: Vec::new(),
        },
        checks: vec![CheckRecord::new(
            ".",
            CheckKind::Lint,
            "clippy",
            CheckStatus::Fail,
        )],
        policy: CheckPolicy {
            mode: PolicyMode::Strict,
            required_checks: vec![CheckKind::Test, CheckKind::Format],
            waivers: vec![shared_waiver.clone(), extra_waiver.clone()],
            finding_waivers: vec![shared_finding_waiver.clone(), extra_finding_waiver.clone()],
        },
        scope: vec![PathBuf::from("src/shared.rs"), PathBuf::from("src/b.rs")],
    };

    let combined = combine_runs(vec![first, second], 20, None);

    assert_eq!(combined.policy.mode, PolicyMode::Strict);
    assert_eq!(
        combined.policy.required_checks,
        vec![CheckKind::Lint, CheckKind::Test, CheckKind::Format]
    );
    assert_eq!(combined.policy.waivers, vec![shared_waiver, extra_waiver]);
    assert_eq!(
        combined.policy.finding_waivers,
        vec![shared_finding_waiver, extra_finding_waiver]
    );
    assert_eq!(
        combined.scope,
        vec![
            PathBuf::from("src/a.rs"),
            PathBuf::from("src/shared.rs"),
            PathBuf::from("src/b.rs"),
        ]
    );
    assert_eq!(combined.checks.len(), 2);
    assert!(matches!(combined.outcome.verdict, Verdict::Fail(_)));
}

#[test]
fn combine_runs_applies_override_mode_when_no_runs_are_present() {
    let combined = combine_runs(Vec::new(), 20, Some(PolicyMode::Strict));

    assert_eq!(combined.policy.mode, PolicyMode::Strict);
    assert!(combined.checks.is_empty());
    assert!(combined.scope.is_empty());
    assert_eq!(combined.outcome.verdict, Verdict::Pass);
}
