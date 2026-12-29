//! Integration tests for C/C++ diagnostic and CTest JUnit XML parsers through `Ecosystems`.

use std::path::PathBuf;
use std::time::Duration;

use hookah_adapters::ecosystems::Ecosystems;
use hookah_application::ports::{ProcessOutput, ToolchainDetector};
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool};

use super::{Tree, abs, rooted};

fn synthetic_project(root: PathBuf) -> Project {
    Project {
        root,
        ecosystem: Ecosystem::Cpp,
        manifests: vec![],
    }
}

fn make_tool(name: &str, kind: CheckKind, cwd: PathBuf, args: Vec<Arg>) -> Tool {
    Tool {
        name: name.into(),
        kind,
        command: CommandSpec::new(name, args, cwd, Duration::from_secs(30)),
    }
}

#[test]
fn parses_clang_tidy_diagnostics_stripping_ansi_crlf_notes_and_duplicates() {
    let adapter = Ecosystems::from_env();
    let project = synthetic_project(abs("/ws/proj"));
    let tidy = make_tool("clang-tidy", CheckKind::Lint, abs("/ws/proj"), vec![]);
    let out = ProcessOutput {
        exit_code: Some(1),
        stdout: rooted(concat!(
            "\u{1b}[1m/ws/proj/src/a.cpp:10:5: warning: use nullptr [modernize-use-nullptr]\u{1b}[0m\r\n",
            "/ws/proj/src/a.cpp:10:5: warning: use nullptr [modernize-use-nullptr]\r\n",
            "/ws/proj/src/a.cpp:10:5: note: expanded from macro NULL\r\n",
            "  int* p = NULL;\r\n",
            "           ^~~~\r\n",
        )),
        stderr: rooted("/ws/proj/src/a.cpp:14: error: expected ';' [clang-diagnostic-error]\r\n"),
        timed_out: false,
        output_incomplete: false,
    };

    let findings = adapter.parse(&project, &tidy, &out).unwrap();

    assert_eq!(
        findings,
        vec![
            Finding::new(
                CheckKind::Lint,
                Severity::Error,
                Location::line("src/a.cpp", 14),
                "expected ';'",
            )
            .with_rule("clang-diagnostic-error"),
            Finding::new(
                CheckKind::Lint,
                Severity::Warning,
                Location::at("src/a.cpp", 10, 5),
                "use nullptr",
            )
            .with_rule("modernize-use-nullptr"),
        ]
    );
}

#[test]
fn parses_windows_clang_diagnostics_with_drive_letters_and_relative_build_paths() {
    let adapter = Ecosystems::from_env();
    let win_proj = synthetic_project(PathBuf::from(r"C:\repo\app"));
    let win_clang = make_tool(
        "clang",
        CheckKind::Typecheck,
        PathBuf::from(r"C:\repo\app"),
        vec![],
    );
    let win_out = ProcessOutput {
        exit_code: Some(1),
        stderr: concat!(
            "C:\\repo\\app\\src\\main.cpp:7:12: error: no matching function [clang-diagnostic-error]\r\n",
            "C:/repo/app/include/defs.hpp:3: fatal error: 'x.h' file not found\r\n",
        )
        .into(),
        stdout: String::new(),
        timed_out: false,
        output_incomplete: false,
    };

    let findings = adapter.parse(&win_proj, &win_clang, &win_out).unwrap();

    assert_eq!(
        findings,
        vec![
            Finding::new(
                CheckKind::Typecheck,
                Severity::Error,
                Location::at("src/main.cpp", 7, 12),
                "no matching function",
            )
            .with_rule("clang-diagnostic-error"),
            Finding::new(
                CheckKind::Typecheck,
                Severity::Error,
                Location::line("include/defs.hpp", 3),
                "'x.h' file not found",
            ),
        ]
    );
}

#[test]
fn returns_port_error_when_clang_exits_nonzero_with_unparseable_output() {
    let adapter = Ecosystems::from_env();
    let project = synthetic_project(abs("/ws/proj"));
    let clang = make_tool("clang", CheckKind::Typecheck, abs("/ws/proj"), vec![]);
    let out = ProcessOutput {
        exit_code: Some(1),
        stderr: "clang: error: no such file or directory: 'missing.cpp'\n".into(),
        stdout: String::new(),
        timed_out: false,
        output_incomplete: false,
    };

    let err = adapter.parse(&project, &clang, &out).unwrap_err();

    assert!(err.message().contains("no such file"));
}

#[test]
fn parses_ctest_junit_xml_failures_and_cleans_up_temporary_xml_file() {
    let tree = Tree::new("ctest-junit");
    tree.write(
        ".hookah.toml",
        r#"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = ["src/math.cpp"]
test_sources = ["tests/math_test.cpp"]
target = "math_test"
names = ["Math.Adds", "Math.Subs"]
"#,
    );
    let junit = tree.write(
        "tmp/ctest.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="(empty)" tests="2" failures="1" skipped="0">
  <testcase name="Math.Adds" status="run"/>
  <testcase name="Math.Subs" status="fail">
    <failure message="Failed" type="Failed">assertion failed: sub(3, 1) == 2</failure>
  </testcase>
</testsuite>"#,
    );
    let tool = make_tool(
        "ctest",
        CheckKind::Test,
        tree.0.clone(),
        vec![
            Arg::Literal("-R".into()),
            Arg::Literal(r"^(Math\.Adds|Math\.Subs)$".into()),
            Arg::Literal("--output-junit".into()),
            Arg::Literal(junit.to_string_lossy().into_owned()),
        ],
    );
    let out = ProcessOutput {
        exit_code: Some(8),
        stdout: String::new(),
        stderr: String::new(),
        timed_out: false,
        output_incomplete: false,
    };

    let findings = Ecosystems::from_env()
        .parse(&tree.project(), &tool, &out)
        .unwrap();

    assert!(!junit.exists());
    assert_eq!(
        findings,
        vec![
            Finding::new(
                CheckKind::Test,
                Severity::Error,
                Location::file("tests/math_test.cpp"),
                "assertion failed: sub(3, 1) == 2",
            )
            .with_rule("ctest/Math.Subs")
        ]
    );
}

#[test]
fn ctest_parse_rejects_zero_executed_tests_and_missing_junit_report() {
    let tree = Tree::new("ctest-zero");
    let empty_xml = tree.write("tmp/empty.xml", r#"<testsuite tests="0"></testsuite>"#);
    let missing_xml = tree.0.join("tmp/missing.xml");
    let zero_tool = make_tool(
        "ctest",
        CheckKind::Test,
        tree.0.clone(),
        vec![
            Arg::Literal("-R".into()),
            Arg::Literal("^(Math\\.Adds)$".into()),
            Arg::Literal("--output-junit".into()),
            Arg::Literal(empty_xml.to_string_lossy().into_owned()),
        ],
    );
    let missing_tool = make_tool(
        "ctest",
        CheckKind::Test,
        tree.0.clone(),
        vec![
            Arg::Literal("-R".into()),
            Arg::Literal("^(Math\\.Adds)$".into()),
            Arg::Literal("--output-junit".into()),
            Arg::Literal(missing_xml.to_string_lossy().into_owned()),
        ],
    );
    let ok_out = ProcessOutput {
        exit_code: Some(0),
        ..ProcessOutput::default()
    };
    let fail_out = ProcessOutput {
        exit_code: Some(8),
        stderr: "No tests were found!!!\n".into(),
        ..ProcessOutput::default()
    };
    let adapter = Ecosystems::from_env();

    let zero_err = adapter
        .parse(&tree.project(), &zero_tool, &ok_out)
        .unwrap_err();
    let missing_err = adapter
        .parse(&tree.project(), &missing_tool, &fail_out)
        .unwrap_err();

    assert_eq!(zero_err.message(), "ctest ran zero tests");
    assert!(missing_err.message().contains("No tests were found"));
}
