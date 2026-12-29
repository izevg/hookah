//! Round 2 regression tests covering R2-B1, R2-B2, R2-M1, R2-M2, R2-M4, and R2-M5.

use std::fs::{self, File, OpenOptions};
#[cfg(unix)]
use std::io::Write;
use std::path::Path;
use std::process::Output;
#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(unix)]
use std::time::SystemTime;
use std::time::{Duration, Instant};

#[cfg(unix)]
use hookah_adapters::store::baseline::FileBaselineStore;
use serde_json::{Value, json};

use super::{NodeProject, js_cc, json_out, stderr};

fn require_ok(out: &Output, label: &str) {
    assert!(out.status.success(), "{label}: {}", stderr(out));
}

fn wait_for_file(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !path.exists() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

fn wait_for_lock_busy(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(file) = OpenOptions::new().write(true).open(path)
            && file.try_lock().is_err()
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn acquire_lock_with_timeout(path: &Path, timeout: Duration) -> File {
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .unwrap();
    let deadline = Instant::now() + timeout;
    while held.try_lock().is_err() {
        assert!(Instant::now() < deadline, "timed out acquiring lock");
        std::thread::sleep(Duration::from_millis(1));
    }
    held
}

struct CaptureRaceOutcomes {
    active_14: Output,
    control_14: Output,
    control_21: Output,
}

fn session_start_payload(root: &Path, session: &str) -> String {
    json!({
        "cwd": root,
        "session_id": session,
        "hook_event_name": "SessionStart",
        "source": "startup"
    })
    .to_string()
}

fn gate_capture_outcomes(project: &NodeProject, target: &str) -> CaptureRaceOutcomes {
    project.write(target, &js_cc("calc", 14));
    let active_14 = project.gate("active");
    let control_14 = project.gate("control");
    project.write(target, &js_cc("calc", 21));
    let control_21 = project.gate("control");
    CaptureRaceOutcomes {
        active_14,
        control_14,
        control_21,
    }
}

fn large_padding_peer() -> String {
    format!(
        "/* {} */\n{}",
        "a".repeat(6 * 1024 * 1024),
        js_cc("peer", 1)
    )
}

fn run_capture_race_scenario(tag: &str, restore_mtime: bool) -> CaptureRaceOutcomes {
    let project = NodeProject::new(tag);
    // Large first peer slows capture so the concurrent edit lands inside the capture window.
    project.write("a_large.js", &large_padding_peer());
    project.write("z_target.js", &js_cc("calc", 20));
    let target_path = project.root.join("z_target.js");
    let orig_mtime = fs::metadata(&target_path).unwrap().modified().unwrap();

    require_ok(&project.start_session("control"), "control");

    let payload = session_start_payload(&project.root, "active");
    let lock_path = project.lock_path("active");
    let child = project.spawn_hook(&payload, true);
    assert!(
        wait_for_lock_busy(&lock_path, Duration::from_secs(5)),
        "active session lock was never observed busy during capture"
    );
    std::thread::sleep(Duration::from_millis(15));
    project.write("z_target.js", &js_cc("calc", 1));
    if restore_mtime {
        File::options()
            .write(true)
            .open(&target_path)
            .unwrap()
            .set_modified(orig_mtime)
            .unwrap();
    }
    require_ok(&child.wait_with_output().unwrap(), "active hook");
    gate_capture_outcomes(&project, "z_target.js")
}

fn run_dir_swap_capture_race_scenario() -> CaptureRaceOutcomes {
    let project = NodeProject::new("r3-b1-dir-swap");
    project.write("pad.js", &large_padding_peer());
    project.write("src/calc.js", &js_cc("calc", 20));
    project.write(".staged/calc.js", &js_cc("calc", 1));

    require_ok(&project.start_session("control"), "control");

    let payload = session_start_payload(&project.root, "active");
    let lock_path = project.lock_path("active");
    let record_path = project.record_path("active");
    let child = project.spawn_hook(&payload, true);
    assert!(
        wait_for_lock_busy(&lock_path, Duration::from_secs(5)),
        "active session lock was never observed busy during capture"
    );
    assert!(
        !record_path.exists(),
        "record appeared before directory swap"
    );
    fs::rename(project.root.join("src"), project.root.join(".old")).unwrap();
    fs::rename(project.root.join(".staged"), project.root.join("src")).unwrap();
    require_ok(&child.wait_with_output().unwrap(), "active hook");
    gate_capture_outcomes(&project, "src/calc.js")
}

fn run_lock_wait_edit_scenario() -> (Output, CaptureRaceOutcomes) {
    let project = NodeProject::new("r3-b1-lock-wait");
    project.write("src/calc.js", &js_cc("calc", 20));
    require_ok(&project.start_session("control"), "control");

    let lock_path = project.lock_path("active");
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    held.try_lock().unwrap();

    let payload = session_start_payload(&project.root, "active");
    let mut child = project.spawn_hook(&payload, true);
    std::thread::sleep(Duration::from_millis(65));
    assert!(
        child.try_wait().unwrap().is_none(),
        "hook exited before lock was released"
    );
    project.write("src/calc.js", &js_cc("calc", 1));
    drop(held);

    let hook_out = child.wait_with_output().unwrap();
    require_ok(&hook_out, "active hook");
    assert!(
        project.record_path("active").is_file(),
        "active baseline record was not published after lock release"
    );
    (hook_out, gate_capture_outcomes(&project, "src/calc.js"))
}

#[cfg(unix)]
fn spawn_nested_hookah(
    cwd: &Path,
    cache: &Path,
    args: &[&str],
    stdin: &str,
) -> std::process::Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
    cmd.current_dir(cwd)
        .args(args)
        .env("HOOKAH_CACHE_DIR", cache)
        .env("HOOKAH_CONFIG", cache.join("no-user-config.toml"))
        .env("HOOKAH_BASELINE_FOREGROUND", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn hookah");
    if !stdin.is_empty() {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
    }
    child
}

#[cfg(unix)]
fn run_nested_hookah(cwd: &Path, cache: &Path, args: &[&str], stdin: &str) -> Output {
    spawn_nested_hookah(cwd, cache, args, stdin)
        .wait_with_output()
        .expect("wait hookah")
}

#[cfg(unix)]
fn setup_nested_parent_swap_repo() -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "slop-v2-r4-b1-parent-swap-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&base);
    let repo = base.join("repo");
    let cache = base.join("cache");
    let current = repo.join("apps/current/backend");
    let staged = repo.join("apps/.staged/backend");
    fs::create_dir_all(current.join("src")).unwrap();
    fs::create_dir_all(staged.join("src")).unwrap();
    fs::create_dir_all(&cache).unwrap();
    for (dir, cc) in [(&current, 20usize), (&staged, 1usize)] {
        fs::write(dir.join("package.json"), "{}\n").unwrap();
        fs::write(dir.join(".hookah.toml"), "[slop]\nmode = \"block\"\n").unwrap();
        fs::write(dir.join("src/calc.js"), js_cc("calc", cc)).unwrap();
    }
    let git_init = Command::new("git")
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
        .arg(&repo)
        .args(["init", "-q"])
        .status()
        .expect("git init");
    assert!(git_init.success());
    std::thread::sleep(Duration::from_millis(20));
    (base, repo, cache)
}

#[cfg(unix)]
fn gate_nested_outcomes(current: &Path, cache: &Path) -> CaptureRaceOutcomes {
    let gate = |session: &str| {
        run_nested_hookah(
            current,
            cache,
            &[
                "slop",
                "--json",
                "--fail-on-regression",
                "--session",
                session,
            ],
            "",
        )
    };
    fs::write(current.join("src/calc.js"), js_cc("calc", 14)).unwrap();
    let active_14 = gate("active");
    let control_14 = gate("control");
    fs::write(current.join("src/calc.js"), js_cc("calc", 21)).unwrap();
    let control_21 = gate("control");
    CaptureRaceOutcomes {
        active_14,
        control_14,
        control_21,
    }
}

#[cfg(unix)]
fn run_parent_dir_swap_lock_wait_scenario() -> (Output, CaptureRaceOutcomes) {
    let (base, repo, cache) = setup_nested_parent_swap_repo();
    let current = repo.join("apps/current/backend");
    let control_payload = session_start_payload(&current, "control");
    require_ok(
        &run_nested_hookah(&current, &cache, &["hook", "claude"], &control_payload),
        "control",
    );
    let baselines_dir = fs::read_dir(&cache)
        .unwrap()
        .flatten()
        .map(|entry| entry.path().join("baselines"))
        .find(|dir| dir.is_dir())
        .expect("baselines dir");
    let lock_path = baselines_dir.join(FileBaselineStore::lock_file_name("active"));
    let record_path = baselines_dir.join(FileBaselineStore::record_file_name("active"));
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    held.try_lock().unwrap();

    let active_payload = session_start_payload(&current, "active");
    let mut child = spawn_nested_hookah(&current, &cache, &["hook", "claude"], &active_payload);
    std::thread::sleep(Duration::from_millis(65));
    assert!(
        child.try_wait().unwrap().is_none(),
        "hook exited before lock was released"
    );
    assert!(
        !record_path.exists(),
        "active record appeared before parent directory swap"
    );
    fs::rename(repo.join("apps/current"), repo.join("apps/.old")).unwrap();
    fs::rename(repo.join("apps/.staged"), repo.join("apps/current")).unwrap();
    drop(held);

    let hook_out = child.wait_with_output().unwrap();
    require_ok(&hook_out, "active hook");
    assert!(
        record_path.is_file(),
        "active baseline record was not published after lock release"
    );
    let outcomes = gate_nested_outcomes(&current, &cache);
    let _ = fs::remove_dir_all(&base);
    (hook_out, outcomes)
}

fn setup_case_distinct_project() -> NodeProject {
    let project = NodeProject::new("r2-b2-case");
    project.write("src.js", &js_cc("calc", 20));
    require_ok(&project.start_session("Case"), "Case startup");
    require_ok(&project.start_session("control"), "control startup");

    project.write("src.js", &js_cc("calc", 1));
    require_ok(&project.start_session("case"), "case startup");
    require_ok(
        &project.start_session_with_source("Case", "resume"),
        "Case resume",
    );

    project.write("src.js", &js_cc("calc", 14));
    project
}

fn setup_generation_provenance_project() -> NodeProject {
    let project = NodeProject::new("r2-b2-gen");
    project.write("src.js", &js_cc("calc", 1));
    require_ok(&project.start_session("intact"), "intact");
    let intact_doc: Value =
        serde_json::from_slice(&fs::read(project.record_path("intact")).unwrap()).unwrap();

    let mut missing = intact_doc.clone();
    missing["owner"]
        .as_object_mut()
        .unwrap()
        .remove("generation");
    missing["owner"]["session"] = json!("missing-gen");
    fs::write(
        project.record_path("missing-gen"),
        serde_json::to_vec(&missing).unwrap(),
    )
    .unwrap();

    let mut empty = intact_doc;
    empty["owner"]["generation"] = json!("");
    empty["owner"]["session"] = json!("empty-gen");
    fs::write(
        project.record_path("empty-gen"),
        serde_json::to_vec(&empty).unwrap(),
    )
    .unwrap();

    project.write("src.js", &js_cc("calc", 14));
    project
}

fn run_foreground_contention_scenario() -> (Output, Output, Output, Output) {
    let project = NodeProject::new("r2-m2-contention");
    let slow_js = format!("/* {} */\n{}", "x".repeat(500_000), js_cc("calc", 1));
    project.write("slow.js", &slow_js);
    require_ok(&project.start_session("seed"), "seed");

    let payload = json!({
        "cwd": project.root,
        "session_id": "contended",
        "hook_event_name": "SessionStart",
        "source": "startup"
    })
    .to_string();
    let record_path = project.record_path("contended");
    let lock_path = project.lock_path("contended");
    let child = project.spawn_hook(&payload, true);
    assert!(
        wait_for_file(&record_path, Duration::from_secs(5)),
        "InProgress record never appeared"
    );
    let held = acquire_lock_with_timeout(&lock_path, Duration::from_secs(5));
    let hook_out = child.wait_with_output().unwrap();
    drop(held);

    let gate_after_busy = project.gate("contended");
    let retry_start = project.start_session("contended");
    project.write("slow.js", &js_cc("calc", 14));
    let gate_after_retry = project.gate("contended");
    (hook_out, gate_after_busy, retry_start, gate_after_retry)
}

// --- R2-B1: Edit during manifest capture abstains (normal mtime & utime-restored mtime) ---

fn assert_race_abstained_and_control_stored_cc20(outcomes: &CaptureRaceOutcomes) {
    assert_eq!(
        outcomes.control_14.status.code(),
        Some(0),
        "{}",
        stderr(&outcomes.control_14)
    );
    assert_eq!(
        outcomes.control_21.status.code(),
        Some(1),
        "control must prove it stored CC 20 by rejecting CC 21: {}",
        stderr(&outcomes.control_21)
    );
    assert_eq!(
        outcomes.active_14.status.code(),
        Some(0),
        "{}",
        stderr(&outcomes.active_14)
    );
    assert!(
        stderr(&outcomes.active_14).contains("Partial"),
        "{}",
        stderr(&outcomes.active_14)
    );
}

#[test]
fn r2_b1_edit_during_capture_normal_mtime_abstains_instead_of_false_blocking() {
    let outcomes = run_capture_race_scenario("r2-b1-normal", false);

    assert_race_abstained_and_control_stored_cc20(&outcomes);
}

#[cfg(unix)]
#[test]
fn r2_b1_edit_during_capture_restored_mtime_abstains_via_ctime() {
    let outcomes = run_capture_race_scenario("r2-b1-utime", true);

    assert_race_abstained_and_control_stored_cc20(&outcomes);
}

#[test]
fn r3_b1_directory_swap_during_capture_abstains_instead_of_false_blocking() {
    let outcomes = run_dir_swap_capture_race_scenario();

    assert_race_abstained_and_control_stored_cc20(&outcomes);
}

#[test]
fn r3_b1_edit_during_lock_wait_retry_abstains_instead_of_false_blocking() {
    let (hook_out, outcomes) = run_lock_wait_edit_scenario();

    assert!(!stderr(&hook_out).contains("busy"), "{}", stderr(&hook_out));
    assert_race_abstained_and_control_stored_cc20(&outcomes);
}

#[cfg(unix)]
#[test]
fn r4_b1_parent_directory_swap_during_lock_wait_abstains_instead_of_false_blocking() {
    let (hook_out, outcomes) = run_parent_dir_swap_lock_wait_scenario();

    assert!(!stderr(&hook_out).contains("busy"), "{}", stderr(&hook_out));
    assert_race_abstained_and_control_stored_cc20(&outcomes);
}

// --- R2-B2: Case-distinct session IDs & generation provenance on numeric Ready snapshots ---

#[test]
fn r2_b2_case_distinct_sessions_never_overwrite_each_other_across_startup_and_resume() {
    let project = setup_case_distinct_project();

    let upper_gate = project.gate("Case");
    let control_gate = project.gate("control");
    let lower_gate = project.gate("case");

    assert_eq!(upper_gate.status.code(), Some(0), "{}", stderr(&upper_gate));
    assert_eq!(
        control_gate.status.code(),
        Some(0),
        "{}",
        stderr(&control_gate)
    );
    assert_eq!(lower_gate.status.code(), Some(1), "{}", stderr(&lower_gate));
}

#[test]
fn r2_b2_missing_or_empty_generation_on_numeric_ready_record_abstains_as_schema() {
    let project = setup_generation_provenance_project();

    let intact_gate = project.gate("intact");
    let missing_gate = project.gate("missing-gen");
    let empty_gate = project.gate("empty-gen");

    assert_eq!(
        intact_gate.status.code(),
        Some(1),
        "{}",
        stderr(&intact_gate)
    );
    assert_eq!(
        missing_gate.status.code(),
        Some(0),
        "{}",
        stderr(&missing_gate)
    );
    assert!(
        stderr(&missing_gate).contains("Schema"),
        "{}",
        stderr(&missing_gate)
    );
    assert_eq!(empty_gate.status.code(), Some(0), "{}", stderr(&empty_gate));
    assert!(
        stderr(&empty_gate).contains("Schema"),
        "{}",
        stderr(&empty_gate)
    );
}

// --- R2-M1: Aged held session lock survives pruning with stable inode ---

#[cfg(unix)]
#[test]
fn r2_m1_aged_held_lock_is_not_unlinked_by_unrelated_session_start() {
    use std::os::unix::fs::MetadataExt;

    let project = NodeProject::new("r2-m1-aged-lock");
    project.write("src.js", &js_cc("calc", 1));
    require_ok(&project.start_session("seed"), "seed");
    let lock_path = project.lock_path("aged");
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    held.try_lock().unwrap();
    held.set_modified(SystemTime::now() - Duration::from_secs(8 * 24 * 3600))
        .unwrap();
    let original_ino = fs::metadata(&lock_path).unwrap().ino();

    let first_aged = project.start_session("aged");
    let unrelated = project.start_session("unrelated");
    let second_aged = project.start_session("aged");
    let after_ino = fs::metadata(&lock_path).unwrap().ino();
    drop(held);

    assert_eq!(first_aged.status.code(), Some(0));
    assert!(
        stderr(&first_aged).contains("busy"),
        "{}",
        stderr(&first_aged)
    );
    assert_eq!(unrelated.status.code(), Some(0), "{}", stderr(&unrelated));
    assert_eq!(second_aged.status.code(), Some(0));
    assert!(
        stderr(&second_aged).contains("busy"),
        "{}",
        stderr(&second_aged)
    );
    assert_eq!(after_ino, original_ino);
}

// --- R2-M2: Real foreground hook + lock held through child exit surfaces failure & recovers ---

#[test]
fn r2_m2_foreground_publication_contention_warns_marks_failed_and_recovers_on_retry() {
    let (hook_out, gate_after_busy, retry_start, gate_after_retry) =
        run_foreground_contention_scenario();

    assert_eq!(hook_out.status.code(), Some(0));
    assert!(
        stderr(&hook_out).contains("baseline publication is busy"),
        "expected foreground warning, got stderr={:?}",
        stderr(&hook_out)
    );
    assert_eq!(gate_after_busy.status.code(), Some(0));
    assert!(
        stderr(&gate_after_busy).contains("Failed"),
        "expected Failed instead of InProgress, got stderr={:?}",
        stderr(&gate_after_busy)
    );
    assert_eq!(
        retry_start.status.code(),
        Some(0),
        "{}",
        stderr(&retry_start)
    );
    assert_eq!(
        gate_after_retry.status.code(),
        Some(1),
        "{}",
        stderr(&gate_after_retry)
    );
}

// --- R2-M4: Early peer reservation failure attributes family and isolates projections ---

#[test]
fn r2_m4_early_peer_reservation_failure_marks_production_duplication_family_truncated() {
    let project = NodeProject::new("r2-m4-reserve-fail");
    project.write(
        ".hookah.toml",
        "[slop]\nmode = \"warn\"\n[slop.thresholds]\nmax_match_work_budget = 1\n",
    );
    project.write("a.ts", "export function a() { return 1; }\n");
    project.write("b.ts", "export function b() { return 2; }\n");

    let out = project.run(&["slop", "--json"], "", true);
    let doc = json_out(&out);
    let dup = &doc["families"][1];

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(doc["partial"], true);
    assert_eq!(dup["family"], "duplication");
    assert_eq!(dup["status"], "incomplete");
    assert_eq!(dup["context"]["clone_search_truncated"], true);
    assert_eq!(dup["reasons"], json!(["Clone match work budget exhausted"]));
}

#[test]
fn r2_m4_failed_node_bucket_does_not_taint_rust_only_projection() {
    let project = NodeProject::new("r2-m4-isolation");
    project.write(
        ".hookah.toml",
        "[slop]\nmode = \"warn\"\n[slop.thresholds]\nmax_match_work_budget = 1\n",
    );
    project.write("empty.rs", "");
    project.write("a.ts", "export function a() { return 1; }\n");

    let out = project.run(&["slop", "empty.rs", "empty.rs", "--json"], "", true);
    let doc = json_out(&out);
    let buckets = doc["buckets"].as_array().unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(doc["partial"], false);
    assert_eq!(doc["families"][1]["status"], "complete");
    assert_eq!(
        doc["families"][1]["context"]["clone_search_truncated"],
        false
    );
    assert_eq!(buckets.len(), 1);
    assert_eq!(buckets[0]["language"], "rust");
    assert_eq!(buckets[0]["status"], "complete");
}

// --- R2-M5: Fully disabled rules never count as measured or clean ---

#[test]
fn r2_m5_all_disabled_rules_report_zero_measured_files() {
    let project = NodeProject::new("r2-m5-disabled");
    project.write(
        ".hookah.toml",
        "[slop]\nmode = \"warn\"\n[slop.rules]\ncomplexity = false\nduplication = false\nescapes = false\ncomments = false\nui_a11y = false\n",
    );
    project.write("heavy.ts", &js_cc("heavy", 13));
    project.write("heavy.test.ts", &js_cc("heavyTest", 13));

    let out = project.run(&["slop", "--json"], "", true);
    let doc = json_out(&out);

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(doc["partial"], false);
    assert_eq!(doc["summary"]["production"]["files"], 1);
    assert_eq!(doc["summary"]["production"]["measured_files"], 0);
    assert_eq!(doc["summary"]["measured_production_files"], 0);
    assert_eq!(doc["summary"]["test"]["files"], 1);
    assert_eq!(doc["summary"]["test"]["measured_files"], 0);
    assert_eq!(doc["summary"]["measured_test_files"], 0);
    assert_eq!(doc["families"][0]["status"], "disabled");
    assert_eq!(doc["families"][1]["status"], "disabled");
    assert_eq!(doc["families"][2]["status"], "disabled");
}
