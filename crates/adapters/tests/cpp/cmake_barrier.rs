//! Deterministic and real CMake/CTest ordered barrier integration tests through `CheckSession`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use hookah_adapters::ecosystems::Ecosystems;
use hookah_adapters::fs::FsLocator;
use hookah_application::error::PortError;
use hookah_application::ports::{CheckRunner, ProcessOutput};
use hookah_domain::toolchain::CommandSpec;
use hookah_domain::verdict::Verdict;

use super::{CtestInjectedDetector, Tree, run_session};

struct ScriptedStep {
    output: ProcessOutput,
    junit_xml: Option<String>,
}

struct KeyedBarrierRunner {
    steps: BTreeMap<&'static str, ScriptedStep>,
    recorded: RefCell<Vec<(&'static str, Vec<String>)>>,
}

impl KeyedBarrierRunner {
    fn new(steps: BTreeMap<&'static str, ScriptedStep>) -> Self {
        Self {
            steps,
            recorded: RefCell::new(Vec::new()),
        }
    }

    fn kinds(&self) -> Vec<&'static str> {
        self.recorded.borrow().iter().map(|(k, _)| *k).collect()
    }

    fn args_for(&self, index: usize) -> Vec<String> {
        self.recorded.borrow()[index].1.clone()
    }
}

impl CheckRunner for KeyedBarrierRunner {
    fn run(&self, spec: &CommandSpec, targets: &[String]) -> Result<ProcessOutput, PortError> {
        let args = spec.expand_args(targets);
        let key = classify_step(&args);
        self.recorded.borrow_mut().push((key, args.clone()));
        let step = self
            .steps
            .get(key)
            .ok_or_else(|| PortError::new(format!("unexpected barrier step: {key}")))?;
        if let Some(xml) = &step.junit_xml
            && let Some(path) = junit_arg(&args)
        {
            fs::write(path, xml).map_err(|e| PortError::new(e.to_string()))?;
        }
        Ok(step.output.clone())
    }
}

fn classify_step(args: &[String]) -> &'static str {
    if args.first().map(String::as_str) == Some("--build") {
        "build"
    } else if args.iter().any(|a| a == "--show-only=json-v1") {
        "inspect"
    } else {
        "run"
    }
}

fn junit_arg(args: &[String]) -> Option<&str> {
    args.windows(2)
        .find(|pair| pair[0] == "--output-junit")
        .map(|pair| pair[1].as_str())
}

fn setup_mapped_project(label: &str) -> (Tree, PathBuf, PathBuf) {
    let tree = Tree::new(label);
    tree.write(
        "CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.21)\nproject(demo)\n",
    );
    let exe = tree.write("build/math_unit", "");
    tree.write(
        "build/CMakeCache.txt",
        &format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", tree.0.display()),
    );
    tree.write(
        ".hookah.toml",
        r#"
[cpp]
build_dir = "build"
configuration = "Debug"
tests = "ctest"
[[cpp.test]]
sources = ["src/math.cpp"]
test_sources = ["tests/math_test.cpp"]
target = "math_unit"
executable = "build/math_unit"
names = ["Math.Adds"]
"#,
    );
    let src = tree.write(
        "src/math.cpp",
        "int add(int a, int b) { return a + b + 1; }\n",
    );
    tree.write("tests/math_test.cpp", "int main() { return 1; }\n");
    (tree, src, exe)
}

fn injected_detector() -> CtestInjectedDetector {
    CtestInjectedDetector {
        inner: Ecosystems::from_env(),
        ctest_program: "ctest".into(),
    }
}

#[test]
fn deterministic_barrier_builds_inspects_and_reports_failing_test_without_stale_green() {
    let (tree, src, exe) = setup_mapped_project("barrier-fail");
    let show_only = serde_json::json!({
        "tests": [
            {"name": "Math.Adds", "command": [exe.to_string_lossy()]}
        ]
    })
    .to_string();
    let runner = KeyedBarrierRunner::new(BTreeMap::from([
        (
            "build",
            ScriptedStep {
                output: ProcessOutput {
                    exit_code: Some(0),
                    ..ProcessOutput::default()
                },
                junit_xml: None,
            },
        ),
        (
            "inspect",
            ScriptedStep {
                output: ProcessOutput {
                    exit_code: Some(0),
                    stdout: show_only,
                    ..ProcessOutput::default()
                },
                junit_xml: None,
            },
        ),
        (
            "run",
            ScriptedStep {
                output: ProcessOutput {
                    exit_code: Some(8),
                    ..ProcessOutput::default()
                },
                junit_xml: Some(
                    r#"<testsuite tests="1" failures="1"><testcase name="Math.Adds" status="fail"><failure message="Failed">add(2,2) returned 5</failure></testcase></testsuite>"#
                        .into(),
                ),
            },
        ),
    ]));
    let detector = injected_detector();
    let locator = FsLocator::with_home(None);

    let verdict = run_session(&locator, &detector, &runner, vec![src], &tree.0);

    assert_eq!(runner.kinds(), vec!["build", "inspect", "run"]);
    assert_eq!(
        runner.args_for(0),
        vec![
            "--build",
            "build",
            "--config",
            "Debug",
            "--target",
            "math_unit"
        ]
    );
    assert_eq!(
        runner.args_for(1),
        vec![
            "--test-dir",
            "build",
            "-C",
            "Debug",
            "-R",
            r"^(Math\.Adds)$",
            "--show-only=json-v1"
        ]
    );
    assert!(runner.args_for(2).contains(&r"^(Math\.Adds)$".to_owned()));
    assert!(matches!(
        verdict,
        Verdict::Fail(ref report)
            if report.lines() == ["tests/math_test.cpp: add(2,2) returned 5 [ctest/Math.Adds]"]
    ));
}

#[test]
fn deterministic_barrier_aborts_before_ctest_when_cmake_build_fails() {
    let (tree, src, _) = setup_mapped_project("barrier-build-fail");
    let runner = KeyedBarrierRunner::new(BTreeMap::from([(
        "build",
        ScriptedStep {
            output: ProcessOutput {
                exit_code: Some(2),
                stderr: "src/math.cpp:1:10: error: expected ';'\n".into(),
                ..ProcessOutput::default()
            },
            junit_xml: None,
        },
    )]));
    let detector = injected_detector();
    let locator = FsLocator::with_home(None);

    let verdict = run_session(&locator, &detector, &runner, vec![src], &tree.0);

    assert_eq!(runner.kinds(), vec!["build"]);
    assert!(matches!(
        verdict,
        Verdict::Degraded(ref msg) if msg.contains("expected ';'")
    ));
}

#[test]
fn deterministic_barrier_skips_build_and_test_on_unmapped_file_edit() {
    let (tree, _, _) = setup_mapped_project("barrier-unmapped");
    let unmapped = tree.write("src/other.cpp", "int other() { return 0; }\n");
    let runner = KeyedBarrierRunner::new(BTreeMap::new());
    let detector = injected_detector();
    let locator = FsLocator::with_home(None);

    let verdict = run_session(&locator, &detector, &runner, vec![unmapped], &tree.0);

    assert_eq!(verdict, Verdict::Pass);
    assert!(runner.kinds().is_empty());
}

#[test]
fn deterministic_barrier_rejects_cmake_cache_pointing_to_different_root() {
    let (tree, src, _) = setup_mapped_project("barrier-bad-cache");
    let other = Tree::new("other-root");
    tree.write(
        "build/CMakeCache.txt",
        &format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", other.0.display()),
    );
    let runner = KeyedBarrierRunner::new(BTreeMap::new());
    let detector = injected_detector();
    let locator = FsLocator::with_home(None);

    let verdict = run_session(&locator, &detector, &runner, vec![src], &tree.0);

    assert!(runner.kinds().is_empty());
    assert!(matches!(
        verdict,
        Verdict::Degraded(ref msg) if msg.contains("CMAKE_HOME_DIRECTORY")
    ));
}

#[test]
fn deterministic_barrier_cleans_up_partial_junit_file_after_timeout() {
    let (tree, src, exe) = setup_mapped_project("barrier-timeout-cleanup");
    let show_only = serde_json::json!({
        "tests": [{"name": "Math.Adds", "command": [exe.to_string_lossy()]}]
    })
    .to_string();
    let runner = KeyedBarrierRunner::new(BTreeMap::from([
        (
            "build",
            ScriptedStep {
                output: ProcessOutput {
                    exit_code: Some(0),
                    ..ProcessOutput::default()
                },
                junit_xml: None,
            },
        ),
        (
            "inspect",
            ScriptedStep {
                output: ProcessOutput {
                    exit_code: Some(0),
                    stdout: show_only,
                    ..ProcessOutput::default()
                },
                junit_xml: None,
            },
        ),
        (
            "run",
            ScriptedStep {
                output: ProcessOutput {
                    exit_code: None,
                    timed_out: true,
                    ..ProcessOutput::default()
                },
                junit_xml: Some("<testsuite tests=\"1\"><testcase name=\"Math.Adds\">".into()),
            },
        ),
    ]));
    let detector = injected_detector();
    let locator = FsLocator::with_home(None);

    let verdict = run_session(&locator, &detector, &runner, vec![src], &tree.0);
    let run_args = runner.args_for(2);
    let junit_path = PathBuf::from(junit_arg(&run_args).unwrap());

    assert!(matches!(
        verdict,
        Verdict::Degraded(ref msg) if msg.contains("timed out")
    ));
    assert!(
        !junit_path.exists(),
        "partial JUnit file must be cleaned up on timeout"
    );
}

#[cfg(unix)]
mod real_cmake {
    use std::process::Command;

    use hookah_adapters::process::ProcessRunner;

    use super::*;

    fn has_real_cmake_toolchain() -> bool {
        let has_cmake = Command::new("cmake")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        let has_ctest = Command::new("ctest")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        let has_cxx = ["c++", "clang++", "g++"].iter().any(|cc| {
            Command::new(cc)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        });
        has_cmake && has_ctest && has_cxx
    }

    fn run_checked_cmake(root: &Path, args: &[&str]) {
        let out = Command::new("cmake")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap_or_else(|err| panic!("failed to launch cmake {args:?}: {err}"));
        assert!(
            out.status.success(),
            "cmake {args:?} failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }

    fn init_real_cmake_project(label: &str) -> (Tree, PathBuf, PathBuf) {
        let tree = Tree::new(label);
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.21)\n",
                "project(hookah_real_cpp LANGUAGES CXX)\n",
                "set(CMAKE_CXX_STANDARD 17)\n",
                "set(CMAKE_EXPORT_COMPILE_COMMANDS ON)\n",
                "enable_testing()\n",
                "add_executable(math_test src/math.cpp tests/math_test.cpp)\n",
                "add_test(NAME Math.Adds COMMAND math_test)\n",
            ),
        );
        let src = tree.write("src/math.cpp", "int add(int a, int b) { return a + b; }\n");
        tree.write(
            "tests/math_test.cpp",
            concat!(
                "#include <iostream>\n",
                "int add(int a, int b);\n",
                "int main() {\n",
                "  if (add(2, 2) != 4) { std::cerr << \"expected 4\\n\"; return 1; }\n",
                "  return 0;\n",
                "}\n",
            ),
        );
        let unmapped = tree.write("src/unmapped.cpp", "int noop() { return 0; }\n");
        tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["src/math.cpp"]
test_sources = ["tests/math_test.cpp"]
target = "math_test"
executable = "build/math_test"
names = ["Math.Adds"]
"#,
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "math_test"]);
        // Backdate initial build outputs so GNU Make (1-second mtime resolution on macOS) always
        // sees the subsequent edit as strictly newer for both compile and link steps.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3);
        for rel in [
            "build/math_test",
            "build/CMakeFiles/math_test.dir/src/math.cpp.o",
        ] {
            if let Ok(file) = fs::OpenOptions::new().write(true).open(tree.0.join(rel)) {
                let _ = file.set_modified(past);
            }
        }
        (tree, src, unmapped)
    }

    fn run_real_case(
        label: &str,
        new_src: Option<&str>,
        edit_unmapped: bool,
    ) -> hookah_application::usecases::request::CheckRun {
        let (tree, src, unmapped) = init_real_cmake_project(label);
        if let Some(code) = new_src {
            fs::write(&src, code).unwrap();
        }
        let target = if edit_unmapped { unmapped } else { src };
        let locator = FsLocator::with_home(None);
        let detector = Ecosystems::from_env();
        crate::run_session_detailed(&locator, &detector, &ProcessRunner, vec![target], &tree.0)
    }

    #[test]
    fn real_cmake_rebuilds_before_ctest_and_prevents_stale_green() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let run = run_real_case(
            "real-stale",
            Some("int add(int a, int b) { return a + b + 1; }\n"),
            false,
        );

        assert!(
            matches!(
                run.outcome.verdict,
                Verdict::Fail(ref r)
                    if r.findings().len() == 1
                        && r.findings()[0].rule.as_deref() == Some("ctest/Math.Adds")
                        && r.findings()[0].location.path == Path::new("tests/math_test.cpp")
            ),
            "unexpected run: {run:?}"
        );
    }

    #[test]
    fn real_cmake_build_failure_blocks_ctest_and_degrades() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let run = run_real_case(
            "real-build-err",
            Some("int add(int a, int b) { broken_syntax }\n"),
            false,
        );

        assert!(
            matches!(
                run.outcome.verdict,
                Verdict::Degraded(ref msg) if msg.contains("cmake-build")
            ),
            "unexpected run: {run:?}"
        );
    }

    #[test]
    fn real_cmake_unmapped_edit_runs_neither_build_nor_ctest() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let run = run_real_case("real-unmapped", None, true);

        assert_eq!(run.outcome.verdict, Verdict::Pass);
        assert!(
            run.checks
                .iter()
                .all(|check| check.kind != hookah_domain::toolchain::CheckKind::Test),
            "unexpected checks: {:?}",
            run.checks
        );
    }

    #[test]
    fn real_cmake_fixture_setup_and_cleanup_blocks_unmapped_fixture_execution() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let tree = Tree::new("real-fixture");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.21)\n",
                "project(hookah_fixture_cpp LANGUAGES CXX)\n",
                "enable_testing()\n",
                "add_executable(case_c src/case_c.cpp)\n",
                "add_executable(helper src/helper.cpp)\n",
                "add_test(NAME SetupHelper COMMAND helper)\n",
                "add_test(NAME CleanupHelper COMMAND helper)\n",
                "add_test(NAME CaseC COMMAND case_c)\n",
                "set_tests_properties(SetupHelper PROPERTIES FIXTURES_SETUP my_fix)\n",
                "set_tests_properties(CleanupHelper PROPERTIES FIXTURES_CLEANUP my_fix)\n",
                "set_tests_properties(CaseC PROPERTIES FIXTURES_REQUIRED my_fix)\n",
            ),
        );
        let src = tree.write("src/case_c.cpp", "int main() { return 0; }\n");
        tree.write("src/helper.cpp", "int main() { return 1; }\n");
        tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["src/case_c.cpp"]
target = "case_c"
names = ["CaseC"]
"#,
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "case_c"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "helper"]);

        let locator = FsLocator::with_home(None);
        let detector = Ecosystems::from_env();
        let run =
            crate::run_session_detailed(&locator, &detector, &ProcessRunner, vec![src], &tree.0);

        assert!(
            matches!(
                run.outcome.verdict,
                Verdict::Degraded(ref msg)
                    if msg.contains("SetupHelper") && msg.contains("CleanupHelper")
            ),
            "expected unmapped fixture setup/cleanup to be rejected before ctest runs, got: {run:?}"
        );
    }
}
