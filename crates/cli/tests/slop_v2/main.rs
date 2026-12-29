//! End-to-end regression suite for Evidence Vector v2 security, coherence, role, and wire
//! invariants exercised through the real `hookah` binary.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod branch;
mod round2;

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use hookah_adapters::store::baseline::FileBaselineStore;
use hookah_application::ports::BaselineStore;
use serde_json::{Value, json};

pub(crate) struct NodeProject {
    pub(crate) root: PathBuf,
    pub(crate) cache: PathBuf,
}

impl NodeProject {
    pub(crate) fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = format!(
            "slop-v2-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(id);
        let root = base.join("project");
        let cache = base.join("cache");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&cache).unwrap();
        fs::write(root.join("package.json"), "{}\n").unwrap();
        fs::write(root.join(".hookah.toml"), "[slop]\nmode = \"block\"\n").unwrap();
        let project = Self { root, cache };
        project.git(&["init", "-q"]);
        project.git(&["add", "-A"]);
        project.git(&["commit", "-q", "-m", "init"]);
        project
    }

    pub(crate) fn write(&self, rel: &str, content: &str) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    pub(crate) fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }

    pub(crate) fn run(&self, args: &[&str], stdin: &str, foreground: bool) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
        cmd.current_dir(&self.root)
            .args(args)
            .env("HOOKAH_CACHE_DIR", &self.cache)
            .env("HOOKAH_CONFIG", self.cache.join("no-user-config.toml"))
            .env(
                "HOOKAH_BASELINE_FOREGROUND",
                if foreground { "1" } else { "" },
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn hookah");
        if !stdin.is_empty() {
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(stdin.as_bytes())
                .unwrap();
        }
        child.wait_with_output().expect("wait hookah")
    }

    pub(crate) fn spawn_hook(&self, payload: &str, foreground: bool) -> std::process::Child {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
        cmd.current_dir(&self.root)
            .args(["hook", "claude"])
            .env("HOOKAH_CACHE_DIR", &self.cache)
            .env("HOOKAH_CONFIG", self.cache.join("no-user-config.toml"))
            .env(
                "HOOKAH_BASELINE_FOREGROUND",
                if foreground { "1" } else { "" },
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn hookah");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        child
    }

    pub(crate) fn start_session_with_source(&self, session: &str, source: &str) -> Output {
        let payload = json!({
            "cwd": self.root,
            "session_id": session,
            "hook_event_name": "SessionStart",
            "source": source
        });
        self.run(&["hook", "claude"], &payload.to_string(), true)
    }

    pub(crate) fn start_session(&self, session: &str) -> Output {
        self.start_session_with_source(session, "startup")
    }

    pub(crate) fn gate(&self, session: &str) -> Output {
        self.run(
            &[
                "slop",
                "--json",
                "--fail-on-regression",
                "--session",
                session,
            ],
            "",
            true,
        )
    }

    pub(crate) fn baseline_dir(&self) -> PathBuf {
        fs::read_dir(&self.cache)
            .unwrap()
            .flatten()
            .map(|entry| entry.path().join("baselines"))
            .find(|dir| dir.is_dir())
            .expect("baselines dir")
    }

    pub(crate) fn record_path(&self, session: &str) -> PathBuf {
        self.baseline_dir()
            .join(FileBaselineStore::record_file_name(session))
    }

    pub(crate) fn lock_path(&self, session: &str) -> PathBuf {
        self.baseline_dir()
            .join(FileBaselineStore::lock_file_name(session))
    }
}

pub(crate) fn js_cc(name: &str, cc: usize) -> String {
    let branches = "  if (x) return 1;\n".repeat(cc.saturating_sub(1));
    format!("export function {name}(x) {{\n{branches}  return 0;\n}}\n")
}

pub(crate) fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

pub(crate) fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub(crate) fn json_out(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).expect("valid json stdout")
}

fn require_ok(out: &Output, label: &str) {
    assert!(out.status.success(), "{label}: {}", stderr(out));
}

fn claim_generation(store: &FileBaselineStore, root: &Path, session: &str) -> String {
    let claimed = store.begin(root, session).unwrap();
    assert!(claimed, "expected claim for {session}");
    store.claim(root, session).unwrap().unwrap().generation
}

fn publish_generation(project: &NodeProject, root: &Path, session: &str, generation: &str) {
    let out = project.run(
        &[
            "baseline",
            "--root",
            root.to_str().unwrap(),
            "--session",
            session,
            "--generation",
            generation,
        ],
        "",
        true,
    );
    require_ok(&out, session);
}

fn setup_b01_project() -> NodeProject {
    let project = NodeProject::new("b01");
    project.write("peer.js", &js_cc("peer", 1));
    project.write("src.js", &js_cc("calc", 20));
    let src_path = project.root.join("src.js");
    let original_mtime = fs::metadata(&src_path).unwrap().modified().unwrap();

    require_ok(&project.start_session("seed"), "seed");
    let store = FileBaselineStore::in_dir(project.baseline_dir());
    let root = hookah_harness::protocol::canonical_dir(&project.root);

    let g1 = claim_generation(&store, &root, "before-edit");
    let g2 = claim_generation(&store, &root, "newer-mtime");
    let g3 = claim_generation(&store, &root, "restored-mtime");

    publish_generation(&project, &root, "before-edit", &g1);
    project.write("src.js", &js_cc("calc", 1));
    publish_generation(&project, &root, "newer-mtime", &g2);
    File::options()
        .write(true)
        .open(&src_path)
        .unwrap()
        .set_modified(original_mtime)
        .unwrap();
    publish_generation(&project, &root, "restored-mtime", &g3);
    project.write("src.js", &js_cc("calc", 14));
    project
}

// --- B01: Claim-bound pre-edit manifest defeats restored-mtime post-edit publication ---

#[test]
fn b01_delayed_baseline_with_restored_mtime_abstains_instead_of_false_blocking() {
    let project = setup_b01_project();

    let res_before = project.gate("before-edit");
    let res_newer = project.gate("newer-mtime");
    let res_restored = project.gate("restored-mtime");
    let res_absent = project.gate("never-started");

    assert_eq!(res_before.status.code(), Some(0), "{}", stderr(&res_before));
    assert_eq!(res_newer.status.code(), Some(0), "{}", stderr(&res_newer));
    assert!(
        stderr(&res_newer).contains("Partial"),
        "{}",
        stderr(&res_newer)
    );
    assert_eq!(
        res_restored.status.code(),
        Some(0),
        "restored-mtime must NOT false-block: {}",
        stderr(&res_restored)
    );
    assert!(
        stderr(&res_restored).contains("Partial"),
        "{}",
        stderr(&res_restored)
    );
    assert_eq!(res_absent.status.code(), Some(0), "{}", stderr(&res_absent));
    assert!(
        stderr(&res_absent).contains("Absent"),
        "{}",
        stderr(&res_absent)
    );
}

// --- B02: Namespace separation and session/root ownership ---

#[test]
fn b02_hashed_session_cannot_bleed_into_literal_id_or_another_root() {
    let project = NodeProject::new("b02-a");
    project.write("src.js", &js_cc("calc", 1));
    require_ok(&project.start_session("task/project"), "start");
    let record_name = FileBaselineStore::record_file_name("task/project");
    let stem = record_name.strip_suffix(".json").unwrap();
    project.write("src.js", &js_cc("calc", 14));

    let other = NodeProject::new("b02-b");
    other.write("src.js", &js_cc("calc", 14));
    require_ok(&other.start_session("seed"), "seed other");
    fs::copy(
        project.record_path("task/project"),
        other.baseline_dir().join(&record_name),
    )
    .unwrap();

    let literal_gate = project.gate(stem);
    let own_gate = project.gate("task/project");
    let cross_root_gate = other.gate("task/project");

    assert!(stem.starts_with("sha-"), "{stem}");
    assert_eq!(
        literal_gate.status.code(),
        Some(0),
        "{}",
        stderr(&literal_gate)
    );
    assert!(
        stderr(&literal_gate).contains("Absent"),
        "{}",
        stderr(&literal_gate)
    );
    assert_eq!(own_gate.status.code(), Some(1), "{}", stderr(&own_gate));
    assert_eq!(
        cross_root_gate.status.code(),
        Some(0),
        "{}",
        stderr(&cross_root_gate)
    );
    assert!(
        stderr(&cross_root_gate).contains("Absent"),
        "{}",
        stderr(&cross_root_gate)
    );
}

// --- B03: Internally inconsistent Ready v2 snapshot abstains as Schema ---

#[test]
fn b03_inconsistent_ready_snapshot_with_incomplete_and_measured_same_file_abstains() {
    let project = NodeProject::new("b03");
    project.write("source.js", &js_cc("calc", 1));
    require_ok(&project.start_session("s1"), "start");
    let record_path = project.record_path("s1");
    let mut record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record["slop"]["incomplete_files"] = json!(["source.js"]);
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    project.write("source.js", &js_cc("calc", 14));

    let gate = project.gate("s1");

    assert_eq!(gate.status.code(), Some(0), "{}", stderr(&gate));
    assert!(stderr(&gate).contains("Schema"), "{}", stderr(&gate));
}

// --- B04: Unified test-role classifier across Edit, Stop, Baseline, and --changed ---

fn setup_b04_project(tag: &str) -> NodeProject {
    let project = NodeProject::new(tag);
    project.write("test/helper.js", &js_cc("helper", 1));
    project.write("src/foo.test.util.js", &js_cc("util", 1));
    project.write("src/app.js", &js_cc("app", 1));
    project.git(&["add", "-A"]);
    project.git(&["commit", "-q", "-m", "baseline files"]);
    require_ok(&project.start_session("roles"), "start");
    project
}

fn claude_stop_output(project: &NodeProject, session: &str) -> Output {
    project.run(
        &["hook", "claude"],
        &json!({
            "cwd": project.root,
            "session_id": session,
            "hook_event_name": "Stop",
            "stop_hook_active": false
        })
        .to_string(),
        true,
    )
}

fn changed_regression_output(project: &NodeProject, session: &str) -> Output {
    project.run(
        &[
            "slop",
            "--changed",
            "--json",
            "--fail-on-regression",
            "--session",
            session,
        ],
        "",
        true,
    )
}

#[test]
fn b04_node_test_dir_and_middle_test_segments_agree_across_edit_stop_and_changed() {
    let project = setup_b04_project("b04-tests");
    project.write("test/helper.js", &js_cc("helper", 14));
    project.write("src/foo.test.util.js", &js_cc("util", 14));

    let edit_helper = project.run(
        &["hook", "claude"],
        &json!({
            "cwd": project.root,
            "session_id": "roles",
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_input": { "file_path": project.root.join("test/helper.js") }
        })
        .to_string(),
        true,
    );
    let stop_tests_only = claude_stop_output(&project, "roles");
    let changed_tests_only = changed_regression_output(&project, "roles");
    let changed_doc = json_out(&changed_tests_only);

    assert_eq!(
        edit_helper.status.code(),
        Some(0),
        "{}",
        stderr(&edit_helper)
    );
    assert_eq!(
        stop_tests_only.status.code(),
        Some(0),
        "{}",
        stderr(&stop_tests_only)
    );
    assert_eq!(changed_tests_only.status.code(), Some(0));
    assert_eq!(changed_doc["summary"]["structural_excess"], 0);
    assert_eq!(changed_doc["summary"]["production"]["files"], 0);
    assert_eq!(changed_doc["summary"]["test"]["measured_files"], 2);
    assert!(
        changed_doc["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["is_test"] == true),
        "{changed_doc}"
    );
}

#[test]
fn b04_production_source_regression_blocks_stop_and_changed_alongside_test_files() {
    let project = setup_b04_project("b04-source");
    project.write("src/app.js", &js_cc("app", 14));

    let stop_with_source = claude_stop_output(&project, "roles");
    let changed_with_source = changed_regression_output(&project, "roles");

    assert_eq!(stop_with_source.status.code(), Some(2));
    assert_eq!(changed_with_source.status.code(), Some(1));
}

// --- B05: JS object property named `catch` does not trigger false structural block ---

#[test]
fn b05_js_property_named_catch_does_not_trigger_structural_block() {
    let project = NodeProject::new("b05");
    let branches = "  if (x) return 1;\n".repeat(9);
    let before =
        format!("export function inspect(x) {{\n{branches}  return {{ value: 42 }};\n}}\n");
    let after = before.replace("value: 42", "catch: 42");
    project.write("inspect.js", &before);
    require_ok(&project.start_session("catch-key"), "start");
    project.write("inspect.js", &after);

    let gate = project.gate("catch-key");
    let doc = json_out(&gate);

    assert_eq!(gate.status.code(), Some(0), "{}", stderr(&gate));
    assert_eq!(doc["files"][0]["max_cc"], 10);
    assert_eq!(doc["files"][0]["decision_load"], 9);
    assert_eq!(doc["families"][2]["extensive"]["handlers"], 0);
}

// --- B09: Outer version mutant kills across CLI gate ---

#[test]
fn b09_outer_version_variants_fail_open_as_schema_while_intact_v2_blocks() {
    let project = NodeProject::new("b09");
    project.write("src.js", &js_cc("calc", 1));
    require_ok(&project.start_session("intact"), "start");
    let intact_bytes = fs::read(project.record_path("intact")).unwrap();
    let template: Value = serde_json::from_slice(&intact_bytes).unwrap();

    let write_variant = |session: &str, mut doc: Value| {
        doc["owner"]["session"] = json!(session);
        fs::write(
            project.record_path(session),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();
    };

    let mut v1 = template.clone();
    v1["v"] = json!(1);
    write_variant("outer-v1", v1);

    let mut v3 = template.clone();
    v3["v"] = json!(3);
    write_variant("outer-v3", v3);

    let mut missing_v = template.clone();
    missing_v.as_object_mut().unwrap().remove("v");
    write_variant("outer-missing", missing_v);

    let mut bad_v = template.clone();
    bad_v["v"] = json!("2");
    write_variant("outer-str", bad_v);

    let mut bad_inner = template.clone();
    bad_inner["slop"]["schema_version"] = json!("9.9.9");
    write_variant("inner-bad", bad_inner);

    let mut counts_only = template;
    counts_only.as_object_mut().unwrap().remove("slop");
    write_variant("counts-only", counts_only);

    project.write("src.js", &js_cc("calc", 14));

    let intact_out = project.gate("intact");
    let v1_out = project.gate("outer-v1");
    let v3_out = project.gate("outer-v3");
    let missing_out = project.gate("outer-missing");
    let bad_v_out = project.gate("outer-str");
    let bad_inner_out = project.gate("inner-bad");
    let counts_out = project.gate("counts-only");

    assert_eq!(intact_out.status.code(), Some(1), "{}", stderr(&intact_out));
    assert_eq!(v1_out.status.code(), Some(0), "{}", stderr(&v1_out));
    assert!(stderr(&v1_out).contains("Schema"), "{}", stderr(&v1_out));
    assert_eq!(v3_out.status.code(), Some(0), "{}", stderr(&v3_out));
    assert!(stderr(&v3_out).contains("Schema"), "{}", stderr(&v3_out));
    assert_eq!(
        missing_out.status.code(),
        Some(0),
        "{}",
        stderr(&missing_out)
    );
    assert!(
        stderr(&missing_out).contains("Schema"),
        "{}",
        stderr(&missing_out)
    );
    assert_eq!(bad_v_out.status.code(), Some(0), "{}", stderr(&bad_v_out));
    assert!(
        stderr(&bad_v_out).contains("Schema"),
        "{}",
        stderr(&bad_v_out)
    );
    assert_eq!(
        bad_inner_out.status.code(),
        Some(0),
        "{}",
        stderr(&bad_inner_out)
    );
    assert!(
        stderr(&bad_inner_out).contains("Schema"),
        "{}",
        stderr(&bad_inner_out)
    );
    assert_eq!(counts_out.status.code(), Some(0), "{}", stderr(&counts_out));
    assert!(
        stderr(&counts_out).contains("Absent"),
        "{}",
        stderr(&counts_out)
    );
}

// --- M01: Independent-process per-session flock contention degrades visibly ---

#[test]
fn m01_per_session_flock_contention_degrades_busy_session_without_blocking_other_session() {
    let project = NodeProject::new("m01");
    project.write("src.js", &js_cc("calc", 1));
    require_ok(&project.start_session("seed"), "seed");

    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(project.lock_path("busy"))
        .unwrap();
    held.try_lock().unwrap();

    let busy_start = project.start_session("busy");
    let other_start = project.start_session("other");
    drop(held);

    assert_eq!(busy_start.status.code(), Some(0));
    assert!(
        stderr(&busy_start).contains("baseline lock is busy")
            || stdout(&busy_start).contains("baseline lock is busy"),
        "stdout={} stderr={}",
        stdout(&busy_start),
        stderr(&busy_start)
    );
    assert_eq!(
        other_start.status.code(),
        Some(0),
        "{}",
        stderr(&other_start)
    );
    assert!(project.record_path("other").is_file());
}

// --- M04, M05, M06: Full public Evidence Vector v2 wire, role separation, zero debt score ---

#[test]
fn m04_single_path_vs_project_peer_universe_is_explicit_on_wire() {
    let project = NodeProject::new("m04-universe");
    project.write(
        ".hookah.toml",
        "[slop]\nmode = \"warn\"\n[slop.thresholds]\nmin_clone_tokens = 3\nmin_clone_lines = 1\n",
    );
    let body = "export function x() { return 5; }\n";
    project.write("a.ts", body);
    project.write("b.ts", body);

    let local_out = project.run(&["slop", "a.ts", "--json"], "", true);
    let projected_out = project.run(&["slop", "a.ts", "a.ts", "--json"], "", true);
    let local = json_out(&local_out);
    let projected = json_out(&projected_out);

    assert_eq!(local["selection"]["mode"], "path");
    assert_eq!(local["selection"]["peer_universe"], "local");
    assert_eq!(local["selection"]["selected_paths"], json!(["a.ts"]));
    assert_eq!(local["families"][1]["extensive"]["duplicated_tokens"], 0);

    assert_eq!(projected["selection"]["mode"], "path");
    assert_eq!(projected["selection"]["peer_universe"], "project");
    assert_eq!(projected["selection"]["selected_paths"], json!(["a.ts"]));
    assert!(
        projected["families"][1]["extensive"]["duplicated_tokens"]
            .as_u64()
            .unwrap()
            > 0
    );
}

#[test]
fn m04_test_bucket_truncation_is_explicit_in_public_buckets() {
    let project = NodeProject::new("m04-test-bucket");
    project.write(
        ".hookah.toml",
        "[slop]\nmode = \"warn\"\n[slop.thresholds]\nmax_tokens_budget = 2\n",
    );
    project.write("a.test.ts", "function f() { return 5; }\n");

    let out = project.run(&["slop", "--json"], "", true);
    let doc = json_out(&out);
    let buckets = doc["buckets"].as_array().unwrap();

    assert_eq!(doc["partial"], true);
    assert_eq!(buckets.len(), 1);
    assert_eq!(buckets[0]["role"], "test");
    assert_eq!(buckets[0]["language"], "node");
    assert_eq!(buckets[0]["status"], "truncated");
    assert_eq!(buckets[0]["clone_search_truncated"], true);
    assert_eq!(
        buckets[0]["truncation_reason"],
        "Clone token budget exhausted"
    );
    assert_eq!(buckets[0]["peers"], json!(["a.test.ts"]));
}

#[test]
fn m04_m06_rethrow_handler_exposes_review_site_evidence_and_no_unitless_debt() {
    let project = NodeProject::new("m04-review");
    project.write(
        "src.ts",
        "export function run() {\n  try { go(); } catch (e) { throw e; }\n}\n",
    );

    let json_res = project.run(&["slop", "--json"], "", true);
    let text_res = project.run(&["slop"], "", true);
    let doc = json_out(&json_res);
    let text = stdout(&text_res);

    let handlers = doc["families"][2]["context"]["sites"]["handlers"]
        .as_array()
        .unwrap();
    assert_eq!(doc["families"][2]["extensive"]["handlers"], 1);
    assert_eq!(handlers.len(), 1);
    assert_eq!(handlers[0]["path"], "src.ts");
    assert_eq!(handlers[0]["line"], 2);
    assert_eq!(handlers[0]["breadth"], "broad");
    assert_eq!(handlers[0]["body_shape"], "rethrow");
    assert!(doc["families"][0]["context"]["metrics"]["nesting"].is_object());
    assert!(doc["families"][0]["context"]["metrics"]["arity"].is_object());
    assert!(doc["families"][0]["context"]["metrics"]["function_sloc"].is_object());
    assert!(doc["families"][0]["context"]["metrics"]["file_sloc"].is_object());
    assert!(doc["families"][0]["context"]["decision_histogram"].is_array());
    assert!(!text.contains("debt"), "{text}");
}

#[test]
fn m05_test_only_findings_carry_separate_role_counts_and_total_findings() {
    let project = NodeProject::new("m05-test-only");
    project.write("a.test.ts", &js_cc("heavyTest", 13));

    let out = project.run(&["slop", "--json"], "", true);
    let doc = json_out(&out);
    let summary = &doc["summary"];

    assert_eq!(summary["production"]["files"], 0);
    assert_eq!(summary["production"]["measured_files"], 0);
    assert_eq!(summary["production"]["findings_count"], 0);
    assert_eq!(summary["test"]["files"], 1);
    assert_eq!(summary["test"]["measured_files"], 1);
    assert_eq!(summary["test"]["findings_count"], 1);
    assert_eq!(summary["test"]["structural_excess"], 3);
    assert_eq!(summary["total_findings"], 1);
    assert_eq!(doc["total_findings"], 1);
    assert_eq!(doc["findings"].as_array().unwrap().len(), 1);
}
