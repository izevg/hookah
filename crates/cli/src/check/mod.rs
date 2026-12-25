//! `hookah check` execution, policy resolution, and JSON v1 verification evidence rendering.

use std::io::Write;
use std::path::{Path, PathBuf};

use hookah_adapters::config::env::{Host, resolve as resolve_env};
use hookah_application::{CheckEdit, CheckRun, CheckSession, EditRequest, StopRequest};
use hookah_domain::light::{CheckPolicy, PolicyMode};
use hookah_domain::path::{display_path, slashed};
use hookah_domain::session::Phase;
use hookah_domain::verdict::Verdict;
use hookah_harness::protocol::{Invocation, canonical_dir, merge_outcomes};
use serde_json::{Value, json};

use crate::hooks;
use crate::render::{self, Style};
use crate::wiring;

/// Maps CLI `--strict` / `--assist` flags to an optional policy mode override.
pub fn mode_override(strict: bool, assist: bool) -> Option<PolicyMode> {
    if strict {
        Some(PolicyMode::Strict)
    } else if assist {
        Some(PolicyMode::Assist)
    } else {
        None
    }
}

/// Resolves the effective verification policy for `dir`, applying any CLI mode override.
pub fn resolve_policy(dir: &Path, override_mode: Option<PolicyMode>) -> CheckPolicy {
    let mut policy = resolve_env(dir, &Host::from_process()).policy.policy;
    if let Some(mode) = override_mode {
        policy.mode = mode;
    }
    policy
}

/// Runs `hookah check <paths>...` in the edit phase and returns exit code 0 or 1.
pub fn run_files(
    paths: &[PathBuf],
    limit: usize,
    as_json: bool,
    override_mode: Option<PolicyMode>,
) -> i32 {
    let adapters = wiring::build();
    let use_case = CheckEdit::new(adapters.ports(), limit);
    let mut runs = Vec::new();
    for path in paths {
        let Some(request) = canonical_edit_request(path) else {
            continue;
        };
        let policy = resolve_policy(hooks::model::edit_dir(&request), override_mode);
        let run = use_case.run_detailed(&request, &policy);
        runs.push((request, run));
    }
    if as_json {
        let combined = combine_runs(
            runs.into_iter().map(|(_, run)| run).collect(),
            limit,
            override_mode,
        );
        let failed = matches!(combined.outcome.verdict, Verdict::Fail(_));
        write_stdout(&render_json(Phase::Edit, &combined));
        return i32::from(failed);
    }
    let style = Style::for_stdout();
    let mut failed = false;
    for (request, run) in &runs {
        failed |= matches!(run.outcome.verdict, Verdict::Fail(_));
        let shown = display_path(&request.file, &request.display_root);
        write_stdout(&render::outcome(style, &shown, &run.outcome));
    }
    i32::from(failed)
}

/// Runs `hookah check --changed` in the stop phase and returns exit code 0 or 1.
pub fn run_changed(
    root: Option<&Path>,
    limit: usize,
    as_json: bool,
    override_mode: Option<PolicyMode>,
) -> i32 {
    let root_dir = canonical_dir(&absolute_dir(root));
    let request = StopRequest::new(root_dir);
    let adapters = wiring::build();
    let policy_for = |dir: &Path| resolve_policy(dir, override_mode);
    let run = CheckSession::new(adapters.ports(), limit)
        .with_budgets(wiring::budgets())
        .run_detailed_with_policy(&request, &policy_for);
    let failed = matches!(run.outcome.verdict, Verdict::Fail(_));
    if as_json {
        write_stdout(&render_json(Phase::Stop, &run));
    } else {
        let shown = display_path(&request.root, &request.display_root);
        let shown = if shown.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            shown
        };
        write_stdout(&render::outcome(Style::for_stdout(), &shown, &run.outcome));
    }
    i32::from(failed)
}

/// Renders one stable JSON v1 verification evidence document with a trailing newline.
pub fn render_json(phase: Phase, run: &CheckRun) -> String {
    let (verdict, findings) = match &run.outcome.verdict {
        Verdict::Pass => ("pass", Vec::new()),
        Verdict::Fail(report) => ("fail", report.lines()),
        Verdict::Degraded(_) => ("degraded", Vec::new()),
    };
    let scope: Vec<String> = run.scope.iter().map(|p| slashed(p)).collect();
    let checks: Vec<Value> = run
        .checks
        .iter()
        .map(|c| {
            json!({
                "project": slashed(&c.project),
                "kind": c.kind.name(),
                "tool": c.tool,
                "status": c.status.name(),
                "scope": c.scope,
                "duration_ms": c.duration_ms,
                "findings_count": c.findings_count,
                "reason": c.reason,
                "waived": c.waived,
            })
        })
        .collect();
    let notices: Vec<String> = run
        .outcome
        .notices
        .iter()
        .map(ToString::to_string)
        .collect();
    let mut waivers: Vec<Value> = run
        .policy
        .waivers
        .iter()
        .map(|w| json!({"check": w.check.name(), "reason": w.reason}))
        .collect();
    for w in &run.policy.finding_waivers {
        let mut obj = serde_json::Map::new();
        if let Some(rule) = &w.rule {
            obj.insert("rule".into(), json!(rule));
        }
        if let Some(tool) = &w.tool {
            obj.insert("tool".into(), json!(tool));
        }
        if let Some(path) = &w.path {
            obj.insert("path".into(), json!(path));
        }
        if let Some(reason) = &w.reason {
            obj.insert("reason".into(), json!(reason));
        }
        waivers.push(Value::Object(obj));
    }
    let doc = json!({
        "v": 1,
        "hookah_version": env!("CARGO_PKG_VERSION"),
        "phase": phase.name(),
        "mode": run.policy.mode.name(),
        "verdict": verdict,
        "scope": scope,
        "checks": checks,
        "findings": findings,
        "notices": notices,
        "waivers": waivers,
    });
    format!("{doc}\n")
}

fn canonical_edit_request(path: &Path) -> Option<EditRequest> {
    let file = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let display_root = std::env::current_dir()
        .unwrap_or_else(|_| file.parent().map(Path::to_path_buf).unwrap_or_default());
    match Invocation::Edit(EditRequest::new(file, display_root)).canonical() {
        Invocation::Edit(request) => Some(request),
        _ => None,
    }
}

fn combine_runs(
    mut runs: Vec<CheckRun>,
    limit: usize,
    override_mode: Option<PolicyMode>,
) -> CheckRun {
    if runs.len() == 1
        && let Some(single) = runs.pop()
    {
        return single;
    }
    let mut policy = CheckPolicy {
        mode: override_mode.unwrap_or(PolicyMode::Assist),
        ..CheckPolicy::default()
    };
    let mut outcomes = Vec::with_capacity(runs.len());
    let mut checks = Vec::new();
    let mut scope = Vec::new();
    for run in runs {
        if run.policy.is_strict() {
            policy.mode = PolicyMode::Strict;
        }
        extend_unique(&mut policy.required_checks, run.policy.required_checks);
        extend_unique(&mut policy.waivers, run.policy.waivers);
        extend_unique(&mut policy.finding_waivers, run.policy.finding_waivers);
        extend_unique(&mut scope, run.scope);
        checks.extend(run.checks);
        outcomes.push(run.outcome);
    }
    let outcome = merge_outcomes(outcomes, limit);
    CheckRun {
        outcome,
        checks,
        policy,
        scope,
    }
}

fn extend_unique<T: PartialEq>(target: &mut Vec<T>, items: Vec<T>) {
    for item in items {
        if !target.contains(&item) {
            target.push(item);
        }
    }
}

fn absolute_dir(root: Option<&Path>) -> PathBuf {
    let dir = root.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    std::path::absolute(&dir).unwrap_or(dir)
}

fn write_stdout(text: &str) {
    let _ = write!(std::io::stdout(), "{text}");
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use hookah_application::Outcome;
    use hookah_domain::finding::{Finding, Location, Severity};
    use hookah_domain::light::PolicyWaiver;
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
        let mut waived =
            CheckRecord::new(".", CheckKind::Mutation, "mutation", CheckStatus::Skipped)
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
}
