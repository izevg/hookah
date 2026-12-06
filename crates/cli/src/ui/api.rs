//! Dashboard views over the existing check, status, slop and setup use cases.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use hookah_adapters::config::env::{Host, resolve};
use hookah_application::{AuditSlop, CheckSession, ReadStatus, SlopRequest, StopRequest};
use hookah_domain::path::slashed;
use hookah_domain::verdict::{Report, Verdict};
use hookah_setup::{Detection, Env, Program, Scope, Target};
use serde_json::{Value, json};

use super::{project, server::Error, standings, t3};
use crate::{render, wiring};

pub(super) struct Dashboard {
    root: PathBuf,
    pub(super) port: u16,
    limit: usize,
    checks: Mutex<BTreeMap<PathBuf, Check>>,
    setup: Mutex<()>,
}

#[derive(Clone, Default)]
struct Check {
    running: bool,
    last_error: Option<String>,
    last_output: Option<String>,
}

#[derive(Debug)]
struct Worktree {
    path: PathBuf,
    branch: Option<String>,
}

impl Dashboard {
    pub(super) fn new(root: PathBuf, port: u16, limit: usize) -> Self {
        Self {
            root,
            port,
            limit,
            checks: Mutex::default(),
            setup: Mutex::default(),
        }
    }

    pub(super) fn snapshot(&self, worktree: Option<&str>) -> Result<Value, Error> {
        let selected = worktree.map(|path| self.select(Some(path))).transpose()?;
        let root = selected
            .as_ref()
            .map_or(self.root.as_path(), |tree| tree.path.as_path());
        let adapters = wiring::build();
        let statuses = ReadStatus::new(adapters.ports()).run(root);
        let score = statuses
            .iter()
            .filter_map(|project| project.recorded.as_ref())
            .filter_map(|record| record.status.slop_index.map(|index| (record.at_ms, index)))
            .max()
            .map(|(_, index)| index);
        let check = self.check_state(root);
        Ok(json!({
            "status": standings(&statuses),
            "slop_index": score,
            "check": { "running": check.running, "last_error": check.last_error },
        }))
    }

    pub(super) fn overview(&self, worktree: Option<&str>) -> Result<Value, Error> {
        let tree = self.select(worktree)?;
        let adapters = wiring::build();
        let ports = adapters.ports();
        let statuses = ReadStatus::new(ports).run(&tree.path);
        let mut status = standings(&statuses);
        status["projects"] = json!(
            statuses
                .iter()
                .map(|p| project(p, ports))
                .collect::<Vec<_>>()
        );
        let check = self.check_state(&tree.path);
        let config = resolve(&tree.path, &Host::from_process());
        let slop = AuditSlop::new(ports);
        let agents: Vec<_> = installed(&setup_env(&tree.path))
            .map(|d| agent(&d))
            .collect();
        Ok(json!({
            "root": slashed(&tree.path), "name": tree.name(), "branch": tree.branch,
            "current": tree.path == self.root,
            "status": status,
            "changed_files": changed_files(&tree.path),
            "slop": {
                "overall": audit(&slop, &tree.path, false, self.limit),
                "changed": audit(&slop, &tree.path, true, self.limit),
            },
            "agents": agents,
            "config": {
                "slop_mode": config.slop.config.mode.name(),
                "slop_profile": config.slop.config.profile.name(),
                "slop_source": config.slop.source,
                "files": config.files.iter().map(|path| slashed(path)).collect::<Vec<_>>(),
            },
            "check": {
                "running": check.running,
                "last_error": check.last_error,
                "last_output": check.last_output,
            },
            "t3_snippet": t3::snippet(self.port),
        }))
    }

    pub(super) fn worktrees(&self) -> Value {
        let adapters = wiring::build();
        let ports = adapters.ports();
        let status = ReadStatus::new(ports);
        let slop = AuditSlop::new(ports);
        Value::Array(
            self.trees()
                .into_iter()
                .map(|tree| {
                    let changed = changed_files(&tree.path);
                    let score = slop
                        .run(&SlopRequest {
                            root: tree.path.clone(),
                            changed: true,
                            ..Default::default()
                        })
                        .ok()
                        .map(|audit| audit.score.index);
                    let mut row = standings(&status.run(&tree.path));
                    row["path"] = json!(slashed(&tree.path));
                    row["name"] = json!(tree.name());
                    row["branch"] = json!(tree.branch);
                    row["current"] = json!(tree.path == self.root);
                    row["changed_files"] = json!(changed);
                    row["diff_slop"] = json!(score);
                    row["running"] = json!(self.check_state(&tree.path).running);
                    row
                })
                .collect(),
        )
    }

    pub(super) fn check(self: &Arc<Self>, input: Option<&str>) -> Result<bool, Error> {
        let tree = self.select(input)?;
        self.start_check(tree.path, |root, limit| {
            let adapters = wiring::build();
            let outcome = CheckSession::new(adapters.ports(), limit)
                .with_budgets(wiring::budgets())
                .run(&StopRequest::new(root.to_path_buf()));
            let output = render::outcome(render::Style::for_stdout(), Path::new("."), &outcome);
            let error = match outcome.verdict {
                Verdict::Degraded(reason) => Some(reason),
                _ => None,
            };
            (Some(output), error)
        })
    }

    fn start_check(
        self: &Arc<Self>,
        root: PathBuf,
        check: impl FnOnce(&Path, usize) -> (Option<String>, Option<String>) + Send + 'static,
    ) -> Result<bool, Error> {
        let mut checks = self.checks.lock().map_err(|_| Error::Internal)?;
        let state = checks.entry(root.clone()).or_default();
        if state.running {
            return Ok(false);
        }
        let dashboard = Arc::clone(self);
        let check_root = root.clone();
        std::thread::Builder::new()
            .spawn(move || {
                let (last_output, last_error) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        check(&check_root, dashboard.limit)
                    }))
                    .unwrap_or_else(|_| {
                        (None, Some("Check stopped after an internal error".into()))
                    });
                if let Ok(mut checks) = dashboard.checks.lock() {
                    checks.insert(
                        check_root,
                        Check {
                            running: false,
                            last_error,
                            last_output,
                        },
                    );
                }
            })
            .map_err(|_| Error::Internal)?;
        *state = Check {
            running: true,
            ..Check::default()
        };
        Ok(true)
    }

    fn check_state(&self, root: &Path) -> Check {
        self.checks
            .lock()
            .ok()
            .and_then(|checks| checks.get(root).cloned())
            .unwrap_or_default()
    }

    pub(super) fn setup(&self, input: Option<&str>) -> Result<Value, Error> {
        let tree = self.select(input)?;
        let _guard = self.setup.lock().map_err(|_| Error::Internal)?;
        let env = setup_env(&tree.path);
        let exe = std::env::current_exe().map_err(|_| Error::Internal)?;
        let mut ok = true;
        let mut messages = Vec::new();
        for agent in installed(&env) {
            let name = agent.target.name();
            match needed_scope(&agent) {
                Some(Scope::Project) => match setup_project(agent.target, &env, &exe) {
                    Ok(()) => messages.push(format!("{name}: project hooks configured")),
                    Err(error) => {
                        ok = false;
                        messages.push(format!("{name}: {error}"));
                    }
                },
                Some(Scope::User) => messages.push(format!("{name}: run {}", user_command(name))),
                None => {}
            }
        }
        Ok(json!({"ok": ok, "messages": messages}))
    }

    fn select(&self, input: Option<&str>) -> Result<Worktree, Error> {
        let requested = match input {
            Some("") => return Err(Error::Forbidden),
            Some(path) => canonical(&self.root.join(path)).ok_or(Error::Forbidden)?,
            None => self.root.clone(),
        };
        if requested == self.root {
            return Ok(self.current());
        }
        self.trees()
            .into_iter()
            .find(|tree| tree.path == requested)
            .ok_or(Error::Forbidden)
    }

    fn trees(&self) -> Vec<Worktree> {
        let mut trees = git(&self.root, &["worktree", "list", "--porcelain", "-z"])
            .map_or_else(Vec::new, |bytes| {
                parse_trees(&String::from_utf8_lossy(&bytes))
            });
        let common_dir = |path: &Path| {
            git(
                path,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
        };
        let repository = common_dir(&self.root);
        trees.retain(|tree| {
            tree.path == self.root
                || repository
                    .as_ref()
                    .is_some_and(|repo| common_dir(&tree.path).as_ref() == Some(repo))
        });
        if !trees.iter().any(|tree| tree.path == self.root) {
            trees.insert(0, self.current());
        }
        trees
    }
    fn current(&self) -> Worktree {
        let branch = git(&self.root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .map(|bytes| String::from_utf8_lossy(&bytes).trim_end().to_owned());
        Worktree {
            path: self.root.clone(),
            branch,
        }
    }
}

impl Worktree {
    fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
}

fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn parse_trees(text: &str) -> Vec<Worktree> {
    text.split("\0\0")
        .filter_map(|record| {
            let mut fields = record.split('\0');
            let path = fields.next()?.strip_prefix("worktree ")?;
            let mut branch = None;
            for field in fields {
                if field == "bare" || field.starts_with("prunable ") {
                    return None;
                }
                if let Some(name) = field.strip_prefix("branch refs/heads/") {
                    branch = Some(name.to_owned());
                }
            }
            let path = canonical(Path::new(path))?;
            Some(Worktree { path, branch })
        })
        .collect()
}

fn canonical(path: &Path) -> Option<PathBuf> {
    let path = std::fs::canonicalize(path).ok()?;
    path.is_dir()
        .then(|| hookah_harness::protocol::canonical_dir(&path))
}

fn changed_files(root: &Path) -> usize {
    git(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ],
    )
    .map_or(0, |bytes| bytes.iter().filter(|byte| **byte == 0).count())
}

fn audit(use_case: &AuditSlop<'_>, root: &Path, changed: bool, limit: usize) -> Value {
    let result = use_case.run(&SlopRequest {
        root: root.to_path_buf(),
        changed,
        ..Default::default()
    });
    let report = match result {
        Ok(report) => report,
        Err(error) => return json!({"error": error.to_string()}),
    };
    let lines =
        Report::new(report.findings.clone(), limit).map_or_else(Vec::new, |report| report.lines());
    json!({
        "v": 1, "root": slashed(&report.root), "scoring_version": report.score.scoring_version,
        "direction": "lower-is-better", "index": report.score.index, "partial": report.score.partial,
        "changed_only": report.changed_only,
        "dimensions": report.score.dimensions.iter().map(|d| json!({
            "dimension": d.dimension, "weight": d.weight, "points": d.points,
            "normalized": (d.normalized * 10.0).round() / 10.0,
            "degraded": d.degraded, "summary": d.summary,
        })).collect::<Vec<_>>(),
        "files": report.files.iter().map(|f| json!({
            "path": slashed(&f.path), "score": f.score, "sloc": f.sloc, "max_cc": f.max_cc,
            "findings": f.findings, "is_test": f.is_test,
        })).collect::<Vec<_>>(),
        "findings": lines,
        "finding_details": report.findings.iter().map(|f| json!({
            "path": slashed(&f.location.path), "line": f.location.line,
            "message": f.message, "rule": f.rule,
        })).collect::<Vec<_>>(),
    })
}

fn setup_env(root: &Path) -> Env {
    Env {
        cwd: root.to_path_buf(),
        ..Env::from_process()
    }
}

fn installed(env: &Env) -> impl Iterator<Item = Detection> {
    hookah_setup::detect(env)
        .into_iter()
        .filter(Detection::installed)
}

fn needed_scope(agent: &Detection) -> Option<Scope> {
    match agent {
        Detection { user: true, .. } => None,
        Detection {
            target: Target::Zcode,
            ..
        }
        | Detection { project: None, .. } => Some(Scope::User),
        Detection {
            project: Some(false),
            ..
        } => Some(Scope::Project),
        _ => None,
    }
}

fn user_command(name: &str) -> String {
    format!("hookah setup {name} --scope user")
}

fn agent(detection: &Detection) -> Value {
    let harness = detection.target.name();
    let (status, command) = match needed_scope(detection) {
        None => ("ok", None),
        Some(Scope::Project) => ("missing", None),
        Some(Scope::User) => ("user", Some(user_command(harness))),
    };
    json!({"harness": harness, "status": status, "user_command": command})
}

fn setup_project(target: Target, env: &Env, exe: &Path) -> Result<(), String> {
    let plan = hookah_setup::plan(
        target,
        Scope::Project,
        env,
        Program::Executable(&exe.to_string_lossy()),
    )
    .map_err(|error| error.to_string())?;
    for path in [
        plan.path.clone(),
        plan.path.with_file_name(format!(
            "{}.hookah.tmp",
            plan.path.file_name().unwrap_or_default().to_string_lossy()
        )),
        hookah_setup::io::backup_path(&plan.path),
    ] {
        if !project_path(&env.cwd, &path) {
            return Err(format!("{} must stay inside the worktree", path.display()));
        }
    }
    hookah_setup::commit(&plan).map_err(|error| error.to_string())?;
    Ok(())
}

fn project_path(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        && path
            .ancestors()
            .take_while(|ancestor| *ancestor != root)
            .all(|ancestor| {
                !std::fs::symlink_metadata(ancestor).is_ok_and(|metadata| metadata.is_symlink())
            })
}

#[cfg(test)]
#[path = "../../tests/ui/api.rs"]
mod tests;
