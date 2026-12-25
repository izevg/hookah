//! Integration tests for verification policy (`[policy]`, `HOOKAH_POLICY_MODE`, `--strict`,
//! `--assist`) and machine-readable JSON v1 evidence reports (`hookah check --json`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

const CLEAN_LIB: &str = "pub fn answer() -> i32 {\n    42\n}\n";

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str, lib: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "policy-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
        )
        .unwrap();
        fs::write(root.join(".gitignore"), "target\n").unwrap();
        let fixture = Self { root };
        fixture.write("src/lib.rs", lib);
        fixture.git(&["init", "-q"]);
        fixture.git(&["add", "-A"]);
        fixture.git(&["commit", "-q", "-m", "init"]);
        fixture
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

    fn hookah(&self, args: &[&str]) -> Output {
        self.hookah_with(args, &[])
    }

    fn hookah_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hookah"))
            .args(args)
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
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run hookah")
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
fn check_changed_json_enforces_strict_required_checks_and_assist_override() {
    let f = Fixture::with_policy(
        "stop-strict",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"mutation\"]\n",
        "pub fn answer() -> i32 {\n    43\n}\n",
    );

    let strict_out = f.hookah(&["check", "--changed", "--json"]);
    assert_eq!(strict_out.status.code(), Some(1));
    let strict_doc = stdout_json(&strict_out);
    assert_eq!(strict_doc["v"], 1);
    assert_eq!(strict_doc["phase"], "stop");
    assert_eq!(strict_doc["mode"], "strict");
    assert_eq!(strict_doc["verdict"], "fail");
    assert_eq!(strict_doc["scope"], json!(["src/lib.rs"]));
    assert!(has_check(&strict_doc, "mutation", "skipped", false));
    assert!(
        strict_doc["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line
                .as_str()
                .is_some_and(|s| s.contains("policy/required-check")))
    );

    let assist_out = f.hookah(&["check", "--changed", "--json", "--assist"]);
    assert_eq!(assist_out.status.code(), Some(0));
    let assist_doc = stdout_json(&assist_out);
    assert_eq!(assist_doc["mode"], "assist");
    assert_eq!(assist_doc["verdict"], "pass");
    assert_eq!(assist_doc["findings"], json!([]));
}

#[test]
fn check_changed_strict_honors_waivers_and_records_them_in_json() {
    let f = Fixture::with_policy(
        "stop-waived",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"mutation\"]\n\n[[policy.waivers]]\ncheck = \"mutation\"\nreason = \"covered in integration suite\"\n",
        "pub fn answer() -> i32 {\n    44\n}\n",
    );

    let out = f.hookah(&["check", "--changed", "--json"]);

    assert_eq!(out.status.code(), Some(0));
    let doc = stdout_json(&out);
    assert_eq!(doc["mode"], "strict");
    assert_eq!(doc["verdict"], "pass");
    assert_eq!(
        doc["waivers"],
        json!([{"check": "mutation", "reason": "covered in integration suite"}])
    );
    assert!(has_check(&doc, "mutation", "skipped", true));
}

#[test]
fn env_override_and_cli_strict_flag_fail_closed_on_budget_skip() {
    let f = Fixture::with_policy(
        "env-strict",
        "[policy]\nmode = \"assist\"\n",
        "pub fn answer() -> i32 {\n    45\n}\n",
    );

    let env_out = f.hookah_with(
        &["check", "--changed", "--json"],
        &[
            ("HOOKAH_POLICY_MODE", "strict"),
            ("HOOKAH_TEST_BUDGET", "0"),
        ],
    );
    assert_eq!(env_out.status.code(), Some(1));
    let env_doc = stdout_json(&env_out);
    assert_eq!(env_doc["mode"], "strict");
    assert_eq!(env_doc["verdict"], "fail");
    assert!(has_check(&env_doc, "test", "skipped", false));

    let flag_out = f.hookah_with(
        &["check", "--changed", "--json", "--strict"],
        &[("HOOKAH_TEST_BUDGET", "0")],
    );
    assert_eq!(flag_out.status.code(), Some(1));
    let flag_doc = stdout_json(&flag_out);
    assert_eq!(flag_doc["mode"], "strict");
    assert_eq!(flag_doc["verdict"], "fail");
    assert!(has_check(&flag_doc, "test", "skipped", false));
}

#[test]
fn config_prints_default_and_configured_policy_with_source() {
    let f = Fixture::new("config-policy", CLEAN_LIB);

    let default_out = f.hookah(&["config"]);
    assert_eq!(default_out.status.code(), Some(0));
    assert!(stdout_text(&default_out).contains("policy: assist\n"));

    f.write(
        ".hookah.toml",
        "[policy]\nmode = \"strict\"\nrequired_checks = [\"lint\", \"test\"]\n\n[[policy.waivers]]\ncheck = \"mutation\"\nreason = \"nightly\"\n",
    );
    let configured_out = f.hookah(&["config"]);
    assert_eq!(configured_out.status.code(), Some(0));
    let text = stdout_text(&configured_out);
    assert!(
        text.contains("policy: strict (required: lint, test; waivers: mutation)  ("),
        "{text}"
    );
    assert!(text.contains(".hookah.toml)"), "{text}");
}

#[test]
fn strict_and_assist_flags_conflict() {
    let f = Fixture::new("flag-conflict", CLEAN_LIB);

    let out = f.hookah(&["check", "src/lib.rs", "--strict", "--assist"]);

    assert_ne!(out.status.code(), Some(0));
}
