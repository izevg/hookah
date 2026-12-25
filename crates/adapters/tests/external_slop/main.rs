//! Integration tests for external sloppiness configuration, detection, parsing, and execution.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod detect;
mod parse;
mod sections;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hookah_adapters::config::env::{Host, resolve};
#[cfg(unix)]
use hookah_adapters::ecosystems::Ecosystems;
#[cfg(unix)]
use hookah_adapters::ecosystems::cache::CacheConfig;
use hookah_adapters::ecosystems::external_slop;
use hookah_adapters::process::ProcessRunner;
use hookah_application::ports::CheckRunner;
#[cfg(unix)]
use hookah_application::ports::ToolchainDetector;
use hookah_domain::light::{FindingWaiver, PolicyMode};
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::slop::{ExternalSlopEngine, ExternalSlopPhase, SlopProfile};
#[cfg(unix)]
use hookah_domain::toolchain::CheckKind;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hookah-ext-slop-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dir = dunce::canonicalize(&dir).unwrap_or(dir);
        Self(dir)
    }

    pub fn root(&self) -> &Path {
        &self.0
    }

    pub fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, text).unwrap();
        path
    }

    #[cfg(unix)]
    pub fn executable(&self, rel: &str, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = self.write(rel, script);
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn host_with(vars: Vec<(String, String)>) -> Host {
    Host {
        var: Box::new(move |key| {
            vars.iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        }),
        windows: cfg!(windows),
    }
}

pub fn project(root: &Path, ecosystem: Ecosystem) -> Project {
    Project {
        root: root.to_path_buf(),
        ecosystem,
        manifests: vec![],
    }
}

#[test]
fn config_defaults_enable_auto_detection_in_stop_phase() {
    let scratch = Scratch::new("cfg-defaults");
    let resolved = resolve(scratch.root(), &host_with(vec![]));

    assert!(resolved.slop.config.external.enabled);
    assert_eq!(resolved.slop.config.external.engines, None);
    assert_eq!(resolved.slop.config.external.phase, ExternalSlopPhase::Stop);
}

#[test]
fn config_parses_slop_external_from_project_toml() {
    let scratch = Scratch::new("cfg-project");
    scratch.write(
        ".hookah.toml",
        "[slop.external]\nenabled = true\nengines = [\"pyscn\", \"polyscan\"]\nphase = \"both\"\n",
    );

    let resolved = resolve(scratch.root(), &host_with(vec![]));

    assert!(resolved.slop.config.external.enabled);
    assert_eq!(
        resolved.slop.config.external.engines,
        Some(vec![
            ExternalSlopEngine::Pyscn,
            ExternalSlopEngine::Polyscan,
        ])
    );
    assert_eq!(resolved.slop.config.external.phase, ExternalSlopPhase::Both);
    assert!(resolved.warnings.is_empty());
}

#[test]
fn config_layers_local_and_user_project_external_overrides() {
    let scratch = Scratch::new("cfg-layers");
    let user_cfg = scratch.write(
        "user/config.toml",
        &format!(
            "[slop.external]\nphase = \"both\"\n[[project]]\npath = {:?}\n[project.slop.external]\nenabled = false\nengines = [\"polyscan\"]\n",
            scratch.root().join("repo").to_string_lossy()
        ),
    );
    let repo = scratch.root().join("repo");
    fs::create_dir_all(&repo).unwrap();
    scratch.write(
        "repo/.hookah.toml",
        "[slop.external]\nengines = [\"pyscn\"]\n",
    );
    scratch.write(
        "repo/.hookah.local.toml",
        "[slop.external]\nphase = \"stop\"\n",
    );
    let host = host_with(vec![(
        "HOOKAH_CONFIG".into(),
        user_cfg.to_string_lossy().into_owned(),
    )]);

    let resolved = resolve(&repo, &host);

    assert!(!resolved.slop.config.external.enabled);
    assert_eq!(
        resolved.slop.config.external.engines,
        Some(vec![ExternalSlopEngine::Polyscan])
    );
    assert_eq!(resolved.slop.config.external.phase, ExternalSlopPhase::Stop);
}

#[test]
fn config_warns_on_invalid_external_engine_and_phase_without_failing() {
    let scratch = Scratch::new("cfg-invalid");
    scratch.write(
        ".hookah.toml",
        "[slop.external]\nengines = [\"nope\", \"pyscn\"]\nphase = \"never\"\n",
    );

    let resolved = resolve(scratch.root(), &host_with(vec![]));

    assert_eq!(
        resolved.slop.config.external.engines,
        Some(vec![ExternalSlopEngine::Pyscn])
    );
    assert_eq!(resolved.slop.config.external.phase, ExternalSlopPhase::Stop);
    assert_eq!(resolved.warnings.len(), 2);
}

#[test]
fn config_profile_override_preserves_external_slop_settings() {
    let scratch = Scratch::new("cfg-profile-external");
    scratch.write(
        ".hookah.toml",
        "[slop.external]\nenabled = false\nengines = [\"pyscn\"]\nphase = \"both\"\n",
    );
    scratch.write(".hookah.local.toml", "[slop]\nprofile = \"strict\"\n");

    let resolved = resolve(scratch.root(), &host_with(vec![]));

    assert_eq!(resolved.slop.config.profile, SlopProfile::Strict);
    assert!(!resolved.slop.config.external.enabled);
    assert_eq!(
        resolved.slop.config.external.engines,
        Some(vec![ExternalSlopEngine::Pyscn])
    );
    assert_eq!(resolved.slop.config.external.phase, ExternalSlopPhase::Both);
}

#[test]
fn config_external_only_layer_updates_slop_source() {
    let scratch = Scratch::new("cfg-external-source");
    let project_cfg = scratch.write(".hookah.toml", "[slop.external]\nenabled = false\n");

    let resolved = resolve(scratch.root(), &host_with(vec![]));

    assert!(!resolved.slop.config.external.enabled);
    assert_eq!(
        resolved.slop.source.as_deref(),
        Some(project_cfg.to_string_lossy().as_ref())
    );
}

#[cfg(unix)]
#[test]
fn fake_polyscan_executable_runs_and_parses_through_ecosystems() {
    let scratch = Scratch::new("fake-polyscan");
    scratch.write("package.json", r#"{"name":"demo"}"#);
    scratch.write("polyscan.toml", "");
    scratch.write("src/app.ts", "export const x = 1;\n");
    scratch.executable(
        "node_modules/.bin/polyscan",
        "#!/bin/sh\ncat <<'EOF'\n{\"summary\":{\"health_score\":72,\"total_files\":1,\"analyzed_files\":1,\"skipped_files\":0},\"complexity\":{\"functions\":[{\"name\":\"dispatch\",\"file_path\":\"src/app.ts\",\"start_line\":1,\"risk_level\":\"high\",\"metrics\":{\"complexity\":24}}]}}\nEOF\nexit 1\n",
    );
    let eco = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        host_with(vec![]),
    );
    let proj = project(scratch.root(), Ecosystem::Node);

    let toolchain = eco.detect(&proj).unwrap();
    let tool = toolchain
        .of_kind(CheckKind::Slop)
        .find(|tool| tool.name == external_slop::POLYSCAN)
        .unwrap();
    let output = ProcessRunner
        .run(&tool.command, &["src/app.ts".into()])
        .unwrap();
    let findings = eco.parse(&proj, tool, &output).unwrap();
    let score = external_slop::health_score(tool, &output);

    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].rule.as_deref(), Some("polyscan/complexity"));
    assert_eq!(findings[0].location.path, Path::new("src/app.ts"));
    assert_eq!(findings[0].location.line, Some(1));
    assert_eq!(score, Some(72));
}

#[test]
fn config_parses_policy_mode_and_waivers_from_project_toml() {
    let scratch = Scratch::new("cfg-policy");
    scratch.write(
        ".hookah.toml",
        "[policy]\nmode = \"strict\"\n[[policy.waivers]]\nrule = \"polyscan/complexity\"\npath = \"src/legacy/**\"\nreason = \"tracked\"\n",
    );

    let resolved = resolve(scratch.root(), &host_with(vec![]));

    assert_eq!(resolved.policy.policy.mode, PolicyMode::Strict);
    assert_eq!(
        resolved.policy.policy.finding_waivers,
        vec![FindingWaiver {
            rule: Some("polyscan/complexity".into()),
            tool: None,
            path: Some("src/legacy/**".into()),
            reason: Some("tracked".into()),
        }]
    );
    assert!(resolved.warnings.is_empty());
}

#[test]
fn config_parses_short_string_policy_waivers_and_warns_on_invalid_mode() {
    let scratch = Scratch::new("cfg-policy-short");
    scratch.write(
        ".hookah.toml",
        "[policy]\nmode = \"bogus\"\nwaivers = [\"pyscn/dead-code\"]\n",
    );

    let resolved = resolve(scratch.root(), &host_with(vec![]));

    assert_eq!(resolved.policy.policy.mode, PolicyMode::Assist);
    assert_eq!(
        resolved.policy.policy.finding_waivers,
        vec![FindingWaiver::rule("pyscn/dead-code")]
    );
    assert_eq!(resolved.warnings.len(), 1);
}

#[cfg(unix)]
#[test]
fn rust_project_discovers_polyscan_even_when_cargo_metadata_fails() {
    let scratch = Scratch::new("rust-no-cargo-polyscan");
    scratch.write("Cargo.toml", "[package\nbroken");
    scratch.write("polyscan.toml", "");
    scratch.write("src/lib.rs", "pub fn answer() -> i32 { 42 }\n");
    let bin = scratch.executable("bin/polyscan", "#!/bin/sh\n");
    let bin_dir = scratch.root().join("bin").to_string_lossy().into_owned();
    let eco = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        host_with(vec![("PATH".into(), bin_dir)]),
    );
    let proj = project(scratch.root(), Ecosystem::Rust);

    let external_only = eco.detect_external_slop(&proj).unwrap();
    let (full, _) = eco.detect_traced(&proj).unwrap();

    assert_eq!(Path::new(&external_only.tools()[0].command.program), bin);
    assert_eq!(Path::new(&full.tools()[0].command.program), bin);
    assert!(
        full.detection_error()
            .is_some_and(|err| err.contains("primary toolchain detection failed"))
    );
}

#[cfg(unix)]
#[test]
fn ecosystems_detect_external_slop_honors_uv_project_environment() {
    let scratch = Scratch::new("uv-project-env-pyscn");
    scratch.write(".pyscn.toml", "");
    scratch.write("custom-venv/pyvenv.cfg", "");
    let bin = scratch.executable("custom-venv/bin/pyscn", "#!/bin/sh\n");
    let eco = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        host_with(vec![(
            "UV_PROJECT_ENVIRONMENT".into(),
            "custom-venv".into(),
        )]),
    );
    let proj = project(scratch.root(), Ecosystem::Python);

    let external_only = eco.detect_external_slop(&proj).unwrap();

    assert_eq!(external_only.tools().len(), 1);
    assert_eq!(Path::new(&external_only.tools()[0].command.program), bin);
}

#[test]
#[ignore = "live smoke test requiring pyscn binary on PATH"]
fn live_pyscn_smoke_parses_real_json() {
    let path_var = std::env::var_os("PATH").expect("PATH must be set");
    let path_dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
    let scratch = Scratch::new("live-pyscn");
    scratch.write(
        "pyproject.toml",
        "[project]\nname = \"demo\"\n[tool.pyscn]\n",
    );
    scratch.write(
        "pkg/mod.py",
        "def branchy(x):\n    if x == 1:\n        return 1\n    elif x == 2:\n        return 2\n    elif x == 3:\n        return 3\n    elif x == 4:\n        return 4\n    elif x == 5:\n        return 5\n    elif x == 6:\n        return 6\n    elif x == 7:\n        return 7\n    elif x == 8:\n        return 8\n    elif x == 9:\n        return 9\n    elif x == 10:\n        return 10\n    elif x == 11:\n        return 11\n    elif x == 12:\n        return 12\n    elif x == 13:\n        return 13\n    elif x == 14:\n        return 14\n    elif x == 15:\n        return 15\n    elif x == 16:\n        return 16\n    elif x == 17:\n        return 17\n    elif x == 18:\n        return 18\n    elif x == 19:\n        return 19\n    elif x == 20:\n        return 20\n    return 0\n    dead = 1\n    return dead\n",
    );
    let proj = project(scratch.root(), Ecosystem::Python);
    let detected = external_slop::detect(&proj, &Default::default(), &path_dirs, None);
    let tool = detected
        .tools
        .first()
        .expect("pyscn must be detected when present on PATH");

    let output = ProcessRunner
        .run(&tool.command, &["pkg/mod.py".into()])
        .unwrap();
    let parsed = external_slop::parse_report(&proj, tool, &output).unwrap();

    assert!(parsed.health_score.is_some());
    assert!(
        parsed
            .findings
            .iter()
            .any(|f| f.rule.as_deref() == Some("pyscn/complexity"))
    );
    assert!(
        parsed
            .findings
            .iter()
            .any(|f| f.rule.as_deref() == Some("pyscn/dead-code"))
    );
}

#[test]
#[ignore = "live smoke test requiring pyscn binary on PATH"]
fn live_pyscn_partial_parse_error_surfaces_error_on_exit_zero() {
    let path_var = std::env::var_os("PATH").expect("PATH must be set");
    let path_dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
    let scratch = Scratch::new("live-pyscn-partial-parse");
    scratch.write(
        "pyproject.toml",
        "[project]\nname = \"demo\"\n[tool.pyscn]\n",
    );
    scratch.write("ok.py", "def ok(x):\n    return x + 1\n");
    scratch.write("broken.py", "def broken(:\n    pass\n");
    let proj = project(scratch.root(), Ecosystem::Python);
    let detected = external_slop::detect(&proj, &Default::default(), &path_dirs, None);
    let tool = detected
        .tools
        .first()
        .expect("pyscn must be detected when present on PATH");

    let output = ProcessRunner
        .run(&tool.command, &["ok.py".into(), "broken.py".into()])
        .unwrap();
    let err = external_slop::parse_report(&proj, tool, &output).unwrap_err();

    assert_eq!(output.exit_code, Some(0));
    assert!(err.message().contains("broken.py"), "{}", err.message());
    assert!(err.message().contains("parse_error"), "{}", err.message());
    assert!(!err.message().contains('{'), "{}", err.message());
}
