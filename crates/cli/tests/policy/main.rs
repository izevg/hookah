//! Integration tests for verification policy (`[policy]`, `HOOKAH_POLICY_MODE`, `--strict`,
//! `--assist`) and machine-readable JSON v1 evidence reports (`hookah check --json`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

const CLEAN_LIB: &str = "pub fn answer() -> i32 {\n    42\n}\n";
const CARGO_TOML: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n";

struct Fixture {
    root: PathBuf,
    cleanup: bool,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = fs::remove_dir_all(&self.root);
            let _ = fs::remove_dir_all(self.cache());
        }
    }
}

impl Fixture {
    fn unique_dir(base: &Path, name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = base.join(format!(
            "policy-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn new(name: &str, lib: &str) -> Self {
        let root = Self::unique_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), name);
        fs::create_dir_all(root.join("src")).unwrap();
        let fixture = Self {
            root,
            cleanup: false,
        };
        fixture.write("Cargo.toml", CARGO_TOML);
        fixture.write(".gitignore", "target\n");
        fixture.write("src/lib.rs", lib);
        fixture.init_git();
        fixture
    }

    fn nested_strict(name: &str) -> Self {
        let root = Self::unique_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), name);
        fs::create_dir_all(root.join("nested/src")).unwrap();
        let f = Self {
            root,
            cleanup: false,
        };
        f.write(".gitignore", "target\n");
        f.write("nested/Cargo.toml", CARGO_TOML);
        f.write(
            "nested/.hookah.toml",
            "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"mutation\"]\n",
        );
        f.write("nested/src/lib.rs", CLEAN_LIB);
        f.init_git();
        f.write("nested/src/lib.rs", "pub fn answer() -> i32 {\n    43\n}\n");
        f
    }

    fn manifestless(name: &str) -> Self {
        let root = Self::unique_dir(&std::env::temp_dir(), name);
        fs::create_dir_all(&root).unwrap();
        let f = Self {
            root,
            cleanup: true,
        };
        f.write("orphan.rs", CLEAN_LIB);
        f.write("README.md", "# notes\n");
        f
    }

    fn manifestless_staged(name: &str, config: Option<&str>, file: &str, body: &str) -> Self {
        let root = Self::unique_dir(&std::env::temp_dir(), name);
        fs::create_dir_all(&root).unwrap();
        let f = Self {
            root,
            cleanup: true,
        };
        f.write("README.md", "# notes\n");
        if let Some(toml) = config {
            f.write(".hookah.toml", toml);
        }
        f.init_git();
        f.write(file, body);
        f.git(&["add", "-A"]);
        f.git(&["commit", "-q", "-m", "stage change"]);
        f.git(&["reset", "--soft", "HEAD~1"]);
        f
    }

    fn init_git(&self) {
        self.git(&["init", "-q"]);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "init"]);
    }

    fn with_policy(name: &str, policy_toml: &str, edited_lib: &str) -> Self {
        let f = Self::new(name, CLEAN_LIB);
        f.write(".hookah.toml", policy_toml);
        f.write("src/lib.rs", edited_lib);
        f
    }

    fn write(&self, rel: &str, content: &str) {
        fs::write(self.root.join(rel), content).unwrap();
    }

    fn cache(&self) -> PathBuf {
        let mut name = self.root.file_name().unwrap().to_os_string();
        name.push("-cache");
        self.root.with_file_name(name)
    }

    fn git(&self, args: &[&str]) {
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

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
        cmd.args(args)
            .current_dir(&self.root)
            .env("HOOKAH_CACHE_DIR", self.cache())
            .env("HOOKAH_BASELINE_FOREGROUND", "1")
            .env("HOOKAH_CONFIG", self.cache().join("no-user-config.toml"))
            .env_remove("HOOKAH_MODELS")
            .env_remove("HOOKAH_SLOP_MODE")
            .env_remove("HOOKAH_POLICY_MODE")
            .envs(env.iter().copied())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn hookah(&self, args: &[&str]) -> Output {
        self.hookah_with(args, &[])
    }

    fn hookah_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.command(args, env)
            .stdin(Stdio::null())
            .output()
            .expect("run hookah")
    }

    fn hookah_stdin(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self
            .command(args, &[])
            .stdin(Stdio::piped())
            .spawn()
            .expect("spawn hookah");
        // The child may exit before reading everything; ignore a broken pipe.
        let _ = child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin.as_bytes());
        child.wait_with_output().expect("wait")
    }
}

fn stdout_text(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stdout_json(out: &Output) -> Value {
    let text = stdout_text(out);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("invalid JSON: {e}\n{text}"))
}

fn has_check(doc: &Value, kind: &str, status: &str, waived: bool) -> bool {
    doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["kind"] == kind && c["status"] == status && c["waived"] == waived)
}

fn has_finding(doc: &Value, needle: &str) -> bool {
    doc["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line.as_str().is_some_and(|s| s.contains(needle)))
}

fn claude_stop_payload(cwd: &Path) -> String {
    json!({
        "hook_event_name": "Stop",
        "session_id": "s",
        "cwd": cwd,
        "stop_hook_active": false,
    })
    .to_string()
}

fn assert_json_verdict(out: &Output, code: i32, mode: &str, verdict: &str) -> Value {
    let doc = stdout_json(out);
    assert_eq!(out.status.code(), Some(code));
    assert_eq!(doc["mode"], mode);
    assert_eq!(doc["verdict"], verdict);
    doc
}

#[test]
fn check_edit_json_emits_v1_schema_on_clean_file() {
    let f = Fixture::new("edit-pass", CLEAN_LIB);

    let out = f.hookah(&["check", "src/lib.rs", "--json"]);

    assert_eq!(out.status.code(), Some(0));
    let doc = stdout_json(&out);
    assert_eq!(doc["v"], 1);
    assert_eq!(doc["hookah_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(doc["phase"], "edit");
    assert_eq!(doc["mode"], "assist");
    assert_eq!(doc["verdict"], "pass");
    assert_eq!(doc["scope"], json!(["src/lib.rs"]));
    assert_eq!(doc["findings"], json!([]));
    assert_eq!(doc["waivers"], json!([]));
    let checks = doc["checks"].as_array().unwrap();
    assert!(!checks.is_empty());
    assert!(checks.iter().all(|c| c["status"] == "pass"));
    assert!(checks.iter().all(|c| c["duration_ms"].is_u64()));
}

#[test]
fn check_edit_json_reports_fail_and_exits_one_on_compile_error() {
    let f = Fixture::new("edit-fail", CLEAN_LIB);
    f.write("src/lib.rs", "pub fn answer() -> i32 {\n    \"bad\"\n}\n");

    let out = f.hookah(&["check", "src/lib.rs", "--json"]);

    assert_eq!(out.status.code(), Some(1));
    let doc = stdout_json(&out);
    assert_eq!(doc["v"], 1);
    assert_eq!(doc["phase"], "edit");
    assert_eq!(doc["verdict"], "fail");
    assert!(!doc["findings"].as_array().unwrap().is_empty());
    let checks = doc["checks"].as_array().unwrap();
    assert!(
        checks
            .iter()
            .any(|c| c["status"] == "fail" && c["findings_count"].as_u64().unwrap_or(0) > 0)
    );
}

#[test]
fn check_changed_json_strict_fails_on_missing_required_check() {
    let f = Fixture::with_policy(
        "stop-strict",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"mutation\"]\n",
        "pub fn answer() -> i32 {\n    43\n}\n",
    );

    let out = f.hookah(&["check", "--changed", "--json"]);

    let doc = stdout_json(&out);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(doc["v"], 1);
    assert_eq!(doc["phase"], "stop");
    assert_eq!(doc["mode"], "strict");
    assert_eq!(doc["verdict"], "fail");
    assert_eq!(doc["scope"], json!(["src/lib.rs"]));
    assert!(has_check(&doc, "mutation", "skipped", false));
    assert!(has_finding(&doc, "policy/required-check"));
}

#[test]
fn check_changed_json_assist_flag_overrides_strict_config() {
    let f = Fixture::with_policy(
        "stop-assist-override",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"mutation\"]\n",
        "pub fn answer() -> i32 {\n    43\n}\n",
    );

    let out = f.hookah(&["check", "--changed", "--json", "--assist"]);

    let doc = assert_json_verdict(&out, 0, "assist", "pass");
    assert_eq!(doc["findings"], json!([]));
}

#[test]
fn check_changed_strict_honors_waivers_and_records_them_in_json() {
    let f = Fixture::with_policy(
        "stop-waived",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"mutation\"]\n\n[[policy.waivers]]\ncheck = \"mutation\"\nreason = \"covered in integration suite\"\n",
        "pub fn answer() -> i32 {\n    44\n}\n",
    );

    let out = f.hookah(&["check", "--changed", "--json"]);

    let doc = assert_json_verdict(&out, 0, "strict", "pass");
    assert_eq!(
        doc["waivers"],
        json!([{"check": "mutation", "reason": "covered in integration suite"}])
    );
    assert!(has_check(&doc, "mutation", "skipped", true));
}

#[test]
fn check_changed_env_strict_fails_closed_on_budget_skip() {
    let f = Fixture::with_policy(
        "env-strict",
        "[policy]\nmode = \"assist\"\n",
        "pub fn answer() -> i32 {\n    45\n}\n",
    );

    let out = f.hookah_with(
        &["check", "--changed", "--json"],
        &[
            ("HOOKAH_POLICY_MODE", "strict"),
            ("HOOKAH_TEST_BUDGET", "0"),
        ],
    );

    let doc = assert_json_verdict(&out, 1, "strict", "fail");
    assert!(has_check(&doc, "test", "skipped", false));
}

#[test]
fn check_changed_cli_strict_flag_fails_closed_on_budget_skip() {
    let f = Fixture::with_policy(
        "cli-strict-flag",
        "[policy]\nmode = \"assist\"\n",
        "pub fn answer() -> i32 {\n    45\n}\n",
    );

    let out = f.hookah_with(
        &["check", "--changed", "--json", "--strict"],
        &[("HOOKAH_TEST_BUDGET", "0")],
    );

    let doc = assert_json_verdict(&out, 1, "strict", "fail");
    assert!(has_check(&doc, "test", "skipped", false));
}

#[test]
fn config_prints_default_assist_policy() {
    let f = Fixture::new("config-policy-default", CLEAN_LIB);

    let out = f.hookah(&["config"]);

    let text = stdout_text(&out);
    assert_eq!(out.status.code(), Some(0));
    assert!(text.contains("policy: assist\n"), "{text}");
}

#[test]
fn config_prints_configured_strict_policy_with_source() {
    let f = Fixture::new("config-policy-strict", CLEAN_LIB);
    f.write(
        ".hookah.toml",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"test\"]\n\n[[policy.waivers]]\ncheck = \"mutation\"\nreason = \"nightly\"\n",
    );

    let out = f.hookah(&["config"]);

    let text = stdout_text(&out);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        text.contains("policy: strict (required: lint, test; waivers: mutation)  ("),
        "{text}"
    );
    assert!(text.contains(".hookah.toml)"), "{text}");
}

#[test]
fn hook_claude_stop_enforces_strict_policy_from_project_config() {
    let f = Fixture::with_policy(
        "hook-claude-strict",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"mutation\"]\n",
        "pub fn answer() -> i32 {\n    46\n}\n",
    );
    let payload = claude_stop_payload(&f.root);

    let out = f.hookah_stdin(&["hook", "claude"], &payload);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("policy/required-check"), "stderr: {stderr}");
}

#[test]
fn hook_claude_edit_enforces_strict_policy_from_project_config() {
    let f = Fixture::with_policy(
        "hook-claude-edit-strict",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"architecture\"]\n",
        "pub fn answer() -> i32 {\n    47\n}\n",
    );
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Write",
        "session_id": "s",
        "cwd": f.root,
        "tool_input": { "file_path": "src/lib.rs" },
    })
    .to_string();

    let out = f.hookah_stdin(&["hook", "claude"], &payload);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("policy/required-check"), "stderr: {stderr}");
}

#[test]
fn strict_and_assist_flags_conflict() {
    let f = Fixture::new("flag-conflict", CLEAN_LIB);

    let out = f.hookah(&["check", "src/lib.rs", "--strict", "--assist"]);

    assert_ne!(out.status.code(), Some(0));
}

#[test]
fn config_warns_on_incomplete_waivers_while_preserving_strict_policy() {
    let f = Fixture::new("incomplete-waivers", CLEAN_LIB);
    f.write(
        ".hookah.toml",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"mutation\"]\n\n[[policy.waivers]]\nreason = \"missing check\"\n\n[[policy.waivers]]\ncheck = \"mutation\"\n",
    );

    let out = f.hookah(&["config"]);

    let text = stdout_text(&out);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        text.contains("policy: strict (required: lint, mutation)"),
        "{text}"
    );
    assert!(
        text.contains("policy waiver missing check; ignoring it"),
        "{text}"
    );
    assert!(
        text.contains("policy waiver for \"mutation\" needs a non-empty reason; ignoring it"),
        "{text}"
    );
}

#[test]
fn check_changed_from_parent_enforces_nested_strict_policy() {
    let f = Fixture::nested_strict("parent-stop-strict");

    let out = f.hookah(&["check", "--changed", "--json"]);

    let doc = assert_json_verdict(&out, 1, "strict", "fail");
    assert_eq!(doc["scope"], json!(["nested/src/lib.rs"]));
    assert!(has_check(&doc, "mutation", "skipped", false));
    assert!(has_finding(&doc, "policy/required-check"));
}

#[test]
fn hook_claude_stop_from_parent_enforces_nested_strict_policy() {
    let f = Fixture::nested_strict("parent-hook-strict");
    let payload = claude_stop_payload(&f.root);

    let out = f.hookah_stdin(&["hook", "claude"], &payload);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("policy/required-check"), "stderr: {stderr}");
}

#[test]
fn manifestless_rust_file_passes_in_assist_mode() {
    let f = Fixture::manifestless("assist-rs");

    let out = f.hookah(&["check", "orphan.rs", "--json"]);

    assert_json_verdict(&out, 0, "assist", "pass");
}

#[test]
fn manifestless_rust_file_fails_closed_under_strict() {
    let f = Fixture::manifestless("strict-rs");

    let out = f.hookah(&["check", "orphan.rs", "--strict", "--json"]);

    let doc = assert_json_verdict(&out, 1, "strict", "fail");
    assert!(has_check(&doc, "lint", "skipped", false));
    assert!(has_finding(&doc, "policy/required-check"));
}

#[test]
fn manifestless_markdown_file_passes_under_strict() {
    let f = Fixture::manifestless("strict-md");

    let out = f.hookah(&["check", "README.md", "--strict", "--json"]);

    assert_json_verdict(&out, 0, "strict", "pass");
}

#[test]
fn ci_soft_reset_to_base_exposes_committed_pr_errors_to_strict_check() {
    let f = Fixture::new("ci-soft-reset", CLEAN_LIB);
    f.write("src/lib.rs", "pub fn answer() -> i32 {\n    \"bad\"\n}\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-q", "-m", "break compile"]);
    f.git(&["reset", "--soft", "HEAD~1"]);

    let out = f.hookah(&["check", "--changed", "--strict", "--json"]);

    let doc = stdout_json(&out);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(doc["verdict"], "fail");
    assert_eq!(doc["scope"], json!(["src/lib.rs"]));
    assert!(!doc["findings"].as_array().unwrap().is_empty());
}

#[test]
fn manifestless_supported_source_in_stop_fails_closed_under_strict_with_required_lint() {
    let f = Fixture::manifestless_staged(
        "stop-strict-rs",
        Some("[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\"]\n"),
        "orphan.rs",
        CLEAN_LIB,
    );

    let out = f.hookah(&["check", "--changed", "--strict", "--json"]);

    let doc = assert_json_verdict(&out, 1, "strict", "fail");
    assert_eq!(doc["scope"], json!(["orphan.rs"]));
    assert!(has_check(&doc, "lint", "skipped", false));
    assert!(has_finding(&doc, "policy/required-check"));
}

#[test]
fn hook_claude_stop_fails_closed_on_manifestless_source_under_strict_config() {
    let f = Fixture::manifestless_staged(
        "hook-stop-strict-rs",
        Some("[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\"]\n"),
        "orphan.rs",
        CLEAN_LIB,
    );
    let payload = claude_stop_payload(&f.root);

    let out = f.hookah_stdin(&["hook", "claude"], &payload);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("policy/required-check"), "stderr: {stderr}");
}

#[test]
fn manifestless_supported_source_in_stop_passes_under_assist() {
    let f = Fixture::manifestless_staged("stop-assist-rs", None, "orphan.rs", CLEAN_LIB);

    let out = f.hookah(&["check", "--changed", "--json"]);

    assert_json_verdict(&out, 0, "assist", "pass");
}

#[test]
fn manifestless_unsupported_file_in_stop_passes_under_strict() {
    let f = Fixture::manifestless_staged("stop-strict-md", None, "notes.md", "# note\n");

    let out = f.hookah(&["check", "--changed", "--strict", "--json"]);

    assert_json_verdict(&out, 0, "strict", "pass");
}
