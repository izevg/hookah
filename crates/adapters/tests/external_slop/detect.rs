//! Detection invariants for `pyscn` and `polyscan`.

#![cfg(unix)]

use std::path::Path;

use hookah_adapters::ecosystems::external_slop::{POLYSCAN, PYSCN, detect};
use hookah_domain::project::Ecosystem;
use hookah_domain::slop::{ExternalSlopConfig, ExternalSlopEngine};
use hookah_domain::toolchain::CheckKind;

use crate::{Scratch, project};

#[test]
fn pyscn_is_detected_when_configured_in_pyproject_and_present_in_venv() {
    let scratch = Scratch::new("det-pyscn-venv");
    scratch.write("pyproject.toml", "[tool.pyscn]\n");
    scratch.write(".venv/pyvenv.cfg", "");
    let bin = scratch.executable(".venv/bin/pyscn", "#!/bin/sh\n");
    let proj = project(scratch.root(), Ecosystem::Python);

    let found = detect(&proj, &ExternalSlopConfig::default(), &[], None);
    let args = found
        .tools
        .first()
        .map(|tool| tool.command.expand_args(&["src/a.py".into()]));

    assert_eq!(found.tools.len(), 1);
    assert_eq!(found.tools[0].name, PYSCN);
    assert_eq!(found.tools[0].kind, CheckKind::Slop);
    assert_eq!(Path::new(&found.tools[0].command.program), bin);
    assert_eq!(
        args.as_deref(),
        Some(
            ["analyze", "--json", "--output", "-", "src/a.py"]
                .map(str::to_owned)
                .as_slice()
        )
    );
    assert!(found.missing.is_empty());
}

#[test]
fn pyscn_falls_back_to_path_after_venv_when_configured() {
    let scratch = Scratch::new("det-pyscn-path");
    scratch.write(".pyscn.toml", "");
    scratch.write(".venv/pyvenv.cfg", "");
    let path_bin = scratch.executable("bin/pyscn", "#!/bin/sh\n");
    let proj = project(scratch.root(), Ecosystem::Python);

    let found = detect(
        &proj,
        &ExternalSlopConfig::default(),
        &[scratch.root().join("bin")],
        None,
    );

    assert_eq!(found.tools.len(), 1);
    assert_eq!(Path::new(&found.tools[0].command.program), path_bin);
}

#[test]
fn pyscn_without_config_or_allowlist_stays_inactive() {
    let scratch = Scratch::new("det-pyscn-no-config");
    scratch.write("pyproject.toml", "[project]\nname = \"demo\"\n");
    scratch.executable("bin/pyscn", "#!/bin/sh\n");
    scratch.executable("bin/uvx", "#!/bin/sh\n");
    let proj = project(scratch.root(), Ecosystem::Python);

    let found = detect(
        &proj,
        &ExternalSlopConfig::default(),
        &[scratch.root().join("bin")],
        None,
    );

    assert!(found.tools.is_empty());
    assert!(found.missing.is_empty());
}

#[test]
fn pyscn_does_not_activate_from_table_header_inside_pyproject_multiline_string() {
    let scratch = Scratch::new("det-pyscn-toml-string");
    scratch.write(
        "pyproject.toml",
        "[project]\nname = \"demo\"\ndescription = \"\"\"\nExample:\n[tool.pyscn]\n\"\"\"\n",
    );
    scratch.executable("bin/pyscn", "#!/bin/sh\n");

    let found = detect_with_bin(&scratch, Ecosystem::Python, &ExternalSlopConfig::default());

    assert!(found.tools.is_empty());
    assert!(found.missing.is_empty());
}

#[test]
fn pyscn_explicit_allowlist_enables_installed_binary_without_pyscn_toml() {
    let scratch = Scratch::new("det-pyscn-explicit");
    scratch.write("pyproject.toml", "[project]\nname = \"demo\"\n");
    let bin = scratch.executable("bin/pyscn", "#!/bin/sh\n");
    let proj = project(scratch.root(), Ecosystem::Python);
    let config = ExternalSlopConfig {
        engines: Some(vec![ExternalSlopEngine::Pyscn]),
        ..ExternalSlopConfig::default()
    };

    let found = detect(&proj, &config, &[scratch.root().join("bin")], None);

    assert_eq!(found.tools.len(), 1);
    assert_eq!(Path::new(&found.tools[0].command.program), bin);
}

fn detect_with_bin(
    scratch: &Scratch,
    ecosystem: Ecosystem,
    config: &ExternalSlopConfig,
) -> hookah_adapters::ecosystems::external_slop::DetectedExternal {
    let proj = project(scratch.root(), ecosystem);
    detect(&proj, config, &[scratch.root().join("bin")], None)
}

fn assert_missing_without_network_wrapper(
    label: &str,
    ecosystem: Ecosystem,
    config_file: &str,
    wrapper: &str,
    expected_name: &str,
) {
    let scratch = Scratch::new(label);
    scratch.write(config_file, "");
    scratch.executable(&format!("bin/{wrapper}"), "#!/bin/sh\n");

    let found = detect_with_bin(&scratch, ecosystem, &ExternalSlopConfig::default());

    assert!(found.tools.is_empty());
    assert_eq!(found.missing.len(), 1);
    assert_eq!(found.missing[0].name, expected_name);
    assert_eq!(found.missing[0].kind, CheckKind::Slop);
}

#[test]
fn pyscn_configured_but_missing_records_missing_hint_without_using_uvx() {
    assert_missing_without_network_wrapper(
        "det-pyscn-missing",
        Ecosystem::Python,
        "pyscn.toml",
        "uvx",
        PYSCN,
    );
}

#[test]
fn polyscan_is_detected_in_node_modules_before_path_and_forwards_visible_config() {
    let scratch = Scratch::new("det-polyscan-node");
    scratch.write("package.json", "{}");
    scratch.write("polyscan.toml", "");
    let local = scratch.executable("node_modules/.bin/polyscan", "#!/bin/sh\n");
    scratch.executable("bin/polyscan", "#!/bin/sh\n");

    let found = detect_with_bin(&scratch, Ecosystem::Node, &ExternalSlopConfig::default());
    let args = found
        .tools
        .first()
        .map(|tool| tool.command.expand_args(&["src/a.ts".into()]));

    assert_eq!(found.tools.len(), 1);
    assert_eq!(found.tools[0].name, POLYSCAN);
    assert_eq!(Path::new(&found.tools[0].command.program), local);
    assert_eq!(
        args.as_deref(),
        Some(
            [
                "analyze",
                "--format",
                "json",
                "--config",
                "polyscan.toml",
                "src/a.ts",
            ]
            .map(str::to_owned)
            .as_slice()
        )
    );
}

#[test]
fn polyscan_omits_config_flag_when_hidden_dot_polyscan_toml_exists() {
    let scratch = Scratch::new("det-polyscan-hidden-cfg");
    scratch.write(".polyscan.toml", "");
    scratch.write("polyscan.toml", "");
    scratch.executable("bin/polyscan", "#!/bin/sh\n");

    let found = detect_with_bin(&scratch, Ecosystem::Rust, &ExternalSlopConfig::default());
    let args = found
        .tools
        .first()
        .map(|tool| tool.command.expand_args(&["src/lib.rs".into()]));

    assert_eq!(found.tools.len(), 1);
    assert_eq!(
        args.as_deref(),
        Some(
            ["analyze", "--format", "json", "src/lib.rs"]
                .map(str::to_owned)
                .as_slice()
        )
    );
}

#[test]
fn polyscan_is_detected_on_path_for_cpp_rust_and_java_when_configured() {
    let scratch = Scratch::new("det-polyscan-cpp-rust-java");
    scratch.write(".polyscan.toml", "");
    let bin = scratch.executable("bin/polyscan", "#!/bin/sh\n");

    let cpp_found = detect_with_bin(&scratch, Ecosystem::Cpp, &ExternalSlopConfig::default());
    let rust_found = detect_with_bin(&scratch, Ecosystem::Rust, &ExternalSlopConfig::default());
    let java_found = detect_with_bin(&scratch, Ecosystem::Java, &ExternalSlopConfig::default());

    assert_eq!(Path::new(&cpp_found.tools[0].command.program), bin);
    assert_eq!(Path::new(&rust_found.tools[0].command.program), bin);
    assert_eq!(Path::new(&java_found.tools[0].command.program), bin);
}

#[test]
fn polyscan_configured_but_missing_records_missing_hint_without_using_npx() {
    assert_missing_without_network_wrapper(
        "det-polyscan-missing",
        Ecosystem::Node,
        "polyscan.toml",
        "npx",
        POLYSCAN,
    );
}

#[test]
fn disabled_external_config_suppresses_configured_engine_and_missing_hint() {
    let scratch = Scratch::new("det-disabled");
    scratch.write(".pyscn.toml", "");
    scratch.executable("bin/pyscn", "#!/bin/sh\n");
    let config = ExternalSlopConfig {
        enabled: false,
        ..ExternalSlopConfig::default()
    };

    let found = detect_with_bin(&scratch, Ecosystem::Python, &config);

    assert!(found.tools.is_empty());
    assert!(found.missing.is_empty());
}

fn assert_node_bin_search_finds_workspace_root_bin(
    label: &str,
    marker_path: &str,
    marker_body: &str,
) {
    let scratch = Scratch::new(label);
    let bin = scratch.executable("ws/node_modules/.bin/polyscan", "#!/bin/sh\n");
    scratch.write(marker_path, marker_body);
    scratch.write("ws/packages/app/package.json", r#"{"name":"app"}"#);
    scratch.write("ws/packages/app/polyscan.toml", "");
    let proj = project(&scratch.root().join("ws/packages/app"), Ecosystem::Node);

    let found = detect(&proj, &ExternalSlopConfig::default(), &[], None);

    assert_eq!(found.tools.len(), 1);
    assert_eq!(Path::new(&found.tools[0].command.program), bin);
    assert!(found.missing.is_empty());
}

#[test]
fn polyscan_node_bin_search_finds_bin_at_git_workspace_root() {
    assert_node_bin_search_finds_workspace_root_bin(
        "det-node-git-root",
        "ws/.git",
        "gitdir: .git\n",
    );
}

#[test]
fn polyscan_node_bin_search_finds_bin_at_pnpm_workspace_root() {
    assert_node_bin_search_finds_workspace_root_bin(
        "det-node-pnpm-root",
        "ws/pnpm-workspace.yaml",
        "packages:\n  - packages/*\n",
    );
}

#[test]
fn polyscan_node_bin_search_finds_bin_at_package_json_workspaces_root() {
    assert_node_bin_search_finds_workspace_root_bin(
        "det-node-pkg-ws-root",
        "ws/package.json",
        r#"{"workspaces":["packages/*"]}"#,
    );
}
