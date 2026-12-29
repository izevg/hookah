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
    let src = tree.write(
        "src/math.cpp",
        "int add(int a, int b) { return a + b + 1; }\n",
    );
    tree.write("tests/math_test.cpp", "int main() { return 1; }\n");
    let exe = tree.write("build/math_unit", "");
    tree.write(
        "build/CMakeCache.txt",
        &format!(
            "CMAKE_HOME_DIRECTORY:INTERNAL={}\nCMAKE_GENERATOR:INTERNAL=Ninja Multi-Config\n",
            tree.0.display()
        ),
    );
    tree.write(
        "build/build-Debug.ninja",
        concat!(
            "build math_unit: CXX_EXECUTABLE_LINKER__math_unit_Debug math.o\n",
            "build math_unit$:Debug: phony math_unit\n",
        ),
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

    #[test]
    fn real_cmake_rejects_makefile_helper_and_object_targets_without_stale_green() {
        if !has_real_cmake_toolchain() {
            return;
        }
        use hookah_application::ports::Ports;
        use hookah_application::usecases::check_session::CheckSession;
        use hookah_application::usecases::request::StopRequest;
        use hookah_domain::light::CheckPolicy;
        use hookah_domain::toolchain::CheckKind;

        let build_stale_project = |label: &str, target: &str| {
            let tree = Tree::new(label);
            tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.21)\n",
                    "project(stale_helper LANGUAGES CXX)\n",
                    "enable_testing()\n",
                    "add_executable(unit a.cpp)\n",
                    "add_test(NAME One COMMAND unit)\n",
                ),
            );
            let src = tree.write("a.cpp", "int main() { return 0; }\n");
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"{target}\"\nexecutable = \"build/unit\"\nnames = [\"One\"]\n"
                ),
            );
            run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
            run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
            let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3);
            for rel in ["build/unit", "build/CMakeFiles/unit.dir/a.cpp.o"] {
                if let Ok(file) = fs::OpenOptions::new().write(true).open(tree.0.join(rel)) {
                    let _ = file.set_modified(past);
                }
            }
            fs::write(&src, "int main() { return 1; }\n").unwrap();
            let locator = FsLocator::with_home(None);
            let detector = Ecosystems::from_env();
            let changes = crate::StaticChanges { files: vec![src] };
            let noop = crate::NoopPorts;
            let ports = Ports {
                locator: &locator,
                detector: &detector,
                runner: &ProcessRunner,
                changes: &changes,
                hasher: &noop,
                baselines: &noop,
                spawner: &noop,
                statuses: &noop,
                slop: &noop,
            };
            let mut strict = CheckPolicy::strict();
            strict.required_checks = vec![CheckKind::Test];
            CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
        };

        let helper_run = build_stale_project("stale-helper-rule", "cmake_check_build_system");
        let obj_run = build_stale_project("stale-obj-rule", "a.o");
        let real_run = build_stale_project("stale-real-unit", "unit");

        assert!(
            matches!(helper_run.outcome.verdict, Verdict::Fail(_)),
            "cmake_check_build_system must fail closed under strict policy: {helper_run:?}"
        );
        assert!(
            matches!(obj_run.outcome.verdict, Verdict::Fail(_)),
            "a.o object rule must fail closed under strict policy: {obj_run:?}"
        );
        assert!(
            matches!(
                real_run.outcome.verdict,
                Verdict::Fail(ref r) if r.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "concrete target unit must rebuild and expose failing One: {real_run:?}"
        );
    }

    #[test]
    fn real_ctest_preserves_failure_finding_when_sibling_test_is_disabled_under_both_policies() {
        if !has_real_cmake_toolchain() {
            return;
        }
        use hookah_application::ports::Ports;
        use hookah_application::usecases::check_session::CheckSession;
        use hookah_application::usecases::request::StopRequest;
        use hookah_domain::light::CheckPolicy;
        use hookah_domain::toolchain::CheckKind;
        use hookah_domain::verdict::CheckStatus;

        let tree = Tree::new("real-partial-fail");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.21)\n",
                "project(partial_fail LANGUAGES CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
                "add_test(NAME Two COMMAND unit)\n",
                "set_tests_properties(Two PROPERTIES DISABLED TRUE)\n",
            ),
        );
        let src = tree.write("a.cpp", "int main() { return 1; }\n");
        tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
test_sources = ["tests/unit_test.cpp"]
target = "unit"
executable = "build/unit"
names = ["One", "Two"]
"#,
        );
        tree.write("tests/unit_test.cpp", "// test source\n");
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        let locator = FsLocator::with_home(None);
        let detector = Ecosystems::from_env();
        let changes = crate::StaticChanges { files: vec![src] };
        let noop = crate::NoopPorts;
        let ports = Ports {
            locator: &locator,
            detector: &detector,
            runner: &ProcessRunner,
            changes: &changes,
            hasher: &noop,
            baselines: &noop,
            spawner: &noop,
            statuses: &noop,
            slop: &noop,
        };
        let assist = CheckSession::new(ports, 20)
            .run_detailed(&StopRequest::new(&tree.0), &CheckPolicy::assist());
        let mut strict_policy = CheckPolicy::strict();
        strict_policy.required_checks = vec![CheckKind::Test];
        let strict =
            CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict_policy);

        for (label, run) in [("assist", assist), ("strict", strict)] {
            assert!(
                matches!(
                    run.outcome.verdict,
                    Verdict::Fail(ref r) if r.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
                ),
                "{label}: real failure ctest/One must survive disabled sibling Two: {run:?}"
            );
            assert!(
                run.checks.iter().any(|c| c.status == CheckStatus::Skipped
                    && c.reason.as_deref().is_some_and(|r| r.contains("Two"))),
                "{label}: missing incomplete-coverage skipped record for Two: {:?}",
                run.checks
            );
        }
    }

    #[test]
    fn duplicate_equivalent_test_name_attributes_failure_to_selected_mapping_or_neutral() {
        let tree = Tree::new("dup-name-attr");
        tree.write("CMakeLists.txt", "project(dup)\n");
        let unrelated = tree.write("unrelated.cpp", "int u() { return 0; }\n");
        let a = tree.write("a.cpp", "int a() { return 1; }\n");
        let exe = tree.write("build/unit", "");
        tree.write(
            "build/CMakeCache.txt",
            &format!(
                "CMAKE_HOME_DIRECTORY:INTERNAL={}\nCMAKE_GENERATOR:INTERNAL=Ninja\n",
                tree.0.display()
            ),
        );
        tree.write(
            "build/build.ninja",
            "build unit: CXX_EXECUTABLE_LINKER__unit_ a.o\n",
        );
        tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["unrelated.cpp"]
test_sources = ["tests/other.cpp"]
target = "unit"
executable = "build/unit"
names = ["One"]
[[cpp.test]]
sources = ["a.cpp"]
test_sources = ["tests/relevant.cpp"]
target = "unit"
executable = "build/unit"
names = ["One"]
"#,
        );

        let make_runner = || {
            let show_only = serde_json::json!({
                "tests": [{"name": "One", "command": [exe.to_string_lossy()]}]
            })
            .to_string();
            KeyedBarrierRunner::new(BTreeMap::from([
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
                            r#"<testsuite tests="1" failures="1"><testcase name="One" status="fail"><failure message="Failed">assertion failed</failure></testcase></testsuite>"#
                                .into(),
                        ),
                    },
                ),
            ]))
        };

        let locator = FsLocator::with_home(None);
        let runner_single = make_runner();
        let det_single = injected_detector();
        let verdict_single = run_session(
            &locator,
            &det_single,
            &runner_single,
            vec![a.clone()],
            &tree.0,
        );
        assert!(runner_single.args_for(0).contains(&"unit".to_owned()));
        assert!(matches!(
            verdict_single,
            Verdict::Fail(ref r)
                if r.findings().len() == 1
                    && r.findings()[0].location.path == Path::new("tests/relevant.cpp")
        ));

        let runner_both = make_runner();
        let det_both = injected_detector();
        let verdict_both = run_session(
            &locator,
            &det_both,
            &runner_both,
            vec![unrelated, a],
            &tree.0,
        );
        assert!(matches!(
            verdict_both,
            Verdict::Fail(ref r)
                if r.findings().len() == 1 && r.findings()[0].location.path == Path::new(".")
        ));
    }

    fn has_ninja() -> bool {
        Command::new("ninja")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn run_strict_test_session(
        tree: &Tree,
        changed: Vec<PathBuf>,
        require_test: bool,
    ) -> hookah_application::usecases::request::CheckRun {
        use hookah_application::ports::Ports;
        use hookah_application::usecases::check_session::CheckSession;
        use hookah_application::usecases::request::StopRequest;
        use hookah_domain::light::CheckPolicy;
        use hookah_domain::toolchain::CheckKind;

        let locator = FsLocator::with_home(None);
        let detector = Ecosystems::from_env();
        let changes = crate::StaticChanges { files: changed };
        let noop = crate::NoopPorts;
        let ports = Ports {
            locator: &locator,
            detector: &detector,
            runner: &ProcessRunner,
            changes: &changes,
            hasher: &noop,
            baselines: &noop,
            spawner: &noop,
            statuses: &noop,
            slop: &noop,
        };
        let mut strict = CheckPolicy::strict();
        if require_test {
            strict.required_checks = vec![CheckKind::Test];
        }
        CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
    }

    #[test]
    fn real_ninja_rejects_unrelated_executable_and_noop_custom_target() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }
        let build_ninja_case = |label: &str, target: &str| {
            let tree = Tree::new(label);
            tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.21)\n",
                    "project(ninja_stale LANGUAGES CXX)\n",
                    "enable_testing()\n",
                    "add_executable(unit a.cpp)\n",
                    "add_executable(other b.cpp)\n",
                    "add_custom_target(noop)\n",
                    "add_test(NAME One COMMAND unit)\n",
                ),
            );
            let src = tree.write("a.cpp", "int main() { return 0; }\n");
            tree.write("b.cpp", "int main() { return 0; }\n");
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"{target}\"\nexecutable = \"build/unit\"\nnames = [\"One\"]\n"
                ),
            );
            run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
            run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
            let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3);
            for rel in ["build/unit", "build/CMakeFiles/unit.dir/a.cpp.o"] {
                if let Ok(file) = fs::OpenOptions::new().write(true).open(tree.0.join(rel)) {
                    let _ = file.set_modified(past);
                }
            }
            fs::write(&src, "int main() { return 1; }\n").unwrap();
            run_strict_test_session(&tree, vec![src], true)
        };

        let other_run = build_ninja_case("r3-b3-other", "other");
        let noop_run = build_ninja_case("r3-b3-noop", "noop");
        let unit_run = build_ninja_case("r3-b3-unit", "unit");

        assert!(
            matches!(other_run.outcome.verdict, Verdict::Fail(_)),
            "Ninja target=other must fail verification against build/unit: {other_run:?}"
        );
        assert!(
            matches!(noop_run.outcome.verdict, Verdict::Fail(_)),
            "Ninja target=noop must fail verification against build/unit: {noop_run:?}"
        );
        assert!(
            matches!(
                unit_run.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "Ninja target=unit must rebuild and expose ctest/One failure: {unit_run:?}"
        );
    }

    #[test]
    fn real_makefiles_validates_every_executable_for_shared_target_in_both_orders() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let run_shared = |label: &str, toml: &str| {
            let tree = Tree::new(label);
            tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.21)\n",
                    "project(shared_tgt LANGUAGES CXX)\n",
                    "enable_testing()\n",
                    "add_executable(unit a.cpp)\n",
                    "add_executable(other b.cpp)\n",
                    "add_test(NAME One COMMAND unit)\n",
                    "add_test(NAME Other COMMAND other)\n",
                ),
            );
            let src = tree.write("a.cpp", "int main() { return 0; }\n");
            tree.write("b.cpp", "int main() { return 0; }\n");
            tree.write(".hookah.toml", toml);
            run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
            run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
            run_checked_cmake(&tree.0, &["--build", "build", "--target", "other"]);
            let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3);
            for rel in ["build/unit", "build/CMakeFiles/unit.dir/a.cpp.o"] {
                if let Ok(file) = fs::OpenOptions::new().write(true).open(tree.0.join(rel)) {
                    let _ = file.set_modified(past);
                }
            }
            fs::write(&src, "int main() { return 1; }\n").unwrap();
            run_strict_test_session(&tree, vec![src], true)
        };

        let other_first = r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "other"
executable = "build/other"
names = ["Other"]
[[cpp.test]]
sources = ["a.cpp"]
target = "other"
executable = "build/unit"
names = ["One"]
"#;
        let one_first = r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "other"
executable = "build/unit"
names = ["One"]
[[cpp.test]]
sources = ["a.cpp"]
target = "other"
executable = "build/other"
names = ["Other"]
"#;
        let none_first = r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "other"
names = ["Other"]
[[cpp.test]]
sources = ["a.cpp"]
target = "other"
executable = "build/unit"
names = ["One"]
"#;

        for (label, toml) in [
            ("r3-b4-other-first", other_first),
            ("r3-b4-one-first", one_first),
            ("r3-b4-none-first", none_first),
        ] {
            let run = run_shared(label, toml);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "{label}: shared target with mismatched executable must fail closed: {run:?}"
            );
            assert!(
                run.checks.iter().any(|c| c
                    .reason
                    .as_deref()
                    .is_some_and(|r| r.contains("instead of mapped executable"))),
                "{label}: expected artifact mismatch error, got: {:?}",
                run.checks
            );
        }
    }

    #[test]
    fn strict_stop_with_default_required_checks_fails_on_all_invalid_ctest_mappings() {
        use hookah_domain::toolchain::CheckKind;
        use hookah_domain::verdict::CheckStatus;

        let invalid = Tree::new("r3-m1-invalid");
        invalid.write("CMakeLists.txt", "project(m1_invalid)\n");
        let a = invalid.write("a.cpp", "int main() { return 0; }\n");
        invalid.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "a.o"
names = ["One"]
"#,
        );
        let invalid_run = run_strict_test_session(&invalid, vec![a], false);
        assert!(
            matches!(invalid_run.outcome.verdict, Verdict::Fail(_)),
            "strict mode with default required_checks=[] must fail on all-invalid ctest mappings: {invalid_run:?}"
        );
        assert!(
            invalid_run.checks.iter().any(|c| {
                c.kind == CheckKind::Test
                    && c.tool == "ctest"
                    && c.status == CheckStatus::Skipped
                    && c.scope == vec!["a.cpp".to_owned()]
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("invalid cpp.test.target"))
            }),
            "expected preserved scoped ctest skipped check record: {:?}",
            invalid_run.checks
        );

        let unrelated = Tree::new("r3-m1-unrelated");
        unrelated.write("CMakeLists.txt", "project(m1_valid)\n");
        let other = unrelated.write("other.cpp", "int other() { return 0; }\n");
        unrelated.write("a.cpp", "int main() { return 0; }\n");
        unrelated.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "unit"
names = ["One"]
"#,
        );
        let unrelated_run = run_strict_test_session(&unrelated, vec![other], false);
        assert_eq!(
            unrelated_run.outcome.verdict,
            Verdict::Pass,
            "unrelated edit on valid project must stay silent: {unrelated_run:?}"
        );
        assert!(
            unrelated_run
                .checks
                .iter()
                .all(|c| c.kind != CheckKind::Test),
            "unrelated edit must not emit test records: {:?}",
            unrelated_run.checks
        );
    }

    #[test]
    fn real_cmake_accepts_executable_path_with_spaces_in_makefiles_and_ninja() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let mut generators = vec!["Unix Makefiles"];
        if has_ninja() {
            generators.push("Ninja");
        }
        for generator in generators {
            let slug = generator.replace(' ', "-").to_ascii_lowercase();
            let tree = Tree::new(&format!("r3-m11-{slug}"));
            tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.21)\n",
                    "project(space_bin LANGUAGES CXX)\n",
                    "enable_testing()\n",
                    "add_executable(unit a.cpp)\n",
                    "set_target_properties(unit PROPERTIES RUNTIME_OUTPUT_DIRECTORY \"${CMAKE_BINARY_DIR}/my bin\")\n",
                    "add_test(NAME One COMMAND unit)\n",
                ),
            );
            let src = tree.write("a.cpp", "int main() { return 1; }\n");
            tree.write(
                ".hookah.toml",
                r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "unit"
executable = "build/my bin/unit"
names = ["One"]
"#,
            );
            run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", generator]);

            let run = run_strict_test_session(&tree, vec![src], true);

            assert!(
                matches!(
                    run.outcome.verdict,
                    Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
                ),
                "{generator}: executable path with spaces must pass barrier and expose ctest/One: {run:?}"
            );
        }
    }

    #[test]
    fn real_cmake_accepts_user_target_cmake_tests_and_rejects_cmake_check_build_system() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let tree = Tree::new("r3-m12-cmake-tests");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.21)\n",
                "project(cmake_prefix LANGUAGES CXX)\n",
                "enable_testing()\n",
                "add_executable(cmake_tests a.cpp)\n",
                "add_test(NAME Valid COMMAND cmake_tests)\n",
            ),
        );
        let src = tree.write("a.cpp", "int main() { return 1; }\n");
        tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "cmake_tests"
executable = "build/cmake_tests"
names = ["Valid"]
"#,
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);

        let valid_run = run_strict_test_session(&tree, vec![src.clone()], true);
        assert!(
            matches!(
                valid_run.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/Valid"))
            ),
            "legitimate target cmake_tests must build and expose ctest/Valid: {valid_run:?}"
        );

        tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "cmake_check_build_system"
executable = "build/cmake_tests"
names = ["Valid"]
"#,
        );
        let housekeeping_run = run_strict_test_session(&tree, vec![src], false);
        assert!(
            matches!(housekeeping_run.outcome.verdict, Verdict::Fail(_)),
            "cmake_check_build_system must remain rejected: {housekeeping_run:?}"
        );
    }

    #[test]
    fn real_ninja_rejects_phony_dependency_pointing_to_input_only_stale_file() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }
        // Negative control: stale build/unit with alias DEPENDS "${CMAKE_BINARY_DIR}/unit" and no producer.
        let stale = Tree::new("r4-b1-ninja-stale-phony");
        stale.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.21)\n",
                "project(ninja_phony LANGUAGES CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp)\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        let src = stale.write("a.cpp", "int main() { return 0; }\n");
        run_checked_cmake(&stale.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
        run_checked_cmake(&stale.0, &["--build", "build", "--target", "unit"]);
        assert!(stale.0.join("build/unit").is_file());

        stale.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.21)\n",
                "project(ninja_phony LANGUAGES CXX)\n",
                "enable_testing()\n",
                "add_custom_target(alias DEPENDS \"${CMAKE_BINARY_DIR}/unit\")\n",
                "add_executable(replacement a.cpp)\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        run_checked_cmake(&stale.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
        fs::write(&src, "int main() { return 1; }\n").unwrap();
        stale.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "alias"
executable = "build/unit"
names = ["One"]
"#,
        );
        let stale_run = run_strict_test_session(&stale, vec![src], true);
        assert!(
            matches!(stale_run.outcome.verdict, Verdict::Fail(_)),
            "R4-B1: phony alias depending on input-only stale unit must fail closed: {stale_run:?}"
        );
        assert!(
            stale_run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("no concrete Ninja producing rule"))
            }),
            "R4-B1: expected concrete producing rule rejection, got: {:?}",
            stale_run.checks
        );

        // Positive control: genuine alias depending on concrete linker target unit still rebuilds and runs.
        let genuine = Tree::new("r4-b1-ninja-genuine-alias");
        genuine.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.21)\n",
                "project(ninja_genuine LANGUAGES CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp)\n",
                "add_custom_target(alias DEPENDS unit)\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        let g_src = genuine.write("a.cpp", "int main() { return 1; }\n");
        genuine.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "alias"
executable = "build/unit"
names = ["One"]
"#,
        );
        run_checked_cmake(&genuine.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
        let genuine_run = run_strict_test_session(&genuine, vec![g_src], true);
        assert!(
            matches!(
                genuine_run.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R4-B1: genuine alias to concrete linker target must rebuild and expose ctest/One: {genuine_run:?}"
        );
    }

    #[test]
    fn real_makefiles_rejects_phony_utility_target_masquerading_as_executable() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let tree = Tree::new("r4-b2-make-phony");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.21)\n",
                "project(make_phony LANGUAGES CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp)\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        let src = tree.write("a.cpp", "int main() { return 0; }\n");
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
        assert!(tree.0.join("build/unit").is_file());

        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.21)\n",
                "project(make_phony LANGUAGES CXX)\n",
                "enable_testing()\n",
                "add_custom_target(unit)\n",
                "add_executable(replacement a.cpp)\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        fs::write(&src, "int main() { return 1; }\n").unwrap();
        tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "unit"
executable = "build/unit"
names = ["One"]
"#,
        );

        let run = run_strict_test_session(&tree, vec![src], true);

        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R4-B2: phony Makefile custom target must never run stale build/unit: {run:?}"
        );
        assert!(
            run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("no verifiable non-phony artifact"))
            }),
            "R4-B2: expected non-phony artifact rejection, got: {:?}",
            run.checks
        );
    }

    #[test]
    fn real_cmake_regeneration_during_build_rejects_output_name_drift_on_ninja_and_make() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let mut generators = vec!["Unix Makefiles"];
        if has_ninja() {
            generators.push("Ninja");
        }
        for generator in generators {
            let slug = generator.replace(' ', "-").to_ascii_lowercase();
            let tree = Tree::new(&format!("r4-b3-regen-{slug}"));
            let cmake_path = tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.21)\n",
                    "project(regen_drift LANGUAGES CXX)\n",
                    "enable_testing()\n",
                    "add_executable(unit a.cpp)\n",
                    "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
                ),
            );
            let src = tree.write("a.cpp", "int main() { return 0; }\n");
            tree.write(
                ".hookah.toml",
                r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "unit"
executable = "build/unit"
names = ["One"]
"#,
            );
            run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", generator]);
            run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

            // Backdate generated build files so Make/Ninja always detect the CMakeLists.txt edit.
            let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3);
            for rel in [
                "build/unit",
                "build/CMakeCache.txt",
                "build/Makefile",
                "build/build.ninja",
                "build/CMakeFiles/unit.dir/build.make",
                "build/CMakeFiles/unit.dir/a.cpp.o",
            ] {
                if let Ok(file) = fs::OpenOptions::new().write(true).open(tree.0.join(rel)) {
                    let _ = file.set_modified(past);
                }
            }

            // Edit source to fail and change OUTPUT_NAME without manual reconfigure.
            fs::write(&src, "int main() { return 1; }\n").unwrap();
            fs::write(
                &cmake_path,
                concat!(
                    "cmake_minimum_required(VERSION 3.21)\n",
                    "project(regen_drift LANGUAGES CXX)\n",
                    "enable_testing()\n",
                    "add_executable(unit a.cpp)\n",
                    "set_target_properties(unit PROPERTIES OUTPUT_NAME replacement)\n",
                    "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
                ),
            )
            .unwrap();

            let first_run = run_strict_test_session(&tree, vec![src], true);

            assert!(
                matches!(first_run.outcome.verdict, Verdict::Fail(_)),
                "R4-B3 ({generator}): first strict check after OUTPUT_NAME change must fail closed: {first_run:?}"
            );
            assert!(
                first_run.checks.iter().any(|c| {
                    c.status == hookah_domain::verdict::CheckStatus::Error
                        && c.reason
                            .as_deref()
                            .is_some_and(|r| r.contains("instead of mapped executable"))
                }),
                "R4-B3 ({generator}): expected post-build artifact mismatch rejection, got: {:?}",
                first_run.checks
            );
        }
    }

    #[test]
    fn strict_stop_with_default_required_checks_handles_partially_invalid_and_malformed_ctest_configs()
     {
        use hookah_domain::toolchain::CheckKind;
        use hookah_domain::verdict::CheckStatus;

        // 1. Invalid a.o mapping for a.cpp + unrelated valid b.cpp mapping.
        let mixed = Tree::new("r4-m1-mixed");
        mixed.write("CMakeLists.txt", "project(m1_mixed)\n");
        let a_mixed = mixed.write("a.cpp", "int main() { return 0; }\n");
        mixed.write("b.cpp", "int b() { return 0; }\n");
        mixed.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "a.o"
names = ["One"]
[[cpp.test]]
sources = ["b.cpp"]
target = "unit_b"
names = ["Two"]
"#,
        );
        let mixed_run = run_strict_test_session(&mixed, vec![a_mixed], false);
        assert!(
            matches!(mixed_run.outcome.verdict, Verdict::Fail(_)),
            "R4-M1 case 1: invalid mapping alongside valid sibling must fail strict mode: {mixed_run:?}"
        );
        assert!(
            mixed_run.checks.iter().any(|c| {
                c.kind == CheckKind::Test && c.tool == "ctest" && c.status == CheckStatus::Skipped
            }),
            "R4-M1 case 1: expected skipped ctest record, got: {:?}",
            mixed_run.checks
        );

        // 2. Single mapping with empty names = [""].
        let empty_names = Tree::new("r4-m1-empty-names");
        empty_names.write("CMakeLists.txt", "project(m1_empty_names)\n");
        let a_empty = empty_names.write("a.cpp", "int main() { return 0; }\n");
        empty_names.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "unit"
names = [""]
"#,
        );
        let empty_names_run = run_strict_test_session(&empty_names, vec![a_empty], false);
        assert!(
            matches!(empty_names_run.outcome.verdict, Verdict::Fail(_)),
            "R4-M1 case 2: names = [\"\"] must fail strict mode: {empty_names_run:?}"
        );
        assert!(
            empty_names_run.checks.iter().any(|c| {
                c.kind == CheckKind::Test && c.tool == "ctest" && c.status == CheckStatus::Skipped
            }),
            "R4-M1 case 2: expected skipped ctest record, got: {:?}",
            empty_names_run.checks
        );

        // 3. Non-table entry test = ["not-a-table"].
        let bad_table = Tree::new("r4-m1-not-a-table");
        bad_table.write("CMakeLists.txt", "project(m1_bad_table)\n");
        let a_bad = bad_table.write("a.cpp", "int main() { return 0; }\n");
        bad_table.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\ntest = [\"not-a-table\"]\n",
        );
        let bad_table_run = run_strict_test_session(&bad_table, vec![a_bad], false);
        assert!(
            matches!(bad_table_run.outcome.verdict, Verdict::Fail(_)),
            "R4-M1 case 3: test = [\"not-a-table\"] must fail strict mode: {bad_table_run:?}"
        );
        assert!(
            bad_table_run.checks.iter().any(|c| {
                c.kind == CheckKind::Test && c.tool == "ctest" && c.status == CheckStatus::Skipped
            }),
            "R4-M1 case 3: expected skipped ctest record, got: {:?}",
            bad_table_run.checks
        );

        // 4. Control: valid unrelated mapping stays completely silent on unrelated edit.
        let control = Tree::new("r4-m1-control");
        control.write("CMakeLists.txt", "project(m1_ctrl)\n");
        let a_ctrl = control.write("a.cpp", "int main() { return 0; }\n");
        control.write("b.cpp", "int b() { return 0; }\n");
        control.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["b.cpp"]
target = "unit_b"
names = ["Two"]
"#,
        );
        let ctrl_run = run_strict_test_session(&control, vec![a_ctrl], false);
        assert_eq!(ctrl_run.outcome.verdict, Verdict::Pass);
        assert!(
            ctrl_run.checks.iter().all(|c| c.kind != CheckKind::Test),
            "R4-M1 control: valid unrelated mapping must emit no test records: {:?}",
            ctrl_run.checks
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_ninja_traversal_ignores_filesystem_symlink_to_independent_target() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }
        use std::os::unix::fs::symlink;

        let tree = Tree::new("r5-b1-ninja-symlink");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r5_b1 CXX)\n",
                "add_executable(unit a.cpp)\n",
                "enable_testing()\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        let src = tree.write("a.cpp", "int main() { return 0; }\n");
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        // Create build/link -> unit and add an alias target depending on build/link.
        symlink(tree.0.join("build/unit"), tree.0.join("build/link")).unwrap();
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r5_b1 CXX)\n",
                "add_executable(unit a.cpp)\n",
                "add_custom_target(alias DEPENDS \"${CMAKE_BINARY_DIR}/link\")\n",
                "enable_testing()\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);

        // Backdate build/unit and break a.cpp so stale unit returns 0 while rebuilt unit returns 1.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3);
        for rel in ["build/unit", "build/CMakeFiles/unit.dir/a.cpp.o"] {
            if let Ok(file) = fs::OpenOptions::new().write(true).open(tree.0.join(rel)) {
                let _ = file.set_modified(past);
            }
        }
        tree.write("a.cpp", "int main() { return 1; }\n");

        // 1. target = "alias", executable = "build/unit" MUST be rejected without running stale unit.
        tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "alias"
executable = "build/unit"
names = ["One"]
"#,
        );
        let rejected = run_strict_test_session(&tree, vec![src.clone()], true);
        assert!(
            matches!(rejected.outcome.verdict, Verdict::Fail(_)),
            "R5-B1: symlink dependency alias must fail closed: {rejected:?}"
        );
        assert!(
            rejected
                .checks
                .iter()
                .any(|c| c.status == hookah_domain::verdict::CheckStatus::Error),
            "R5-B1: expected Error check status for symlink alias, got: {:?}",
            rejected.checks
        );

        // 2. Control: target = "unit" rebuilds unit and exposes ctest/One failure.
        tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "unit"
executable = "build/unit"
names = ["One"]
"#,
        );
        let rebuilt = run_strict_test_session(&tree, vec![src], true);
        assert!(
            matches!(
                rebuilt.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R5-B1 control: real unit target must rebuild and fail ctest/One: {rebuilt:?}"
        );
    }

    #[test]
    fn real_cmake_omitted_executable_verifies_registered_artifact_on_ninja_and_make() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let mut generators = vec![("Unix Makefiles", "make")];
        if has_ninja() {
            generators.push(("Ninja", "ninja"));
        }

        for (generator, slug) in generators {
            // Part A: Stale custom utility target with omitted executable must fail closed.
            let stale_tree = Tree::new(&format!("r5-b2-stale-{slug}"));
            stale_tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.16)\n",
                    "project(r5_b2_stale CXX)\n",
                    "add_executable(unit a.cpp)\n",
                    "add_custom_target(alias)\n",
                    "enable_testing()\n",
                    "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
                ),
            );
            let stale_src = stale_tree.write("a.cpp", "int main() { return 0; }\n");
            run_checked_cmake(&stale_tree.0, &["-S", ".", "-B", "build", "-G", generator]);
            run_checked_cmake(&stale_tree.0, &["--build", "build", "--target", "unit"]);
            stale_tree.write("a.cpp", "int main() { return 1; }\n");
            stale_tree.write(
                ".hookah.toml",
                r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "alias"
names = ["One"]
"#,
            );
            let stale_run = run_strict_test_session(&stale_tree, vec![stale_src], true);
            assert!(
                matches!(stale_run.outcome.verdict, Verdict::Fail(_)),
                "R5-B2 ({generator}): omitted executable on custom utility target must fail closed: {stale_run:?}"
            );
            assert!(
                stale_run
                    .checks
                    .iter()
                    .any(|c| c.status == hookah_domain::verdict::CheckStatus::Error),
                "R5-B2 ({generator}): expected incomplete/error status before CTest, got: {:?}",
                stale_run.checks
            );

            // Part B: OUTPUT_NAME replacement drift without reconfiguring AND omitted executable
            // must fail closed on the FIRST check.
            let drift_tree = Tree::new(&format!("r5-b2-drift-{slug}"));
            let cmake_path = drift_tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.16)\n",
                    "project(r5_b2_drift CXX)\n",
                    "add_executable(unit a.cpp)\n",
                    "enable_testing()\n",
                    "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
                ),
            );
            let drift_src = drift_tree.write("a.cpp", "int main() { return 0; }\n");
            run_checked_cmake(&drift_tree.0, &["-S", ".", "-B", "build", "-G", generator]);
            run_checked_cmake(&drift_tree.0, &["--build", "build", "--target", "unit"]);

            // Backdate generated build files so Make/Ninja always detect the CMakeLists.txt edit.
            let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3);
            for rel in [
                "build/unit",
                "build/CMakeCache.txt",
                "build/Makefile",
                "build/build.ninja",
                "build/CMakeFiles/unit.dir/build.make",
                "build/CMakeFiles/unit.dir/a.cpp.o",
            ] {
                if let Ok(file) = fs::OpenOptions::new()
                    .write(true)
                    .open(drift_tree.0.join(rel))
                {
                    let _ = file.set_modified(past);
                }
            }
            fs::write(&drift_src, "int main() { return 1; }\n").unwrap();
            fs::write(
                &cmake_path,
                concat!(
                    "cmake_minimum_required(VERSION 3.16)\n",
                    "project(r5_b2_drift CXX)\n",
                    "add_executable(unit a.cpp)\n",
                    "set_target_properties(unit PROPERTIES OUTPUT_NAME replacement)\n",
                    "enable_testing()\n",
                    "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
                ),
            )
            .unwrap();
            drift_tree.write(
                ".hookah.toml",
                r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "unit"
names = ["One"]
"#,
            );
            let drift_run = run_strict_test_session(&drift_tree, vec![drift_src], true);
            assert!(
                matches!(drift_run.outcome.verdict, Verdict::Fail(_)),
                "R5-B2 ({generator}): omitted executable with OUTPUT_NAME drift must fail closed: {drift_run:?}"
            );
            assert!(
                drift_run.checks.iter().any(|c| {
                    c.status == hookah_domain::verdict::CheckStatus::Error
                        && c.reason
                            .as_deref()
                            .is_some_and(|r| r.contains("instead of mapped executable"))
                }),
                "R5-B2 ({generator}): expected artifact mismatch rejection, got: {:?}",
                drift_run.checks
            );
        }
    }

    #[test]
    fn real_makefiles_accepts_subdirectory_target_and_dot_prefixed_output_dir() {
        if !has_real_cmake_toolchain() {
            return;
        }

        // R5-M1: add_subdirectory(tests) defining add_executable(unit ../a.cpp) mapped to build/tests/unit.
        let sub_tree = Tree::new("r5-m1-subdir-make");
        sub_tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r5_m1 CXX)\n",
                "enable_testing()\n",
                "add_subdirectory(tests)\n",
            ),
        );
        sub_tree.write(
            "tests/CMakeLists.txt",
            concat!(
                "add_executable(unit ../a.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        let sub_src = sub_tree.write("a.cpp", "int main() { return 0; }\n");
        sub_tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "unit"
executable = "build/tests/unit"
names = ["One"]
"#,
        );
        run_checked_cmake(
            &sub_tree.0,
            &["-S", ".", "-B", "build", "-G", "Unix Makefiles"],
        );
        let sub_pass = run_strict_test_session(&sub_tree, vec![sub_src.clone()], true);
        assert_eq!(
            sub_pass.outcome.verdict,
            Verdict::Pass,
            "R5-M1: subdirectory Makefiles target must pass when test passes: {sub_pass:?}"
        );
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3);
        for rel in [
            "build/tests/unit",
            "build/tests/CMakeFiles/unit.dir/__/a.cpp.o",
        ] {
            if let Ok(file) = fs::OpenOptions::new()
                .write(true)
                .open(sub_tree.0.join(rel))
            {
                let _ = file.set_modified(past);
            }
        }
        sub_tree.write("a.cpp", "int main() { return 1; }\n");
        let sub_fail = run_strict_test_session(&sub_tree, vec![sub_src], true);
        assert!(
            matches!(
                sub_fail.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R5-M1: subdirectory Makefiles target must expose ctest/One failure: {sub_fail:?}"
        );

        // R5-M2: RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/.bin" mapped to build/.bin/unit.
        let dot_tree = Tree::new("r5-m2-dotbin-make");
        dot_tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r5_m2 CXX)\n",
                "add_executable(unit a.cpp)\n",
                "set_target_properties(unit PROPERTIES RUNTIME_OUTPUT_DIRECTORY \"${CMAKE_BINARY_DIR}/.bin\")\n",
                "enable_testing()\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        let dot_src = dot_tree.write("a.cpp", "int main() { return 0; }\n");
        dot_tree.write(
            ".hookah.toml",
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["a.cpp"]
target = "unit"
executable = "build/.bin/unit"
names = ["One"]
"#,
        );
        run_checked_cmake(
            &dot_tree.0,
            &["-S", ".", "-B", "build", "-G", "Unix Makefiles"],
        );
        let dot_pass = run_strict_test_session(&dot_tree, vec![dot_src.clone()], true);
        assert_eq!(
            dot_pass.outcome.verdict,
            Verdict::Pass,
            "R5-M2: dot-prefixed Makefiles output path must pass: {dot_pass:?}"
        );
        for rel in ["build/.bin/unit", "build/CMakeFiles/unit.dir/a.cpp.o"] {
            if let Ok(file) = fs::OpenOptions::new()
                .write(true)
                .open(dot_tree.0.join(rel))
            {
                let _ = file.set_modified(past);
            }
        }
        dot_tree.write("a.cpp", "int main() { return 1; }\n");
        let dot_fail = run_strict_test_session(&dot_tree, vec![dot_src], true);
        assert!(
            matches!(
                dot_fail.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R5-M2: dot-prefixed Makefiles output path must expose ctest/One failure: {dot_fail:?}"
        );
    }

    #[test]
    fn strict_stop_records_skipped_ctest_for_invalid_sources_selectors() {
        use hookah_domain::toolchain::CheckKind;
        use hookah_domain::verdict::CheckStatus;

        for (label, toml) in [
            (
                "r5-m3-string-solo",
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = \"a.cpp\"\ntarget = \"unit\"\nnames = [\"Two\"]\n",
            ),
            (
                "r5-m3-traversal-solo",
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"../a.cpp\"]\ntarget = \"unit\"\nnames = [\"Two\"]\n",
            ),
            (
                "r5-m3-string-beside-valid",
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"b.cpp\"]\ntarget = \"unit_b\"\nnames = [\"One\"]\n[[cpp.test]]\nsources = \"a.cpp\"\ntarget = \"unit\"\nnames = [\"Two\"]\n",
            ),
            (
                "r5-m3-traversal-beside-valid",
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"b.cpp\"]\ntarget = \"unit_b\"\nnames = [\"One\"]\n[[cpp.test]]\nsources = [\"../a.cpp\"]\ntarget = \"unit\"\nnames = [\"Two\"]\n",
            ),
        ] {
            let tree = Tree::new(label);
            tree.write("CMakeLists.txt", "project(r5m3)\n");
            let a = tree.write("a.cpp", "int main() { return 0; }\n");
            tree.write("b.cpp", "int b() { return 0; }\n");
            tree.write(".hookah.toml", toml);
            let run = run_strict_test_session(&tree, vec![a], false);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R5-M3 ({label}): invalid sources selector must fail strict mode: {run:?}"
            );
            assert!(
                run.checks.iter().any(|c| {
                    c.kind == CheckKind::Test
                        && c.tool == "ctest"
                        && c.status == CheckStatus::Skipped
                }),
                "R5-M3 ({label}): expected skipped ctest check record, got: {:?}",
                run.checks
            );
        }

        // Control: editing unrelated c.cpp when string selector is scoped to a.cpp stays silent.
        let scoped = Tree::new("r5-m3-scoped-control");
        scoped.write("CMakeLists.txt", "project(r5m3_ctrl)\n");
        scoped.write("a.cpp", "int a() { return 0; }\n");
        scoped.write("b.cpp", "int b() { return 0; }\n");
        let c = scoped.write("c.cpp", "int c() { return 0; }\n");
        scoped.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"b.cpp\"]\ntarget = \"unit_b\"\nnames = [\"One\"]\n[[cpp.test]]\nsources = \"a.cpp\"\ntarget = \"unit\"\nnames = [\"Two\"]\n",
        );
        let scoped_run = run_strict_test_session(&scoped, vec![c], false);
        assert_eq!(
            scoped_run.outcome.verdict,
            Verdict::Pass,
            "R5-M3 control: unrelated edit must stay silent: {scoped_run:?}"
        );
        assert!(
            scoped_run.checks.iter().all(|c| c.kind != CheckKind::Test),
            "R5-M3 control: expected no test records on unrelated edit: {:?}",
            scoped_run.checks
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_ninja_rejects_build_root_symlink_absolute_depends_alias() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }
        use std::os::unix::fs::symlink;

        let tree = Tree::new("r6-b1-build-symlink");
        fs::create_dir_all(tree.0.join("physical")).unwrap();
        symlink("physical", tree.0.join("build")).unwrap();
        let physical_unit = tree.0.join("physical").join("unit");
        tree.write(
            "CMakeLists.txt",
            &format!(
                concat!(
                    "cmake_minimum_required(VERSION 3.16)\n",
                    "project(r6_b1 CXX)\n",
                    "add_executable(unit a.cpp)\n",
                    "add_custom_target(alias DEPENDS \"{}\")\n",
                    "enable_testing()\n",
                    "add_test(NAME One COMMAND \"${{CMAKE_BINARY_DIR}}/unit\")\n",
                ),
                physical_unit.display()
            ),
        );
        let src = tree.write("a.cpp", "int main() { return 0; }\n");
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3);
        for rel in ["physical/unit", "physical/CMakeFiles/unit.dir/a.cpp.o"] {
            if let Ok(file) = fs::OpenOptions::new().write(true).open(tree.0.join(rel)) {
                let _ = file.set_modified(past);
            }
        }
        tree.write("a.cpp", "int main() { return 1; }\n");

        // Both explicit executable and omitted executable MUST fail closed for target="alias".
        for (label, toml) in [
            (
                "explicit",
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"alias\"\nexecutable = \"build/unit\"\nnames = [\"One\"]\n",
            ),
            (
                "omitted",
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"alias\"\nnames = [\"One\"]\n",
            ),
        ] {
            tree.write(".hookah.toml", toml);
            let run = run_strict_test_session(&tree, vec![src.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R6-B1 ({label}): build-root symlink absolute DEPENDS alias must fail closed: {run:?}"
            );
            assert!(
                run.checks
                    .iter()
                    .any(|c| c.status == hookah_domain::verdict::CheckStatus::Error),
                "R6-B1 ({label}): expected Error check status before CTest, got: {:?}",
                run.checks
            );
        }

        // Control: mapping real target="unit" rebuilds unit and exposes ctest/One failure.
        tree.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\nexecutable = \"build/unit\"\nnames = [\"One\"]\n",
        );
        let rebuilt = run_strict_test_session(&tree, vec![src], true);
        assert!(
            matches!(
                rebuilt.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R6-B1 control: real target=unit must rebuild and fail ctest/One: {rebuilt:?}"
        );
    }

    #[test]
    fn real_cmake_dispatches_by_active_generator_and_rejects_missing_or_unsupported_graph() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }

        // Part A: Build with Unix Makefiles, delete only CMakeCache.txt, add OUTPUT_NAME
        // replacement, reconfigure same directory with Ninja (leaving stale build.make behind).
        let tree = Tree::new("r6-b2-make-to-ninja");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r6_b2 CXX)\n",
                "add_executable(unit a.cpp)\n",
                "enable_testing()\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        let src = tree.write("a.cpp", "int main() { return 0; }\n");
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
        assert!(
            tree.0
                .join("build/CMakeFiles/unit.dir/build.make")
                .is_file(),
            "expected stale build.make from Unix Makefiles"
        );

        fs::remove_file(tree.0.join("build/CMakeCache.txt")).unwrap();
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r6_b2 CXX)\n",
                "add_executable(unit a.cpp)\n",
                "set_target_properties(unit PROPERTIES OUTPUT_NAME replacement)\n",
                "enable_testing()\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
        tree.write("a.cpp", "int main() { return 1; }\n");

        for (label, toml) in [
            (
                "explicit",
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\nexecutable = \"build/unit\"\nnames = [\"One\"]\n",
            ),
            (
                "omitted",
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\nnames = [\"One\"]\n",
            ),
        ] {
            tree.write(".hookah.toml", toml);
            let run = run_strict_test_session(&tree, vec![src.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R6-B2 ({label}): stale build.make under active Ninja must fail closed: {run:?}"
            );
            assert!(
                run.checks.iter().any(|c| {
                    c.status == hookah_domain::verdict::CheckStatus::Error
                        && c.reason
                            .as_deref()
                            .is_some_and(|r| r.contains("instead of mapped executable"))
                }),
                "R6-B2 ({label}): expected Ninja artifact mismatch rejection, got: {:?}",
                run.checks
            );
        }

        // Part B: Unsupported generator (Xcode) or missing build graph must never pass.
        let unsupported = Tree::new("r6-b2-unsupported-gen");
        unsupported.write("CMakeLists.txt", "project(r6_b2_xcode)\n");
        let u_src = unsupported.write("a.cpp", "int main() { return 0; }\n");
        unsupported.write("build/Debug/unit", "");
        unsupported.write(
            "build/CMakeCache.txt",
            &format!(
                "CMAKE_HOME_DIRECTORY:INTERNAL={}\nCMAKE_GENERATOR:INTERNAL=Xcode\n",
                unsupported.0.display()
            ),
        );
        unsupported.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\nconfiguration = \"Debug\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\nexecutable = \"build/Debug/unit\"\nnames = [\"One\"]\n",
        );
        let u_run = run_strict_test_session(&unsupported, vec![u_src], true);
        assert!(
            matches!(u_run.outcome.verdict, Verdict::Fail(_)),
            "R6-B2: unsupported generator must fail closed: {u_run:?}"
        );
        assert!(
            u_run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("unsupported CMake generator"))
            }),
            "R6-B2: expected unsupported generator error, got: {:?}",
            u_run.checks
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_makefiles_rejects_same_second_stale_binary_for_subdir_and_dot_dir() {
        if !has_real_cmake_toolchain() {
            return;
        }
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        let set_mtime = |path: &Path, time: SystemTime| {
            let file = fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        };
        let backdate_dir_files = |dir: &Path, time: SystemTime| {
            let mut stack = vec![dir.to_path_buf()];
            while let Some(cur) = stack.pop() {
                if let Ok(entries) = fs::read_dir(&cur) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_dir() {
                            stack.push(path);
                        } else if path.is_file()
                            && let Ok(file) = fs::OpenOptions::new().write(true).open(&path)
                        {
                            let _ = file.set_modified(time);
                        }
                    }
                }
            }
        };

        // Pick a whole second T two seconds in the past so T+0.1, T+0.3, T+0.8 share one second,
        // while CMakeLists.txt and generated build metadata sit earlier at T-1s.
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let base_sec = UNIX_EPOCH + Duration::from_secs(now_secs.saturating_sub(2));
        let t_earlier = base_sec - Duration::from_secs(1);
        let t_obj = base_sec + Duration::from_millis(100);
        let t_bin = base_sec + Duration::from_millis(300);
        let t_src = base_sec + Duration::from_millis(800);
        let t_later = base_sec + Duration::from_secs(2);

        // Layout 1: build/tests/unit via add_subdirectory(tests).
        let sub_tree = Tree::new("r6-b3-same-sec-subdir");
        sub_tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r6_b3_sub CXX)\n",
                "enable_testing()\n",
                "add_subdirectory(tests)\n",
            ),
        );
        sub_tree.write(
            "tests/CMakeLists.txt",
            concat!(
                "add_executable(unit ../a.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        let sub_src = sub_tree.write("a.cpp", "int main() { return 0; }\n");
        sub_tree.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\nexecutable = \"build/tests/unit\"\nnames = [\"One\"]\n",
        );
        run_checked_cmake(
            &sub_tree.0,
            &["-S", ".", "-B", "build", "-G", "Unix Makefiles"],
        );
        run_checked_cmake(&sub_tree.0, &["--build", "build", "--target", "unit"]);
        fs::write(&sub_src, "int main() { return 1; }\n").unwrap();
        backdate_dir_files(&sub_tree.0, t_earlier);
        let sub_obj = sub_tree
            .0
            .join("build/tests/CMakeFiles/unit.dir/__/a.cpp.o");
        let sub_bin = sub_tree.0.join("build/tests/unit");
        set_mtime(&sub_obj, t_obj);
        set_mtime(&sub_bin, t_bin);
        set_mtime(&sub_src, t_src);

        let sub_stale = run_strict_test_session(&sub_tree, vec![sub_src.clone()], true);
        let is_stale_or_rebuilt_failure =
            |run: &hookah_application::usecases::request::CheckRun| {
                let caught_stale = run.checks.iter().any(|c| {
                    c.status == hookah_domain::verdict::CheckStatus::Error
                        && c.reason
                            .as_deref()
                            .is_some_and(|r| r.contains("predates changed input"))
                });
                let caught_rebuilt_test = matches!(
                    run.outcome.verdict,
                    Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
                );
                caught_stale || caught_rebuilt_test
            };
        assert!(
            matches!(sub_stale.outcome.verdict, Verdict::Fail(_)),
            "R6-B3/R7-M2 (subdir): same-second Make run must never pass stale binary: {sub_stale:?}"
        );
        assert!(
            is_stale_or_rebuilt_failure(&sub_stale),
            "R6-B3/R7-M2 (subdir): expected stale rejection or real ctest/One failure, got: {:?}",
            sub_stale.checks
        );
        // Control: advancing only source timestamp to a later second rebuilds and fails ctest/One.
        set_mtime(&sub_src, t_later);
        let sub_rebuilt = run_strict_test_session(&sub_tree, vec![sub_src], true);
        assert!(
            matches!(
                sub_rebuilt.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R6-B3 (subdir control): later-second edit must rebuild and expose ctest/One: {sub_rebuilt:?}"
        );

        // Layout 2: build/.bin/unit via RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/.bin".
        let dot_tree = Tree::new("r6-b3-same-sec-dotbin");
        dot_tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r6_b3_dot CXX)\n",
                "add_executable(unit a.cpp)\n",
                "set_target_properties(unit PROPERTIES RUNTIME_OUTPUT_DIRECTORY \"${CMAKE_BINARY_DIR}/.bin\")\n",
                "enable_testing()\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        let dot_src = dot_tree.write("a.cpp", "int main() { return 0; }\n");
        dot_tree.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\nexecutable = \"build/.bin/unit\"\nnames = [\"One\"]\n",
        );
        run_checked_cmake(
            &dot_tree.0,
            &["-S", ".", "-B", "build", "-G", "Unix Makefiles"],
        );
        run_checked_cmake(&dot_tree.0, &["--build", "build", "--target", "unit"]);
        fs::write(&dot_src, "int main() { return 1; }\n").unwrap();
        backdate_dir_files(&dot_tree.0, t_earlier);
        let dot_obj = dot_tree.0.join("build/CMakeFiles/unit.dir/a.cpp.o");
        let dot_bin = dot_tree.0.join("build/.bin/unit");
        set_mtime(&dot_obj, t_obj);
        set_mtime(&dot_bin, t_bin);
        set_mtime(&dot_src, t_src);

        let dot_stale = run_strict_test_session(&dot_tree, vec![dot_src.clone()], true);
        assert!(
            matches!(dot_stale.outcome.verdict, Verdict::Fail(_)),
            "R6-B3/R7-M2 (dotbin): same-second Make run must never pass stale binary: {dot_stale:?}"
        );
        assert!(
            is_stale_or_rebuilt_failure(&dot_stale),
            "R6-B3/R7-M2 (dotbin): expected stale rejection or real ctest/One failure, got: {:?}",
            dot_stale.checks
        );
        set_mtime(&dot_src, t_later);
        let dot_rebuilt = run_strict_test_session(&dot_tree, vec![dot_src], true);
        assert!(
            matches!(
                dot_rebuilt.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R6-B3 (dotbin control): later-second edit must rebuild and expose ctest/One: {dot_rebuilt:?}"
        );
    }

    #[test]
    fn strict_stop_scopes_sole_invalid_selector_without_blocking_unrelated_edits() {
        use hookah_domain::toolchain::CheckKind;
        use hookah_domain::verdict::CheckStatus;

        for (label, sources_toml) in [
            ("r6-m1-string", "sources = \"z.cpp\""),
            ("r6-m1-int-elem", "sources = [\"z.cpp\", 42]"),
            (
                "r6-m1-traversal-elem",
                "sources = [\"z.cpp\", \"../bad.cpp\"]",
            ),
        ] {
            let tree = Tree::new(label);
            tree.write("CMakeLists.txt", "project(r6m1)\n");
            let a = tree.write("a.cpp", "int a() { return 0; }\n");
            let z = tree.write("z.cpp", "int z() { return 0; }\n");
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\n{sources_toml}\ntarget = \"unit\"\nnames = [\"One\"]\n"
                ),
            );

            // Unrelated a.cpp MUST pass silently with zero test records.
            let unrelated = run_strict_test_session(&tree, vec![a], false);
            assert_eq!(
                unrelated.outcome.verdict,
                Verdict::Pass,
                "R6-M1 ({label}): unrelated edit a.cpp must pass silently: {unrelated:?}"
            );
            assert!(
                unrelated.checks.iter().all(|c| c.kind != CheckKind::Test),
                "R6-M1 ({label}): unrelated edit must emit no test records: {:?}",
                unrelated.checks
            );

            // Matching z.cpp MUST record a scoped skipped ctest check and fail strict mode.
            let matching = run_strict_test_session(&tree, vec![z], false);
            assert!(
                matches!(matching.outcome.verdict, Verdict::Fail(_)),
                "R6-M1 ({label}): matching z.cpp must fail strict mode: {matching:?}"
            );
            assert!(
                matching.checks.iter().any(|c| {
                    c.kind == CheckKind::Test
                        && c.tool == "ctest"
                        && c.status == CheckStatus::Skipped
                        && c.scope == vec!["z.cpp".to_owned()]
                }),
                "R6-M1 ({label}): expected scoped skipped ctest record for z.cpp, got: {:?}",
                matching.checks
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_makefiles_rejects_stale_root_build_make_when_target_moved_and_list_removed() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let tree = Tree::new("r7-b1-makefile2-dispatch");
        tree.write("old.cpp", "int main() { return 0; }\n");
        let a_src = tree.write("a.cpp", "int main() { return 1; }\n");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r7_b1 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit old.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
        assert!(
            tree.0
                .join("build/CMakeFiles/unit.dir/build.make")
                .is_file(),
            "expected stale root build.make before moving target"
        );

        // Move `unit` to `new/CMakeLists.txt` with OUTPUT_NAME replacement, reconfigure in place,
        // and register `One` at the stale absolute `build/unit`.
        tree.write(
            "new/CMakeLists.txt",
            concat!(
                "add_executable(unit ../a.cpp)\n",
                "set_target_properties(unit PROPERTIES OUTPUT_NAME replacement)\n",
            ),
        );
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r7_b1 CXX)\n",
                "enable_testing()\n",
                "add_subdirectory(new)\n",
                "add_test(NAME One COMMAND \"${CMAKE_BINARY_DIR}/unit\")\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        // Remove TargetDirectories.txt while leaving obsolete root CMakeFiles/unit.dir/build.make.
        let target_list = tree.0.join("build/CMakeFiles/TargetDirectories.txt");
        if target_list.is_file() {
            fs::remove_file(&target_list).unwrap();
        }
        assert!(
            tree.0
                .join("build/CMakeFiles/unit.dir/build.make")
                .is_file()
        );

        for (label, exe_line) in [
            ("explicit-exe", "executable = \"build/unit\"\n"),
            ("omitted-exe", ""),
        ] {
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                ),
            );
            let run = run_strict_test_session(&tree, vec![a_src.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R7-B1 ({label}): stale root build.make must never certify moved target: {run:?}"
            );
            assert!(
                run.checks.iter().any(|c| {
                    c.status == hookah_domain::verdict::CheckStatus::Error
                        && c.reason
                            .as_deref()
                            .is_some_and(|r| r.contains("instead of mapped executable"))
                }),
                "R7-B1 ({label}): expected active Makefile2 mismatch error, got: {:?}",
                run.checks
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_makefiles_rejects_relink_hiding_stale_object_in_same_second() {
        if !has_real_cmake_toolchain() {
            return;
        }
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        let set_mtime = |path: &Path, time: SystemTime| {
            let file = fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        };
        let backdate_dir_files = |dir: &Path, time: SystemTime| {
            let mut stack = vec![dir.to_path_buf()];
            while let Some(cur) = stack.pop() {
                if let Ok(entries) = fs::read_dir(&cur) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_dir() {
                            stack.push(path);
                        } else if path.is_file()
                            && let Ok(file) = fs::OpenOptions::new().write(true).open(&path)
                        {
                            let _ = file.set_modified(time);
                        }
                    }
                }
            }
        };

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let base_sec = UNIX_EPOCH + Duration::from_secs(now_secs.saturating_sub(3));
        let t_earlier = base_sec - Duration::from_secs(1);
        let t_a_obj = base_sec + Duration::from_millis(100);
        let t_bin = base_sec + Duration::from_millis(300);
        let t_a_src = base_sec + Duration::from_millis(800);
        let t_b_src = base_sec + Duration::from_millis(1_010);

        for (label, exe_line) in [
            ("explicit-exe", "executable = \"build/unit\"\n"),
            ("omitted-exe", ""),
        ] {
            let tree = Tree::new(&format!("r7-b2-relink-stale-obj-{label}"));
            tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.16)\n",
                    "project(r7_b2 CXX)\n",
                    "enable_testing()\n",
                    "add_executable(unit a.cpp b.cpp)\n",
                    "add_test(NAME One COMMAND unit)\n",
                ),
            );
            let a_src = tree.write("a.cpp", "int a_val() { return 0; }\n");
            let b_src = tree.write("b.cpp", "int a_val(); int main() { return a_val(); }\n");
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\", \"b.cpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                ),
            );
            run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
            run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

            // Change a.cpp to return 1 inside the same second as a.cpp.o, and edit b.cpp in the
            // next second so Make rebuilds b.cpp.o and relinks `unit` while leaving a.cpp.o stale.
            fs::write(&a_src, "int a_val() { return 1; }\n").unwrap();
            fs::write(
                &b_src,
                "int a_val();\n// trigger relink\nint main() { return a_val(); }\n",
            )
            .unwrap();
            backdate_dir_files(&tree.0, t_earlier);
            let a_obj = tree.0.join("build/CMakeFiles/unit.dir/a.cpp.o");
            let bin = tree.0.join("build/unit");
            set_mtime(&a_obj, t_a_obj);
            set_mtime(&bin, t_bin);
            set_mtime(&a_src, t_a_src);
            set_mtime(&b_src, t_b_src);

            let run = run_strict_test_session(&tree, vec![a_src.clone(), b_src.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R7-B2 ({label}): relink hiding stale a.cpp.o must never pass: {run:?}"
            );
            let caught_stale = run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("predates changed input"))
            });
            let caught_rebuilt_test = matches!(
                run.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            );
            assert!(
                caught_stale || caught_rebuilt_test,
                "R7-B2 ({label}): expected stale object rejection or real ctest/One failure, got: {:?}",
                run.checks
            );

            // Control: advancing a.cpp to a later second (strictly after a.cpp.o, with unit
            // strictly earlier than the current second so whole-second Make also relinks unit)
            // rebuilds a.cpp.o, relinks unit, and exposes ctest/One.
            set_mtime(&bin, base_sec + Duration::from_secs(1));
            set_mtime(&a_src, base_sec + Duration::from_secs(2));
            let rebuilt = run_strict_test_session(&tree, vec![a_src, b_src], true);
            assert!(
                matches!(
                    rebuilt.outcome.verdict,
                    Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
                ),
                "R7-B2 ({label} control): later-second a.cpp must rebuild and expose ctest/One: {rebuilt:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn deterministic_makefiles_stale_object_always_fails_freshness_even_after_relink() {
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        let set_mtime = |path: &Path, time: SystemTime| {
            let file = fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        };
        let tree = Tree::new("r7-m2-deterministic-stale-obj");
        let a_src = tree.write("a.cpp", "int a_val() { return 1; }\n");
        let b_src = tree.write("b.cpp", "int a_val(); int main() { return a_val(); }\n");
        let _ = tree.bin("ctest");
        let _ = tree.bin("cmake");
        tree.write(
            "build/CMakeCache.txt",
            &format!(
                "CMAKE_HOME_DIRECTORY:INTERNAL={}\nCMAKE_GENERATOR:INTERNAL=Unix Makefiles\n",
                tree.0.display()
            ),
        );
        tree.write(
            "build/CMakeFiles/Makefile2",
            concat!(
                "CMakeFiles/unit.dir/all:\n",
                "\t$(MAKE) -f CMakeFiles/unit.dir/build.make CMakeFiles/unit.dir/depend\n",
                "\t$(MAKE) -f CMakeFiles/unit.dir/build.make CMakeFiles/unit.dir/build\n",
                "CMakeFiles/unit.dir/rule:\n",
                "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/unit.dir/all\n",
                "unit: CMakeFiles/unit.dir/rule\n",
            ),
        );
        tree.write(
            "build/CMakeFiles/unit.dir/build.make",
            &format!(
                concat!(
                    "CMakeFiles/unit.dir/a.cpp.o: {a}\n",
                    "\t@true\n",
                    "CMakeFiles/unit.dir/b.cpp.o: {b}\n",
                    "\t@true\n",
                    "unit: CMakeFiles/unit.dir/a.cpp.o CMakeFiles/unit.dir/b.cpp.o\n",
                    "\t@true\n",
                    "CMakeFiles/unit.dir/build: unit\n",
                ),
                a = a_src.display(),
                b = b_src.display(),
            ),
        );
        let a_obj = tree.write("build/CMakeFiles/unit.dir/a.cpp.o", "stale-obj");
        let b_obj = tree.write("build/CMakeFiles/unit.dir/b.cpp.o", "fresh-obj");
        let exe = tree.write("build/unit", "relinked-exe");
        tree.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\", \"b.cpp\"]\ntarget = \"unit\"\nexecutable = \"build/unit\"\nnames = [\"One\"]\n",
        );

        let base = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_mtime(&a_obj, base + Duration::from_millis(100));
        set_mtime(&a_src, base + Duration::from_millis(800));
        set_mtime(&b_src, base + Duration::from_millis(1_010));
        set_mtime(&b_obj, base + Duration::from_millis(1_500));
        set_mtime(&exe, base + Duration::from_millis(1_900));

        use super::super::{NoopPorts, StaticChanges};
        use hookah_adapters::config::env::Host;
        use hookah_adapters::ecosystems::cache::CacheConfig;
        use hookah_application::ports::{CheckRunner, Ports};
        use hookah_application::usecases::check_session::CheckSession;
        use hookah_application::usecases::request::StopRequest;
        use hookah_domain::light::CheckPolicy;

        struct StaleBuildRunner(String);
        impl CheckRunner for StaleBuildRunner {
            fn run(
                &self,
                spec: &hookah_domain::toolchain::CommandSpec,
                targets: &[String],
            ) -> Result<ProcessOutput, hookah_application::error::PortError> {
                let args = spec.expand_args(targets);
                if args.iter().any(|a| a == "--show-only=json-v1") {
                    return Ok(ProcessOutput {
                        exit_code: Some(0),
                        stdout: self.0.clone(),
                        stderr: String::new(),
                        timed_out: false,
                        output_incomplete: false,
                    });
                }
                Ok(ProcessOutput {
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                    output_incomplete: false,
                })
            }
        }

        let runner = StaleBuildRunner(
            serde_json::json!({
                "tests": [{"name": "One", "command": [exe.to_string_lossy()]}]
            })
            .to_string(),
        );

        let bin_dir = tree.0.join("bin").to_string_lossy().into_owned();
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            Host {
                var: Box::new(move |k| (k == "PATH").then(|| bin_dir.clone())),
                windows: false,
            },
        );
        let locator = FsLocator::with_home(None);
        let changes = StaticChanges {
            files: vec![a_src, b_src],
        };
        let noop = NoopPorts;
        let ports = Ports {
            locator: &locator,
            detector: &detector,
            runner: &runner,
            changes: &changes,
            hasher: &noop,
            baselines: &noop,
            spawner: &noop,
            statuses: &noop,
            slop: &noop,
        };
        let mut strict = CheckPolicy::strict();
        strict.required_checks = vec![hookah_domain::toolchain::CheckKind::Test];

        let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R7-M2: deterministic stale object must fail strict stop: {run:?}"
        );
        assert!(
            run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("predates changed input"))
            }),
            "R7-M2: expected unconditional predates changed input error, got: {:?}",
            run.checks
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_ninja_runtime_module_dependency_runs_ctest_without_relinking_harness() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }
        let tree = Tree::new("r7-m1-ninja-module-dep");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r7_m1 CXX)\n",
                "enable_testing()\n",
                "add_library(plugin MODULE plugin.cpp)\n",
                "add_executable(unit main.cpp)\n",
                "target_link_libraries(unit PRIVATE ${CMAKE_DL_LIBS})\n",
                "add_dependencies(unit plugin)\n",
                "add_test(NAME One COMMAND unit $<TARGET_FILE:plugin>)\n",
            ),
        );
        let plugin_src = tree.write("plugin.cpp", "extern \"C\" int get() { return 0; }\n");
        tree.write(
            "main.cpp",
            concat!(
                "#include <dlfcn.h>\n",
                "int main(int argc, char** argv) {\n",
                "  if (argc < 2) return 2;\n",
                "  void* h = dlopen(argv[1], RTLD_NOW);\n",
                "  if (!h) return 3;\n",
                "  using Fn = int(*)();\n",
                "  auto fn = reinterpret_cast<Fn>(dlsym(h, \"get\"));\n",
                "  if (!fn) return 4;\n",
                "  int rc = fn();\n",
                "  dlclose(h);\n",
                "  return rc;\n",
                "}\n",
            ),
        );
        tree.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"plugin.cpp\"]\ntarget = \"unit\"\nnames = [\"One\"]\n",
        );

        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        // 1. Initial passing run.
        let initial = run_strict_test_session(&tree, vec![plugin_src.clone()], true);
        assert_eq!(
            initial.outcome.verdict,
            Verdict::Pass,
            "R7-M1: initial Ninja MODULE dependency run must pass: {initial:?}"
        );

        // Ensure plugin.cpp mtime is strictly newer than the un-relinked `unit` binary.
        std::thread::sleep(std::time::Duration::from_millis(50));

        // 2. Failing plugin edit: Ninja rebuilds plugin.so without relinking `unit`; CTest fails One.
        fs::write(&plugin_src, "extern \"C\" int get() { return 1; }\n").unwrap();
        let failing = run_strict_test_session(&tree, vec![plugin_src.clone()], true);
        assert!(
            matches!(
                failing.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R7-M1: failing MODULE plugin must run CTest and report ctest/One (not predates): {failing:?}"
        );

        // 3. Reverting plugin back to 0: Ninja rebuilds plugin.so without relinking `unit`; CTest passes.
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&plugin_src, "extern \"C\" int get() { return 0; }\n").unwrap();
        let passing = run_strict_test_session(&tree, vec![plugin_src], true);
        assert_eq!(
            passing.outcome.verdict,
            Verdict::Pass,
            "R7-M1: passing MODULE plugin edit must pass without predates changed input: {passing:?}"
        );
    }

    #[cfg(unix)]
    fn set_mtime(path: &Path, time: std::time::SystemTime) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn real_ninja_and_multi_config_reject_stale_symlink_header_and_keep_runtime_module() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }
        use std::os::unix::fs::symlink;

        // 1. Single-source Ninja and Ninja Multi-Config Debug with symlinked `link/../a.hpp`.
        for (generator, config_opt) in [("Ninja", None), ("Ninja Multi-Config", Some("Debug"))] {
            let tree = Tree::new(&format!("r8-b1-single-{}", generator.replace(' ', "-")));
            fs::create_dir_all(tree.0.join("nested/sub")).unwrap();
            symlink("nested/sub", tree.0.join("link")).unwrap();
            tree.write("a.hpp", "const int answer = 0;\n");
            let nested_hdr = tree.write("nested/a.hpp", "const int answer = 0;\n");
            tree.write(
                "a.cpp",
                "#include \"link/../a.hpp\"\nint main() { return answer; }\n",
            );
            tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.16)\n",
                    "project(r8_b1 CXX)\n",
                    "enable_testing()\n",
                    "add_executable(unit a.cpp)\n",
                    "add_test(NAME One COMMAND unit)\n",
                ),
            );
            let cfg_line = config_opt
                .map(|c| format!("configuration = \"{c}\"\n"))
                .unwrap_or_default();
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\n{cfg_line}tests = \"ctest\"\n[[cpp.test]]\nsources = [\"nested/a.hpp\"]\ntarget = \"unit\"\nnames = [\"One\"]\n"
                ),
            );

            run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", generator]);
            let mut build_args = vec!["--build", "build", "--target", "unit"];
            if let Some(cfg) = config_opt {
                build_args.extend(["--config", cfg]);
            }
            run_checked_cmake(&tree.0, &build_args);

            let initial = run_strict_test_session(&tree, vec![nested_hdr.clone()], true);
            assert_eq!(
                initial.outcome.verdict,
                Verdict::Pass,
                "R8-B1 ({generator}): initial run must pass: {initial:?}"
            );

            std::thread::sleep(std::time::Duration::from_millis(80));
            fs::write(&nested_hdr, "const int answer = 1;\n").unwrap();
            let stale_run = run_strict_test_session(&tree, vec![nested_hdr], true);
            assert!(
                matches!(stale_run.outcome.verdict, Verdict::Fail(_)),
                "R8-B1 ({generator}): stale Ninja binary after symlink header edit must fail closed: {stale_run:?}"
            );
            assert!(
                stale_run.checks.iter().any(|c| {
                    c.status == hookah_domain::verdict::CheckStatus::Error
                        && c.reason.as_deref().is_some_and(|r| {
                            r.contains("predates changed input")
                                || r.contains("cannot prove freshness")
                        })
                }),
                "R8-B1 ({generator}): expected freshness rejection before stale CTest, got: {:?}",
                stale_run.checks
            );
        }

        // 2. Two-source relink on Ninja where `b.cpp` relinks `unit` while `a.cpp.o` stays stale.
        let two = Tree::new("r8-b1-two-source-ninja");
        fs::create_dir_all(two.0.join("nested/sub")).unwrap();
        symlink("nested/sub", two.0.join("link")).unwrap();
        two.write("a.hpp", "const int answer = 0;\n");
        let nested_hdr = two.write("nested/a.hpp", "const int answer = 0;\n");
        two.write(
            "a.cpp",
            "#include \"link/../a.hpp\"\nint a_answer() { return answer; }\n",
        );
        let b_src = two.write(
            "b.cpp",
            "int a_answer();\nint main() { return a_answer(); }\n",
        );
        two.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r8_b1_two CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp b.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        two.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"nested/a.hpp\", \"b.cpp\"]\ntarget = \"unit\"\nnames = [\"One\"]\n",
        );
        run_checked_cmake(&two.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
        run_checked_cmake(&two.0, &["--build", "build", "--target", "unit"]);

        std::thread::sleep(std::time::Duration::from_millis(80));
        fs::write(&nested_hdr, "const int answer = 1;\n").unwrap();
        fs::write(
            &b_src,
            "int a_answer();\nint extra = 0;\nint main() { return a_answer() + extra; }\n",
        )
        .unwrap();
        let two_run = run_strict_test_session(&two, vec![nested_hdr, b_src], true);
        assert!(
            matches!(two_run.outcome.verdict, Verdict::Fail(_)),
            "R8-B1 (two-source Ninja): stale a.cpp.o after b.cpp relink must fail closed: {two_run:?}"
        );
        assert!(
            two_run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("predates changed input"))
            }),
            "R8-B1 (two-source Ninja): expected freshness error, got: {:?}",
            two_run.checks
        );

        // 3. Ninja Multi-Config Debug runtime MODULE plugin (R7-M1) still passes without relinking.
        let mc = Tree::new("r8-b1-mc-module-dep");
        mc.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r8_b1_mc CXX)\n",
                "enable_testing()\n",
                "add_library(plugin MODULE plugin.cpp)\n",
                "add_executable(unit main.cpp)\n",
                "target_link_libraries(unit PRIVATE ${CMAKE_DL_LIBS})\n",
                "add_dependencies(unit plugin)\n",
                "add_test(NAME One COMMAND unit $<TARGET_FILE:plugin>)\n",
            ),
        );
        let plugin_src = mc.write("plugin.cpp", "extern \"C\" int get() { return 0; }\n");
        mc.write(
            "main.cpp",
            concat!(
                "#include <dlfcn.h>\n",
                "int main(int argc, char** argv) {\n",
                "  if (argc < 2) return 2;\n",
                "  void* h = dlopen(argv[1], RTLD_NOW);\n",
                "  if (!h) return 3;\n",
                "  using Fn = int(*)();\n",
                "  auto fn = reinterpret_cast<Fn>(dlsym(h, \"get\"));\n",
                "  if (!fn) return 4;\n",
                "  int rc = fn();\n",
                "  dlclose(h);\n",
                "  return rc;\n",
                "}\n",
            ),
        );
        mc.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\nconfiguration = \"Debug\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"plugin.cpp\"]\ntarget = \"unit\"\nnames = [\"One\"]\n",
        );
        run_checked_cmake(
            &mc.0,
            &["-S", ".", "-B", "build", "-G", "Ninja Multi-Config"],
        );
        run_checked_cmake(
            &mc.0,
            &["--build", "build", "--config", "Debug", "--target", "unit"],
        );
        std::thread::sleep(std::time::Duration::from_millis(80));
        fs::write(&plugin_src, "extern \"C\" int get() { return 1; }\n").unwrap();
        let mc_fail = run_strict_test_session(&mc, vec![plugin_src.clone()], true);
        assert!(
            matches!(
                mc_fail.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R8-B1 (Ninja Multi-Config MODULE): failing plugin must expose ctest/One: {mc_fail:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(80));
        fs::write(&plugin_src, "extern \"C\" int get() { return 0; }\n").unwrap();
        let mc_pass = run_strict_test_session(&mc, vec![plugin_src], true);
        assert_eq!(
            mc_pass.outcome.verdict,
            Verdict::Pass,
            "R8-B1 (Ninja Multi-Config MODULE): passing plugin must pass without relinking harness: {mc_pass:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_unix_makefiles_canonicalizes_symlink_dep_before_lexical_collapse() {
        if !has_real_cmake_toolchain() {
            return;
        }
        use std::os::unix::fs::symlink;

        let tree = Tree::new("r8-b2-make-symlink-dep");
        fs::create_dir_all(tree.0.join("nested/sub")).unwrap();
        symlink("nested/sub", tree.0.join("link")).unwrap();
        tree.write("a.hpp", "const int answer = 0;\n");
        let nested_hdr = tree.write("nested/a.hpp", "const int answer = 0;\n");
        tree.write(
            "a.cpp",
            "#include \"link/../a.hpp\"\nint a_answer() { return answer; }\n",
        );
        let b_src = tree.write(
            "b.cpp",
            "int a_answer();\nint main() { return a_answer(); }\n",
        );
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r8_b2 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp b.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );

        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        std::thread::sleep(std::time::Duration::from_millis(1_100));
        fs::write(&nested_hdr, "const int answer = 1;\n").unwrap();
        fs::write(
            &b_src,
            "int a_answer();\nint extra = 0;\nint main() { return a_answer() + extra; }\n",
        )
        .unwrap();

        for (label, exe_line) in [
            ("explicit", "executable = \"build/unit\"\n"),
            ("omitted", ""),
        ] {
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"nested/a.hpp\", \"b.cpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                ),
            );
            let run = run_strict_test_session(&tree, vec![nested_hdr.clone(), b_src.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R8-B2 ({label}): stale a.cpp.o after b.cpp relink must fail closed: {run:?}"
            );
            assert!(
                run.checks.iter().any(|c| {
                    c.status == hookah_domain::verdict::CheckStatus::Error
                        && c.reason
                            .as_deref()
                            .is_some_and(|r| r.contains("predates changed input"))
                }),
                "R8-B2 ({label}): expected stale object error, got: {:?}",
                run.checks
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_unix_makefiles_object_library_verifies_direct_object_to_consumer_link_freshness() {
        if !has_real_cmake_toolchain() {
            return;
        }
        use std::time::{Duration, UNIX_EPOCH};

        let tree = Tree::new("r8-b3-make-object-lib");
        let a_src = tree.write("a.cpp", "int main() { return 0; }\n");
        tree.write("b.cpp", "int helper() { return 0; }\n");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r8_b3 CXX)\n",
                "enable_testing()\n",
                "add_library(obj OBJECT a.cpp)\n",
                "add_executable(unit b.cpp $<TARGET_OBJECTS:obj>)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );

        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        fs::write(&a_src, "int main() { return 1; }\n").unwrap();
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "obj"]);

        let unit_bin = tree.0.join("build/unit");
        let a_obj = tree.0.join("build/CMakeFiles/obj.dir/a.cpp.o");
        let base = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_mtime(&unit_bin, base + Duration::from_millis(100));
        set_mtime(&a_src, base + Duration::from_millis(400));
        set_mtime(&a_obj, base + Duration::from_millis(800));

        for (label, exe_line) in [
            ("explicit", "executable = \"build/unit\"\n"),
            ("omitted", ""),
        ] {
            set_mtime(&unit_bin, base + Duration::from_millis(100));
            set_mtime(&a_src, base + Duration::from_millis(400));
            set_mtime(&a_obj, base + Duration::from_millis(800));
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                ),
            );
            let run = run_strict_test_session(&tree, vec![a_src.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R8-B3 ({label}): stale consumer executable linked from fresh OBJECT library must NEVER pass: {run:?}"
            );
            let exposed_ctest = matches!(
                run.outcome.verdict,
                Verdict::Fail(ref rep)
                    if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            );
            let rejected_freshness = run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("predates changed input"))
            });
            assert!(
                exposed_ctest || rejected_freshness,
                "R8-B3 ({label}): expected either ctest/One or freshness rejection, got: {:?}",
                run.checks
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_unix_makefiles_large_target_graph_still_checks_last_object_library() {
        if !has_real_cmake_toolchain() {
            return;
        }
        use std::time::{Duration, UNIX_EPOCH};

        let tree = Tree::new("r8-b4-make-65-targets");
        let a_src = tree.write("a.cpp", "int main() { return 0; }\n");
        let b_src = tree.write("b.cpp", "int helper() { return 0; }\n");
        let mut cmakelists = String::from(concat!(
            "cmake_minimum_required(VERSION 3.16)\n",
            "project(r8_b4 CXX)\n",
            "enable_testing()\n",
            "add_library(z OBJECT a.cpp)\n",
            "add_executable(unit b.cpp $<TARGET_OBJECTS:z>)\n",
        ));
        for i in 0..65 {
            cmakelists.push_str(&format!("add_custom_target(A{i:02})\n"));
        }
        cmakelists.push_str("add_dependencies(unit");
        for i in 0..65 {
            cmakelists.push_str(&format!(" A{i:02}"));
        }
        cmakelists.push_str(")\nadd_test(NAME One COMMAND unit)\n");
        tree.write("CMakeLists.txt", &cmakelists);

        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        fs::write(&a_src, "int main() { return 1; }\n").unwrap();
        let a_obj = tree.0.join("build/CMakeFiles/z.dir/a.cpp.o");
        let b_obj = tree.0.join("build/CMakeFiles/unit.dir/b.cpp.o");
        let unit_bin = tree.0.join("build/unit");
        let base = UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        for (label, exe_line) in [
            ("explicit", "executable = \"build/unit\"\n"),
            ("omitted", ""),
        ] {
            set_mtime(&a_obj, base + Duration::from_millis(100));
            set_mtime(&b_obj, base + Duration::from_millis(100));
            set_mtime(&unit_bin, base + Duration::from_millis(300));
            set_mtime(&a_src, base + Duration::from_millis(800));
            set_mtime(&b_src, base + Duration::from_millis(1_010));
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\", \"b.cpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                ),
            );
            let run = run_strict_test_session(&tree, vec![a_src.clone(), b_src.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R8-B4 ({label}): target z after 65 custom targets must NOT be silently dropped: {run:?}"
            );
            let exposed_ctest = matches!(
                run.outcome.verdict,
                Verdict::Fail(ref rep)
                    if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            );
            let rejected_freshness = run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("predates changed input"))
            });
            assert!(
                exposed_ctest || rejected_freshness,
                "R8-B4 ({label}): expected either ctest/One or freshness rejection, got: {:?}",
                run.checks
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_unix_makefiles_rejects_mismatched_makefile2_rule_to_all_dispatch() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let tree = Tree::new("r8-m1-rule-to-all-dispatch");
        let a_src = tree.write("a.cpp", "int main() { return 1; }\n");
        tree.write("old.cpp", "int main() { return 0; }\n");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r8_m1 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit old.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        // Reconfigure `unit` to use failing `a.cpp` and add `second` using passing `old.cpp`.
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.16)\n",
                "project(r8_m1 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp)\n",
                "add_executable(second old.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);

        // Fault-inject Makefile2 so `unit.dir/rule` dispatches `second.dir/all`.
        let mf2_path = tree.0.join("build/CMakeFiles/Makefile2");
        let original_mf2 = fs::read_to_string(&mf2_path).unwrap();
        let needle = "-f CMakeFiles/Makefile2 CMakeFiles/unit.dir/all";
        assert!(
            original_mf2.contains(needle),
            "expected {needle:?} in generated Makefile2"
        );
        let tampered_mf2 = original_mf2.replacen(
            needle,
            "-f CMakeFiles/Makefile2 CMakeFiles/second.dir/all",
            1,
        );
        fs::write(&mf2_path, &tampered_mf2).unwrap();

        for (label, exe_line) in [
            ("explicit", "executable = \"build/unit\"\n"),
            ("omitted", ""),
        ] {
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                ),
            );
            let run = run_strict_test_session(&tree, vec![a_src.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R8-M1 ({label}): mismatched unit.dir/rule -> second.dir/all must fail closed: {run:?}"
            );
            assert!(
                run.checks.iter().any(|c| {
                    c.status == hookah_domain::verdict::CheckStatus::Error
                        && c.reason
                            .as_deref()
                            .is_some_and(|r| r.contains("does not dispatch"))
                }),
                "R8-M1 ({label}): expected /rule dispatch error, got: {:?}",
                run.checks
            );
        }

        // Restoring the single line makes Hookah rebuild `unit` and expose `ctest/One`.
        // Backdate the old `unit` binary so whole-second GNU Make deterministically relinks it.
        set_mtime(
            &tree.0.join("build/unit"),
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        );
        fs::write(&mf2_path, &original_mf2).unwrap();
        let restored = run_strict_test_session(&tree, vec![a_src], true);
        assert!(
            matches!(
                restored.outcome.verdict,
                Verdict::Fail(ref rep)
                    if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R8-M1: restoring Makefile2 dispatch must rebuild unit and expose ctest/One: {restored:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_r9_b1_ninja_and_multiconfig_reject_stale_second_consumer_and_pass_clean_control() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }
        use std::os::unix::fs::symlink;

        for (generator, cfg_opt) in [("Ninja", None), ("Ninja Multi-Config", Some("Debug"))] {
            let tree = Tree::new(&format!(
                "r9-b1-second-consumer-{}",
                generator.replace(' ', "-")
            ));
            fs::create_dir_all(tree.0.join("nested/sub")).unwrap();
            symlink("nested/sub", tree.0.join("link")).unwrap();
            tree.write("a.hpp", "const int answer = 0;\n");
            let nested_hdr = tree.write("nested/a.hpp", "const int answer = 0;\n");
            tree.write(
                "a.cpp",
                "#include \"link/../a.hpp\"\nint main() { return answer; }\n",
            );
            tree.write(
                "b.cpp",
                "#include \"nested/a.hpp\"\nint unused_fn() { return answer; }\n",
            );
            tree.write(
                "CMakeLists.txt",
                concat!(
                    "cmake_minimum_required(VERSION 3.20)\n",
                    "project(r9_b1 CXX)\n",
                    "enable_testing()\n",
                    "add_executable(unit a.cpp b.cpp)\n",
                    "add_test(NAME One COMMAND unit)\n",
                ),
            );
            let cfg_line = cfg_opt
                .map(|c| format!("configuration = \"{c}\"\n"))
                .unwrap_or_default();
            run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", generator]);
            let mut build_args = vec!["--build", "build", "--target", "unit"];
            if let Some(cfg) = cfg_opt {
                build_args.extend(["--config", cfg]);
            }
            run_checked_cmake(&tree.0, &build_args);

            std::thread::sleep(std::time::Duration::from_millis(60));
            fs::write(&nested_hdr, "const int answer = 1;\n").unwrap();

            let exe_rel = match cfg_opt {
                Some(cfg) => format!("build/{cfg}/unit"),
                None => "build/unit".into(),
            };
            for (label, exe_line) in [
                ("explicit", format!("executable = \"{exe_rel}\"\n")),
                ("omitted", String::new()),
            ] {
                tree.write(
                    ".hookah.toml",
                    &format!(
                        "[cpp]\nbuild_dir = \"build\"\n{cfg_line}tests = \"ctest\"\n[[cpp.test]]\nsources = [\"nested/a.hpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                    ),
                );
                let run = run_strict_test_session(&tree, vec![nested_hdr.clone()], true);
                assert!(
                    matches!(run.outcome.verdict, Verdict::Fail(_)),
                    "R9-B1 ({generator}/{label}): stale second consumer a.cpp.o must fail closed: {run:?}"
                );
                assert!(
                    run.checks.iter().any(|c| {
                        c.status == hookah_domain::verdict::CheckStatus::Error
                            && c.reason
                                .as_deref()
                                .is_some_and(|r| r.contains("predates changed input"))
                    }),
                    "R9-B1 ({generator}/{label}): expected freshness error for stale a.cpp.o, got: {:?}",
                    run.checks
                );
            }

            // Clean rebuild refreshes a.cpp.o and exposes real ctest/One failure.
            let mut clean_args = vec!["--build", "build", "--clean-first", "--target", "unit"];
            if let Some(cfg) = cfg_opt {
                clean_args.extend(["--config", cfg]);
            }
            run_checked_cmake(&tree.0, &clean_args);
            let clean_run = run_strict_test_session(&tree, vec![nested_hdr], true);
            assert!(
                matches!(
                    clean_run.outcome.verdict,
                    Verdict::Fail(ref rep)
                        if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
                ),
                "R9-B1 ({generator}): clean rebuild must expose ctest/One: {clean_run:?}"
            );
        }

        // Clean multi-TU Ninja control without symlinks: editing b.hpp leaves unrelated a.cpp.o
        // older, and strict stop must still pass cleanly.
        let clean = Tree::new("r9-b1-ninja-clean-control");
        clean.write("a.hpp", "const int a_val = 0;\n");
        let b_hdr = clean.write("b.hpp", "const int b_val = 0;\n");
        clean.write(
            "a.cpp",
            "#include \"a.hpp\"\nint helper();\nint main() { return a_val + helper(); }\n",
        );
        clean.write(
            "b.cpp",
            "#include \"b.hpp\"\nint helper() { return b_val; }\n",
        );
        clean.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "project(r9_b1_clean CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp b.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        clean.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"b.hpp\"]\ntarget = \"unit\"\nnames = [\"One\"]\n",
        );
        run_checked_cmake(&clean.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
        run_checked_cmake(&clean.0, &["--build", "build", "--target", "unit"]);
        std::thread::sleep(std::time::Duration::from_millis(60));
        fs::write(&b_hdr, "const int b_val = 0; // comment edit\n").unwrap();
        let control = run_strict_test_session(&clean, vec![b_hdr], true);
        assert_eq!(
            control.outcome.verdict,
            Verdict::Pass,
            "R9-B1 clean control: unrelated older a.cpp.o without symlinks must pass: {control:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_r9_b2_unix_makefiles_scanner_only_rejects_stale_second_consumer() {
        if !has_real_cmake_toolchain() {
            return;
        }
        use std::os::unix::fs::symlink;

        let tree = Tree::new("r9-b2-make-scanner-only");
        fs::create_dir_all(tree.0.join("nested/sub")).unwrap();
        symlink("nested/sub", tree.0.join("link")).unwrap();
        tree.write("a.hpp", "const int answer = 0;\n");
        let nested_hdr = tree.write("nested/a.hpp", "const int answer = 0;\n");
        tree.write(
            "a.cpp",
            "#include \"link/../a.hpp\"\nint main() { return answer; }\n",
        );
        tree.write(
            "b.cpp",
            "#include \"nested/a.hpp\"\nint unused_fn() { return answer; }\n",
        );
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n",
                "project(r9_b2 LANGUAGES CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp b.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        // Sleep > 1s so GNU Make whole-second mtimes definitely rebuild b.cpp.o and relink unit.
        std::thread::sleep(std::time::Duration::from_millis(1_150));
        fs::write(&nested_hdr, "const int answer = 1;\n").unwrap();

        for (label, exe_line) in [
            ("explicit", "executable = \"build/unit\"\n"),
            ("omitted", ""),
        ] {
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"nested/a.hpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                ),
            );
            let run = run_strict_test_session(&tree, vec![nested_hdr.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R9-B2 ({label}): scanner-only Make with stale a.cpp.o must fail closed: {run:?}"
            );
            assert!(
                run.checks.iter().any(|c| {
                    c.status == hookah_domain::verdict::CheckStatus::Error
                        && c.reason
                            .as_deref()
                            .is_some_and(|r| r.contains("predates changed input"))
                }),
                "R9-B2 ({label}): expected scanner-only freshness error, got: {:?}",
                run.checks
            );
        }

        run_checked_cmake(
            &tree.0,
            &["--build", "build", "--clean-first", "--target", "unit"],
        );
        let clean_run = run_strict_test_session(&tree, vec![nested_hdr], true);
        assert!(
            matches!(
                clean_run.outcome.verdict,
                Verdict::Fail(ref rep)
                    if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R9-B2: clean rebuild must expose ctest/One: {clean_run:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_r9_b3_makefile2_preserves_unicode_nbsp_subdir_and_fails_unverifiable_child() {
        if !has_real_cmake_toolchain() {
            return;
        }
        use std::os::unix::fs::symlink;

        let tree = Tree::new("r9-b3-nbsp-subdir");
        fs::create_dir_all(tree.0.join("nested/sub")).unwrap();
        symlink("nested/sub", tree.0.join("link")).unwrap();
        tree.write("a.hpp", "const int answer = 0;\n");
        let nested_hdr = tree.write("nested/a.hpp", "const int answer = 0;\n");
        tree.write(
            "a.cpp",
            "#include \"link/../a.hpp\"\nint main() { return answer; }\n",
        );
        let b_src = tree.write("b.cpp", "int unrelated() { return 0; }\n");
        let nbsp_dir = "lib\u{00A0}dir";
        tree.write(
            &format!("{nbsp_dir}/CMakeLists.txt"),
            "add_library(obj OBJECT ../a.cpp)\n",
        );
        tree.write(
            "CMakeLists.txt",
            &format!(
                concat!(
                    "cmake_minimum_required(VERSION 3.20)\n",
                    "project(r9_b3 LANGUAGES CXX)\n",
                    "enable_testing()\n",
                    "add_subdirectory(\"{}\")\n",
                    "add_executable(unit b.cpp $<TARGET_OBJECTS:obj>)\n",
                    "add_test(NAME One COMMAND unit)\n",
                ),
                nbsp_dir
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        std::thread::sleep(std::time::Duration::from_millis(1_150));
        fs::write(&nested_hdr, "const int answer = 1;\n").unwrap();
        fs::write(
            &b_src,
            "int unrelated() { return 0; }\nint extra_decl = 1;\n",
        )
        .unwrap();

        for (label, exe_line) in [
            ("explicit", "executable = \"build/unit\"\n"),
            ("omitted", ""),
        ] {
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"nested/a.hpp\", \"b.cpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                ),
            );
            let run = run_strict_test_session(&tree, vec![nested_hdr.clone(), b_src.clone()], true);
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R9-B3 ({label}): U+00A0 subdir object library must NOT be dropped: {run:?}"
            );
            let exposed_ctest = matches!(
                run.outcome.verdict,
                Verdict::Fail(ref rep)
                    if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            );
            let caught_stale = run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("predates changed input"))
            });
            assert!(
                exposed_ctest || caught_stale,
                "R9-B3 ({label}): expected stale object rejection or ctest/One, got: {:?}",
                run.checks
            );
        }

        // Fault-injecting the reachable child target's /all recipe with a no-op `@true` lets
        // `cmake --build` exit 0 while `collect_makefile2_closure` must fail closed rather than
        // silently omitting the reachable target.
        let mf2_path = tree.0.join("build/CMakeFiles/Makefile2");
        let original_mf2 = fs::read_to_string(&mf2_path).unwrap();
        let needle_depend = format!(
            "\t$(MAKE) $(MAKESILENT) -f {nbsp_dir}/CMakeFiles/obj.dir/build.make {nbsp_dir}/CMakeFiles/obj.dir/depend"
        );
        let needle_build = format!(
            "\t$(MAKE) $(MAKESILENT) -f {nbsp_dir}/CMakeFiles/obj.dir/build.make {nbsp_dir}/CMakeFiles/obj.dir/build"
        );
        let broken_mf2 = original_mf2
            .replace(&needle_depend, "\t@true")
            .replace(&needle_build, "\t@true");
        assert_ne!(broken_mf2, original_mf2);
        fs::write(&mf2_path, &broken_mf2).unwrap();
        let broken_run = run_strict_test_session(&tree, vec![b_src], true);
        assert!(
            broken_run.checks.iter().any(|c| {
                c.status == hookah_domain::verdict::CheckStatus::Error
                    && c.reason
                        .as_deref()
                        .is_some_and(|r| r.contains("unverifiable dispatch"))
            }),
            "R9-B3: unverifiable reachable child target in Makefile2 must fail closed, got: {:?}",
            broken_run.checks
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_r9_m1_makefile2_rejects_recursive_make_flags_altering_dispatch() {
        if !has_real_cmake_toolchain() {
            return;
        }
        let tree = Tree::new("r9-m1-recursive-make-flags");
        let a_src = tree.write("a.cpp", "int main() { return 1; }\n");
        tree.write("old.cpp", "int main() { return 0; }\n");
        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "project(r9_m1 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit old.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

        tree.write(
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "project(r9_m1 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
        );
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
        run_checked_cmake(&tree.0, &["-S", ".", "-B", "spare", "-G", "Unix Makefiles"]);

        let mf2_path = tree.0.join("build/CMakeFiles/Makefile2");
        let original_mf2 = fs::read_to_string(&mf2_path).unwrap();
        let needle = "-f CMakeFiles/Makefile2 CMakeFiles/unit.dir/all";
        assert!(original_mf2.contains(needle));

        for (flag_label, injected) in [
            ("-C ../spare", format!("-C ../spare {needle}")),
            ("-n", format!("-n {needle}")),
            (
                "-o unit.dir/all",
                format!("-o CMakeFiles/unit.dir/all {needle}"),
            ),
        ] {
            let tampered = original_mf2.replacen(needle, &injected, 1);
            fs::write(&mf2_path, &tampered).unwrap();
            for (exe_label, exe_line) in [
                ("explicit", "executable = \"build/unit\"\n"),
                ("omitted", ""),
            ] {
                tree.write(
                    ".hookah.toml",
                    &format!(
                        "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\n{exe_line}names = [\"One\"]\n"
                    ),
                );
                let run = run_strict_test_session(&tree, vec![a_src.clone()], true);
                assert!(
                    matches!(run.outcome.verdict, Verdict::Fail(_)),
                    "R9-M1 ({flag_label}/{exe_label}): altered recursive Make flag must fail closed: {run:?}"
                );
                assert!(
                    run.checks.iter().any(|c| {
                        c.status == hookah_domain::verdict::CheckStatus::Error
                            && c.reason
                                .as_deref()
                                .is_some_and(|r| r.contains("does not dispatch"))
                    }),
                    "R9-M1 ({flag_label}/{exe_label}): expected dispatch error, got: {:?}",
                    run.checks
                );
            }
        }

        // Restoring original Makefile2 rebuilds unit and exposes ctest/One.
        set_mtime(
            &tree.0.join("build/unit"),
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        );
        fs::write(&mf2_path, &original_mf2).unwrap();
        let restored = run_strict_test_session(&tree, vec![a_src], true);
        assert!(
            matches!(
                restored.outcome.verdict,
                Verdict::Fail(ref rep)
                    if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
            ),
            "R9-M1: restoring Makefile2 must rebuild unit and expose ctest/One: {restored:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_r9_m9_ninja_handles_unicode_whitespace_and_ascii_space_source_paths() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }
        for (label, filename) in [
            ("nbsp", "a\u{00A0}b.cpp"),
            ("em-space", "a\u{2003}b.cpp"),
            ("ascii-space", "a b.cpp"),
        ] {
            let tree = Tree::new(&format!("r9-m9-ninja-{label}"));
            let src = tree.write(filename, "int main() { return 0; }\n");
            tree.write(
                "CMakeLists.txt",
                &format!(
                    concat!(
                        "cmake_minimum_required(VERSION 3.20)\n",
                        "project(r9_m9 LANGUAGES CXX)\n",
                        "enable_testing()\n",
                        "add_executable(unit \"{}\")\n",
                        "add_test(NAME One COMMAND unit)\n",
                    ),
                    filename
                ),
            );
            tree.write(
                ".hookah.toml",
                &format!(
                    "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"{}\"]\ntarget = \"unit\"\nnames = [\"One\"]\n",
                    filename
                ),
            );
            run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Ninja"]);
            run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);

            let pass_run = run_strict_test_session(&tree, vec![src.clone()], true);
            assert_eq!(
                pass_run.outcome.verdict,
                Verdict::Pass,
                "R9-M9 ({label}): passing Ninja build with {filename:?} must pass: {pass_run:?}"
            );

            std::thread::sleep(std::time::Duration::from_millis(60));
            fs::write(&src, "int main() { return 1; }\n").unwrap();
            let fail_run = run_strict_test_session(&tree, vec![src], true);
            assert!(
                matches!(
                    fail_run.outcome.verdict,
                    Verdict::Fail(ref rep)
                        if rep.findings().iter().any(|f| f.rule.as_deref() == Some("ctest/One"))
                ),
                "R9-M9 ({label}): failing Ninja build with {filename:?} must expose ctest/One: {fail_run:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_r9_n1_ninja_caches_deps_snapshot_across_25_ctest_names() {
        if !has_real_cmake_toolchain() || !has_ninja() {
            return;
        }
        use std::os::unix::fs::PermissionsExt;

        let ninja_bin = std::env::var_os("PATH")
            .and_then(|p| {
                std::env::split_paths(&p)
                    .map(|dir| dir.join("ninja"))
                    .find(|cand| cand.is_file())
            })
            .unwrap();
        let tree = Tree::new("r9-n1-ninja-25-names");
        let deps_log = tree.0.join("deps-queries.log");
        let wrap_ninja = tree.write(
            "wrap/ninja",
            &format!(
                concat!(
                    "#!/bin/sh\n",
                    "prev=\"\"\n",
                    "for a in \"$@\"; do\n",
                    "  if [ \"$prev\" = \"-t\" ] && [ \"$a\" = \"deps\" ]; then\n",
                    "    echo deps >> \"{}\"\n",
                    "  fi\n",
                    "  prev=\"$a\"\n",
                    "done\n",
                    "exec \"{}\" \"$@\"\n",
                ),
                deps_log.display(),
                ninja_bin.display()
            ),
        );
        fs::set_permissions(&wrap_ninja, fs::Permissions::from_mode(0o755)).unwrap();

        let src = tree.write("a.cpp", "int main() { return 0; }\n");
        let mut cmakelists = String::from(
            "cmake_minimum_required(VERSION 3.20)\nproject(r9_n1 CXX)\nenable_testing()\nadd_executable(unit a.cpp)\n",
        );
        let mut names_toml = Vec::new();
        for i in 1..=25 {
            let name = format!("Case{i:02}");
            cmakelists.push_str(&format!("add_test(NAME {name} COMMAND unit)\n"));
            names_toml.push(format!("\"{name}\""));
        }
        tree.write("CMakeLists.txt", &cmakelists);
        tree.write(
            ".hookah.toml",
            &format!(
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"a.cpp\"]\ntarget = \"unit\"\nnames = [{}]\n",
                names_toml.join(", ")
            ),
        );

        let make_prog_arg = format!("-DCMAKE_MAKE_PROGRAM={}", wrap_ninja.display());
        run_checked_cmake(
            &tree.0,
            &["-S", ".", "-B", "build", "-G", "Ninja", &make_prog_arg],
        );
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
        let _ = fs::remove_file(&deps_log);

        std::thread::sleep(std::time::Duration::from_millis(60));
        fs::write(&src, "int main() { return 0; } // touched\n").unwrap();
        let run = run_strict_test_session(&tree, vec![src], true);
        assert_eq!(
            run.outcome.verdict,
            Verdict::Pass,
            "R9-N1: 25-name Ninja stop must pass: {run:?}"
        );
        let deps_calls = fs::read_to_string(&deps_log)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(
            deps_calls, 1,
            "R9-N1: 25 CTest names on one target must run ninja -t deps exactly once, got {deps_calls}"
        );
    }
}
