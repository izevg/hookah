//! Integration tests for `compile_commands.json` specialization, header mapping, driver
//! sanitization, and bounded baseline targets.

use std::time::Duration;

use hookah_adapters::ecosystems::Ecosystems;
use hookah_application::ports::ToolchainDetector;
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool};

use super::Tree;

fn cpp_tool(tree: &Tree, name: &str, kind: CheckKind) -> Tool {
    Tool {
        name: name.into(),
        kind,
        command: CommandSpec::new(name, vec![Arg::Targets], &tree.0, Duration::from_secs(30)),
    }
}

fn write_compdb(tree: &Tree, rel: &str, entries: serde_json::Value) {
    tree.write(rel, &entries.to_string());
}

fn single_tu_entry(dir: &std::path::Path, file: &std::path::Path) -> serde_json::Value {
    serde_json::json!([{
        "directory": dir.to_string_lossy(),
        "file": file.to_string_lossy(),
        "arguments": ["clang++", "-std=c++20", file.to_string_lossy()],
    }])
}

fn tidy_outputs_for(tree: &Tree, target: &str) -> (Vec<Tool>, Vec<String>) {
    let adapter = Ecosystems::from_env();
    let tidy = cpp_tool(tree, "clang-tidy", CheckKind::Lint);
    let project = tree.project();
    (
        adapter.specialize(&project, &tidy, &[target.into()]),
        adapter.baseline_targets(&project, &tidy),
    )
}

#[test]
fn explicit_build_dir_missing_database_never_falls_back_to_default_build_dir() {
    let tree = Tree::new("explicit-no-fallback");
    tree.write(".hookah.toml", "[cpp]\nbuild_dir = \"out/debug\"\n");
    let src = tree.write("src/foo.cpp", "int f() { return 1; }\n");
    write_compdb(
        &tree,
        "build/compile_commands.json",
        single_tu_entry(&tree.0.join("build"), &src),
    );

    let (specialized, baseline) = tidy_outputs_for(&tree, "src/foo.cpp");

    assert!(specialized.is_empty());
    assert!(baseline.is_empty());
}

#[test]
fn ambiguous_root_and_build_databases_skip_specialization_and_baseline() {
    let tree = Tree::new("ambiguous-db");
    let src = tree.write("src/foo.cpp", "int f() { return 1; }\n");
    let entry = single_tu_entry(&tree.0, &src);
    write_compdb(&tree, "compile_commands.json", entry.clone());
    write_compdb(&tree, "build/compile_commands.json", entry);

    let (specialized, baseline) = tidy_outputs_for(&tree, "src/foo.cpp");

    assert!(specialized.is_empty());
    assert!(baseline.is_empty());
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn clang_tidy_specializes_header_via_explicit_mapping_with_escaped_header_filter() {
    let clangxx = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;

    let tree = Tree::new("tidy-header");
    tree.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: ''\n",
    );
    tree.write(
        ".hookah.toml",
        r#"
[cpp]
lint = "clang-tidy"
[[cpp.test]]
sources = ["include/calc.hpp", "src/engine.cpp"]
test_sources = ["tests/engine_test.cpp"]
target = "engine_test"
names = ["Engine.Runs"]
"#,
    );
    let hdr = tree.write("include/calc.hpp", "int calc(int x);\n");
    let tu = tree.write(
        "src/engine.cpp",
        "#include \"calc.hpp\"\nint calc(int x) { return x; }\n",
    );
    write_compdb(
        &tree,
        "build/compile_commands.json",
        serde_json::json!([{
            "directory": tree.0.join("build").to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx.to_string_lossy(), "-I../include", "-c", tu.to_string_lossy()],
        }]),
    );
    let adapter = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&clangxx),
    );
    let tidy = cpp_tool(&tree, "clang-tidy", CheckKind::Lint);

    let specialized = adapter.specialize(&tree.project(), &tidy, &["include/calc.hpp".into()]);

    assert_eq!(specialized.len(), 1);
    let args = specialized[0].command.expand_args(&[]);
    assert_eq!(args[0], "-p");
    assert_eq!(args[1], tree.0.join("build").to_string_lossy());
    assert!(args[2].starts_with("--header-filter="));
    assert!(args[2].contains(r"calc\.hpp"));
    assert_eq!(args[3], tu.to_string_lossy());
    assert!(hdr.is_file());
}

#[test]
fn clang_tidy_skips_orphan_header_and_never_synthesizes_standalone_header_run() {
    let tree = Tree::new("orphan-header");
    tree.write("include/orphan.hpp", "struct Orphan {};\n");
    let other = tree.write("src/other.cpp", "int other() { return 0; }\n");
    write_compdb(
        &tree,
        "build/compile_commands.json",
        serde_json::json!([{
            "directory": tree.0.join("build").to_string_lossy(),
            "file": other.to_string_lossy(),
            "arguments": ["clang++", other.to_string_lossy()],
        }]),
    );
    let adapter = Ecosystems::from_env();
    let tidy = cpp_tool(&tree, "clang-tidy", CheckKind::Lint);

    let specialized = adapter.specialize(&tree.project(), &tidy, &["include/orphan.hpp".into()]);

    assert!(specialized.is_empty());
}

#[test]
fn clang_typecheck_specializes_sanitized_semantic_flags_and_strips_output_flags() {
    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;

    let tree = Tree::new("clang-syntax");
    let src = tree.write("src/foo.cpp", "int f() { return 42; }\n");
    let build_dir = tree.0.join("build");
    let exe = if cfg!(windows) {
        "clang++.exe"
    } else {
        "clang++"
    };
    let bin_file = tree.write(&format!("bin/{exe}"), "");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin_file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    drop(bin_file);
    let bin_dir = tree.0.join("bin").to_string_lossy().into_owned();
    write_compdb(
        &tree,
        "build/compile_commands.json",
        serde_json::json!([{
            "directory": build_dir.to_string_lossy(),
            "file": src.to_string_lossy(),
            "arguments": [
                "clang++",
                "-I", "../include",
                "-DDEBUG=1",
                "-std=c++20",
                "-Wall",
                "-MD",
                "-MF", "foo.d",
                "-o", "foo.o",
                "-c", "../src/foo.cpp",
            ],
        }]),
    );
    let adapter = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| bin_dir.clone())),
            windows: cfg!(windows),
        },
    );
    let clang = cpp_tool(&tree, "clang", CheckKind::Typecheck);

    let specialized = adapter.specialize(&tree.project(), &clang, &["src/foo.cpp".into()]);

    assert_eq!(specialized.len(), 1);
    assert_eq!(
        std::path::Path::new(&specialized[0].command.program).file_stem(),
        Some(std::ffi::OsStr::new("clang++"))
    );
    assert_eq!(specialized[0].command.cwd, build_dir);
    assert_eq!(
        specialized[0].command.expand_args(&[]),
        vec![
            "-I".to_owned(),
            "../include".to_owned(),
            "-DDEBUG=1".to_owned(),
            "-std=c++20".to_owned(),
            "-Wall".to_owned(),
            "-fsyntax-only".to_owned(),
            "-fno-color-diagnostics".to_owned(),
            "-fno-caret-diagnostics".to_owned(),
            "--".to_owned(),
            "../src/foo.cpp".to_owned(),
        ]
    );
}

#[test]
fn clang_typecheck_rejects_non_clang_driver_and_unsafe_plugin_flags() {
    let tree = Tree::new("clang-unsafe");
    let gcc_file = tree.write("src/gcc_tu.cpp", "int a() { return 0; }\n");
    let plugin_file = tree.write("src/plugin_tu.cpp", "int b() { return 0; }\n");
    write_compdb(
        &tree,
        "build/compile_commands.json",
        serde_json::json!([
            {
                "directory": tree.0.join("build").to_string_lossy(),
                "file": gcc_file.to_string_lossy(),
                "arguments": ["g++", "-std=c++20", gcc_file.to_string_lossy()],
            },
            {
                "directory": tree.0.join("build").to_string_lossy(),
                "file": plugin_file.to_string_lossy(),
                "arguments": ["clang++", "-fplugin=bad.so", plugin_file.to_string_lossy()],
            },
        ]),
    );
    let adapter = Ecosystems::from_env();
    let clang = cpp_tool(&tree, "clang", CheckKind::Typecheck);
    let tidy = cpp_tool(&tree, "clang-tidy", CheckKind::Lint);

    let clang_out = adapter.specialize(
        &tree.project(),
        &clang,
        &["src/gcc_tu.cpp".into(), "src/plugin_tu.cpp".into()],
    );
    let tidy_out = adapter.specialize(&tree.project(), &tidy, &["src/plugin_tu.cpp".into()]);

    assert!(clang_out.is_empty());
    assert!(tidy_out.is_empty());
}

#[test]
fn clang_format_specializes_header_directly_and_skips_ignored_paths() {
    let tree = Tree::new("fmt-header");
    tree.write(".clang-format-ignore", "vendor/**\n");
    let hdr = tree.write("include/foo.hpp", "int f();\n");
    let adapter = Ecosystems::from_env();
    let fmt = cpp_tool(&tree, "clang-format", CheckKind::Format);

    let specialized = adapter.specialize(
        &tree.project(),
        &fmt,
        &["vendor/third.hpp".into(), "include/foo.hpp".into()],
    );

    assert_eq!(specialized.len(), 1);
    assert_eq!(
        specialized[0].command.expand_args(&[]),
        vec![
            "-i".to_owned(),
            "--style=file".to_owned(),
            "--fallback-style=none".to_owned(),
            hdr.to_string_lossy().into_owned(),
        ]
    );
}

fn find_real_llvm_bin(tool: &str) -> Option<std::path::PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let exe = if cfg!(windows) {
        format!("{tool}.exe")
    } else {
        tool.to_owned()
    };
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(&exe))
        .find(|full| full.is_file())
}

fn require_llvm_bin(tool: &str) -> std::path::PathBuf {
    find_real_llvm_bin(tool)
        .unwrap_or_else(|| panic!("requires live C/C++ host tool {tool} on PATH"))
}

fn llvm_host_path(bin: &std::path::Path) -> hookah_adapters::config::env::Host {
    let dir = bin.parent().unwrap().to_string_lossy().into_owned();
    let existing = std::env::var("PATH").unwrap_or_default();
    let combined = if existing.is_empty() {
        dir
    } else {
        format!("{dir}:{existing}")
    };
    hookah_adapters::config::env::Host {
        var: Box::new(move |k| (k == "PATH").then(|| combined.clone())),
        windows: cfg!(windows),
    }
}

fn run_strict_tidy_session(
    tidy_bin: &std::path::Path,
    tree: &Tree,
    changed: Vec<std::path::PathBuf>,
) -> hookah_application::usecases::request::CheckRun {
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: changed };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint];
    CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_tidy_rejects_mismatched_compile_command_operand() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("real-b3");
    tree.write("CMakeLists.txt", "project(b3)\n");
    tree.write(".clang-tidy", "Checks: 'modernize-use-nullptr'\n");
    let src = tree.write("a.cpp", "int val = undeclared;\n");
    tree.write("bogus.cpp", "int ok = 1;\n");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": "a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "bogus.cpp"]
        }])
        .to_string(),
    );

    let run = run_strict_tidy_session(&tidy_bin, &tree, vec![src]);

    assert!(matches!(run.outcome.verdict, Verdict::Fail(_)));
    assert!(run.checks.iter().any(|c| c.status == CheckStatus::Skipped));
}

fn assert_relative_dot_compdb_checks_real_file(
    label: &str,
    db_rel: &str,
    src_rel: &str,
    arg_src: &str,
) {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_domain::verdict::Verdict;

    let tree = Tree::new(label);
    tree.write("CMakeLists.txt", "project(b4)\n");
    tree.write(".clang-tidy", "Checks: 'modernize-use-nullptr'\n");
    let src = tree.write(src_rel, "int x = bad_symbol;\n");
    tree.write(
        db_rel,
        &serde_json::json!([{
            "directory": ".",
            "file": arg_src,
            "arguments": [clangxx_bin.to_string_lossy(), "-c", arg_src]
        }])
        .to_string(),
    );

    let run = run_strict_tidy_session(&tidy_bin, &tree, vec![src]);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.message.contains("bad_symbol"))),
        "{label}: expected real error on bad_symbol, got: {run:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_tidy_handles_relative_dot_directory_in_root_compdb() {
    assert_relative_dot_compdb_checks_real_file(
        "real-b4-root",
        "compile_commands.json",
        "a.cpp",
        "a.cpp",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_tidy_handles_relative_dot_directory_in_build_compdb() {
    assert_relative_dot_compdb_checks_real_file(
        "real-b4-build",
        "build/compile_commands.json",
        "src/a.cpp",
        "../src/a.cpp",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_tidy_maps_out_of_source_relative_diagnostic_into_project_scope() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_domain::verdict::Verdict;

    let tree = Tree::new("real-m3");
    tree.write("CMakeLists.txt", "project(m3)\n");
    tree.write(".clang-tidy", "Checks: 'modernize-use-nullptr'\n");
    let src = tree.write("src/test.cpp", "int* p = 0;\n");
    let build = tree.0.join("build");
    tree.write(
        "build/compile_commands.json",
        &serde_json::json!([{
            "directory": build.to_string_lossy(),
            "file": "../src/test.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "../src/test.cpp"]
        }])
        .to_string(),
    );

    let run = run_strict_tidy_session(&tidy_bin, &tree, vec![src]);

    assert!(
        matches!(
            run.outcome.verdict,
            Verdict::Fail(ref rep)
                if rep.findings().iter().any(|f| {
                    f.location.path == std::path::Path::new("src/test.cpp")
                        && f.rule.as_deref() == Some("modernize-use-nullptr")
                })
        ),
        "M3: expected out-of-source relative warning at src/test.cpp, got: {run:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_tidy_relative_header_filter_stays_consistent_across_baseline_edit_and_stop() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{ChangeSource, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::{EditRequest, StopRequest};
    use hookah_domain::session::{ChangedLines, LineRange};
    use hookah_domain::verdict::Verdict;

    struct FixedChanges {
        files: Vec<std::path::PathBuf>,
        line: u32,
    }
    impl ChangeSource for FixedChanges {
        fn changed_lines(
            &self,
            _: &std::path::Path,
            _: &std::path::Path,
        ) -> Result<ChangedLines, hookah_application::error::PortError> {
            Ok(ChangedLines::Ranges(vec![
                LineRange::new(self.line, self.line).unwrap(),
            ]))
        }
        fn line_count(
            &self,
            _: &std::path::Path,
        ) -> Result<usize, hookah_application::error::PortError> {
            Ok(10)
        }
        fn changed_files(
            &self,
            _: &std::path::Path,
        ) -> Result<Vec<std::path::PathBuf>, hookah_application::error::PortError> {
            Ok(self.files.clone())
        }
    }

    let tree = Tree::new("real-m2");
    tree.write("CMakeLists.txt", "project(m2)\n");
    tree.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: '.*'\n",
    );
    let hdr = tree.write("a.hpp", "inline int* h1 = 0;\n");
    let src = tree.write("a.cpp", "#include \"a.hpp\"\nint* s1 = 0;\n// comment\n");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": "a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-I.", "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let noop = super::NoopPorts;
    let edit_changes = FixedChanges {
        files: vec![src.clone()],
        line: 3,
    };
    let ports_edit = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &edit_changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };

    // Baseline captures BOTH a.cpp:2 AND relative ./a.hpp:1.
    ComputeBaseline::new(ports_edit)
        .run(&tree.0, "s-m2")
        .unwrap();

    // Comment-only edit on a.cpp line 3 must NOT block on pre-existing header warning.
    let edit_res = CheckEdit::new(ports_edit, 20)
        .run(&EditRequest::new(&src, &tree.0).with_session(Some("s-m2".into())));
    assert_eq!(edit_res.verdict, Verdict::Pass);

    // Add a genuinely new nullptr warning on a.hpp line 3 -> joint stop must report exactly 1 new warning.
    std::fs::write(
        &hdr,
        "inline int* h1 = 0;\n// line 2\ninline int* h2 = 0;\n",
    )
    .unwrap();
    let stop_changes = FixedChanges {
        files: vec![src.clone(), hdr.clone()],
        line: 3,
    };
    let ports_stop = Ports {
        changes: &stop_changes,
        ..ports_edit
    };
    let stop_res = CheckSession::new(ports_stop, 20)
        .run(&StopRequest::new(&tree.0).with_session(Some("s-m2".into())));
    assert!(
        matches!(
            stop_res.verdict,
            Verdict::Fail(ref rep)
                if rep.findings().len() == 1
                    && rep.findings()[0].location.path == std::path::Path::new("a.hpp")
                    && rep.findings()[0].location.line == Some(3)
        ),
        "M2: expected exactly 1 new finding at a.hpp:3, got: {stop_res:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_format_ignore_matches_installed_clang_format_on_counterexamples() {
    let fmt_bin = require_llvm_bin("clang-format");
    use std::process::Command;

    // Counterexample 1: root has `src/*.cpp`, nested `src/.clang-format-ignore` has `other.cpp`.
    // Counterexample 2: root has `*.cpp`, file `sub/s.cpp` must be formatted while `root.cpp` is ignored.
    let tree = Tree::new("real-n1-fmt");
    tree.write(".clang-format", "BasedOnStyle: LLVM\n");
    tree.write(".clang-format-ignore", "*.cpp\nsrc/*.cpp\n");
    tree.write("src/.clang-format-ignore", "other.cpp\n");

    let cases = ["root.cpp", "sub/s.cpp", "src/test.cpp", "src/other.cpp"];
    let unformatted = "int  x=1;\n";
    let mut abs_paths = Vec::new();
    for rel in cases {
        abs_paths.push(tree.write(rel, unformatted));
    }

    let adapter = Ecosystems::from_env();
    let fmt_tool = cpp_tool(&tree, "clang-format", CheckKind::Format);
    let spec = adapter.specialize_with_coverage(
        &tree.project(),
        &fmt_tool,
        &cases.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
    );
    let hookah_formatted: std::collections::BTreeSet<String> =
        spec.commands.into_iter().flat_map(|c| c.covered).collect();

    let status = Command::new(&fmt_bin)
        .arg("-i")
        .args(&abs_paths)
        .status()
        .unwrap();
    assert!(status.success());

    let native_formatted: std::collections::BTreeSet<String> = cases
        .iter()
        .filter(|rel| std::fs::read_to_string(tree.0.join(rel)).unwrap() != unformatted)
        .map(|s| (*s).to_owned())
        .collect();

    assert_eq!(
        hookah_formatted, native_formatted,
        "Hookah ignore eligibility diverged from native clang-format"
    );
    assert!(native_formatted.contains("sub/s.cpp"));
    assert!(native_formatted.contains("src/test.cpp"));
    assert!(!native_formatted.contains("root.cpp"));
    assert!(!native_formatted.contains("src/other.cpp"));
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_relative_clang_driver_resolves_against_row_directory_regardless_of_launch_cwd() {
    let real_clangxx = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::Verdict;

    let tree = Tree::new("real-m5-driver");
    tree.write("CMakeLists.txt", "project(m5)\n");
    tree.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let wrapper = tree.write(
        "tools/clang++",
        &format!("#!/bin/sh\nexec {:?} -DSELECTED \"$@\"\n", real_clangxx),
    );
    super::mark_executable(&wrapper);
    let src = tree.write(
        "src/a.cpp",
        "#ifdef SELECTED\n#error SELECTED_WRAPPER_RAN\n#endif\nint ok() { return 0; }\n",
    );
    tree.write("sub/keep.txt", "subdir\n");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": "src/a.cpp",
            "arguments": ["tools/clang++", "-c", "src/a.cpp"]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&real_clangxx),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![src] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Typecheck];

    // Check from project root and from child display_root without ever relying on process cwd.
    let from_root = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);
    let from_sub = CheckSession::new(ports, 20).run_detailed(
        &StopRequest::new(&tree.0).with_display_root(tree.0.join("sub")),
        &strict,
    );

    for (label, run) in [("root", from_root), ("sub", from_sub)] {
        assert!(
            matches!(
                run.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.message.contains("SELECTED_WRAPPER_RAN"))
            ),
            "M5 ({label}): expected tools/clang++ wrapper to run and trigger SELECTED_WRAPPER_RAN, got: {run:?}"
        );
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_rejects_inactive_if0_raw_string_and_stale_intermediate_depfile_header_coverage() {
    let clangxx_bin = require_llvm_bin("clang++");
    use std::process::Command;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let run_strict_typecheck = |tree: &Tree, changed: std::path::PathBuf| {
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&clangxx_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges {
            files: vec![changed],
        };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Typecheck];
        CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
    };

    // 1. #if 0 include must NOT satisfy strict typecheck for broken a.hpp.
    let t_if0 = Tree::new("real-m1-if0");
    t_if0.write("CMakeLists.txt", "project(m1)\n");
    t_if0.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let hdr_if0 = t_if0.write("a.hpp", "#error BROKEN_HEADER\n");
    let tu_if0 = t_if0.write(
        "a.cpp",
        "#if 0\n#include \"a.hpp\"\n#endif\nint ok() { return 0; }\n",
    );
    t_if0.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": t_if0.0.to_string_lossy(),
            "file": tu_if0.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-c", tu_if0.to_string_lossy()]
        }])
        .to_string(),
    );
    let r_if0 = run_strict_typecheck(&t_if0, hdr_if0);
    assert!(matches!(r_if0.outcome.verdict, Verdict::Fail(_)));
    assert!(
        r_if0
            .checks
            .iter()
            .any(|c| c.status == CheckStatus::Skipped)
    );

    // 2. Multiline raw string include must NOT satisfy strict typecheck for broken a.hpp.
    let t_raw = Tree::new("real-m1-raw");
    t_raw.write("CMakeLists.txt", "project(m1raw)\n");
    t_raw.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let hdr_raw = t_raw.write("a.hpp", "#error BROKEN_HEADER\n");
    let tu_raw = t_raw.write(
        "a.cpp",
        "const char* s = R\"(\n#include \"a.hpp\"\n)\";\nint ok() { return 0; }\n",
    );
    t_raw.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": t_raw.0.to_string_lossy(),
            "file": tu_raw.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-c", tu_raw.to_string_lossy()]
        }])
        .to_string(),
    );
    let r_raw = run_strict_typecheck(&t_raw, hdr_raw);
    assert!(matches!(r_raw.outcome.verdict, Verdict::Fail(_)));
    assert!(
        r_raw
            .checks
            .iter()
            .any(|c| c.status == CheckStatus::Skipped)
    );

    // 3. Stale .d depfile after removing include from mid.hpp must NOT satisfy strict typecheck.
    let t_dep = Tree::new("real-m1-dep");
    t_dep.write("CMakeLists.txt", "project(m1dep)\n");
    t_dep.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let hdr_dep = t_dep.write("a.hpp", "int ok_h = 1;\n");
    let mid_dep = t_dep.write("mid.hpp", "#include \"a.hpp\"\n");
    let tu_dep = t_dep.write("a.cpp", "#include \"mid.hpp\"\nint ok() { return 0; }\n");
    let dep_file = t_dep.0.join("a.d");
    let status = Command::new(&clangxx_bin)
        .args(["-MMD", "-MF"])
        .arg(&dep_file)
        .args(["-fsyntax-only"])
        .arg(&tu_dep)
        .current_dir(&t_dep.0)
        .status()
        .unwrap();
    assert!(status.success());
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&mid_dep, "// include removed\n").unwrap();
    std::fs::write(&hdr_dep, "#error BROKEN_HEADER\n").unwrap();
    t_dep.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": t_dep.0.to_string_lossy(),
            "file": tu_dep.to_string_lossy(),
            "arguments": [
                clangxx_bin.to_string_lossy(),
                "-MMD", "-MF", dep_file.to_string_lossy(),
                "-c", tu_dep.to_string_lossy()
            ]
        }])
        .to_string(),
    );
    let r_dep = run_strict_typecheck(&t_dep, hdr_dep);
    assert!(matches!(r_dep.outcome.verdict, Verdict::Fail(_)));
    assert!(
        r_dep
            .checks
            .iter()
            .any(|c| c.status == CheckStatus::Skipped)
    );

    // 4. Control: live include exposes #error BROKEN_HEADER directly.
    let t_live = Tree::new("real-m1-live");
    t_live.write("CMakeLists.txt", "project(m1live)\n");
    t_live.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let hdr_live = t_live.write("a.hpp", "#error BROKEN_HEADER\n");
    let tu_live = t_live.write("a.cpp", "#include \"a.hpp\"\nint ok() { return 0; }\n");
    t_live.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": t_live.0.to_string_lossy(),
            "file": tu_live.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-c", tu_live.to_string_lossy()]
        }])
        .to_string(),
    );
    let r_live = run_strict_typecheck(&t_live, hdr_live);
    assert!(matches!(
        r_live.outcome.verdict,
        Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.message.contains("BROKEN_HEADER"))
    ));
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_rejects_working_directory_flag_two_file_control() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let run_case = |label: &str, args: serde_json::Value| {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(workdir_ctrl)\n");
        tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
        let root_a = tree.write("a.cpp", "int x = missing;\n");
        tree.write("other/a.cpp", "int ok() { return 0; }\n");
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": "a.cpp",
                "arguments": args
            }])
            .to_string(),
        );
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges {
            files: vec![root_a],
        };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint];
        CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
    };

    let joined = run_case(
        "r3-b2-joined",
        serde_json::json!(["clang++", "-working-directory=other", "-c", "a.cpp"]),
    );
    let separate = run_case(
        "r3-b2-separate",
        serde_json::json!(["clang++", "-working-directory", "other", "-c", "a.cpp"]),
    );
    let clean = run_case(
        "r3-b2-control",
        serde_json::json!(["clang++", "-c", "a.cpp"]),
    );

    for (name, run) in [("joined", joined), ("separate", separate)] {
        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "{name}: {run:?}"
        );
        assert!(
            run.checks.iter().any(|c| c.status == CheckStatus::Skipped),
            "{name} must be skipped/uncovered: {:?}",
            run.checks
        );
    }
    assert!(matches!(
        clean.outcome.verdict,
        Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.message.contains("missing"))
    ));
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_dep_probe_honors_project_env_and_bounded_timeout() {
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::config::env::ProjectEnvRunner;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    // 1. [env] CPLUS_INCLUDE_PATH="{root}/selected" must affect -M identically to syntax check.
    let tree = Tree::new("r3-m2-env");
    tree.write("CMakeLists.txt", "project(env_probe)\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\ntypecheck = \"clang\"\n[env]\nCPLUS_INCLUDE_PATH = \"{root}/selected\"\n",
    );
    tree.write("selected/gate.hpp", "// gate present via project env\n");
    let hdr = tree.write("a.hpp", "#error BROKEN_HEADER\n");
    let tu = tree.write(
        "a.cpp",
        "#if !__has_include(<gate.hpp>)\n#include \"a.hpp\"\n#endif\nint ok() { return 0; }\n",
    );
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-c", tu.to_string_lossy()]
        }])
        .to_string(),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&clangxx_bin),
    );
    let runner = ProjectEnvRunner::new(ProcessRunner, llvm_host_path(&clangxx_bin));
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Typecheck];
    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "expected strict failure for uncovered a.hpp when gate.hpp is visible via [env]: {run:?}"
    );
    assert!(
        run.checks
            .iter()
            .any(|c| c.kind == CheckKind::Typecheck && c.status == CheckStatus::Skipped),
        "expected skipped coverage for a.hpp, got: {:?}",
        run.checks
    );

    // 2. Bounded timeout: a slow clang++ wrapper must be killed within timeout and mark header uncovered.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;

        let slow_tree = Tree::new("r3-m2-timeout");
        slow_tree.write("CMakeLists.txt", "project(timeout_probe)\n");
        let wrapper = slow_tree.write("tools/clang++", "#!/bin/sh\nsleep 10\n");
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        slow_tree.write("a.hpp", "int a();\n");
        let tu_slow = slow_tree.write("a.cpp", "#include \"a.hpp\"\nint ok() { return 0; }\n");
        slow_tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": slow_tree.0.to_string_lossy(),
                "file": tu_slow.to_string_lossy(),
                "arguments": ["tools/clang++", "-c", tu_slow.to_string_lossy()]
            }])
            .to_string(),
        );
        let det = Ecosystems::from_env();
        let short_tool = Tool {
            name: "clang".into(),
            kind: CheckKind::Typecheck,
            command: CommandSpec::new(
                "clang++",
                vec![Arg::Targets],
                &slow_tree.0,
                Duration::from_millis(250),
            ),
        };
        let started = Instant::now();
        let spec =
            det.specialize_with_coverage(&slow_tree.project(), &short_tool, &["a.hpp".into()]);
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(3),
            "slow -M probe was not bounded by timeout: took {elapsed:?}"
        );
        assert!(spec.commands.is_empty());
        assert_eq!(spec.skipped.len(), 1);
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_tidy_ffunction_sections_and_unknown_flag_ifndef_clang_uncovered() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    for (label, flag) in [
        ("r3-m3-ffunc", "-ffunction-sections"),
        ("r3-m3-unknown", "-funknown-vendor-flag"),
    ] {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(m3)\n");
        tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
        let hdr = tree.write("a.hpp", "#error BROKEN_HEADER\n");
        let tu = tree.write(
            "a.cpp",
            "#ifndef __clang__\n#include \"a.hpp\"\n#endif\nint ok() { return 0; }\n",
        );
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": tu.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), flag, "-c", tu.to_string_lossy()]
            }])
            .to_string(),
        );
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint];
        let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "{label}: {run:?}"
        );
        assert!(
            run.checks
                .iter()
                .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped),
            "{label}: expected skipped lint check for inactive guarded header: {:?}",
            run.checks
        );
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_absolute_tu_reports_relative_include_header_warning() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::Verdict;

    let tree = Tree::new("r3-m4-abs-tu");
    tree.write("CMakeLists.txt", "project(m4)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    let hdr = tree.write("include/a.hpp", "inline int* a = 0;\n");
    let tu = tree.write(
        "src/a.cpp",
        "#include \"../include/a.hpp\"\nint f() { return a != nullptr; }\n",
    );
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", tu.to_string_lossy()]
        }])
        .to_string(),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint];
    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    assert!(
        matches!(
            run.outcome.verdict,
            Verdict::Fail(ref rep)
                if rep.findings().iter().any(|f| f.rule.as_deref() == Some("modernize-use-nullptr"))
        ),
        "expected modernize-use-nullptr from ../include/a.hpp under absolute TU, got: {run:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_yaml_comment_header_filter_preserves_baseline_parity() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{ChangeSource, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::session::{ChangedLines, LineRange};
    use hookah_domain::verdict::Verdict;

    struct LineThreeChanges(std::path::PathBuf);
    impl ChangeSource for LineThreeChanges {
        fn changed_lines(
            &self,
            _: &std::path::Path,
            _: &std::path::Path,
        ) -> Result<ChangedLines, hookah_application::error::PortError> {
            Ok(ChangedLines::Ranges(vec![LineRange::new(3, 3).unwrap()]))
        }
        fn line_count(
            &self,
            _: &std::path::Path,
        ) -> Result<usize, hookah_application::error::PortError> {
            Ok(4)
        }
        fn changed_files(
            &self,
            _: &std::path::Path,
        ) -> Result<Vec<std::path::PathBuf>, hookah_application::error::PortError> {
            Ok(vec![self.0.clone()])
        }
    }

    let tree = Tree::new("r3-m5-yaml");
    tree.write("CMakeLists.txt", "project(m5)\n");
    tree.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: '.*' # include project headers\n",
    );
    tree.write("a.hpp", "inline int a_val = 1;\n");
    tree.write("other.hpp", "inline int* old_ptr = 0;\n");
    let tu = tree.write(
        "a.cpp",
        "#include \"a.hpp\"\n#include \"other.hpp\"\nint f() { return a_val; }\n",
    );
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", tu.to_string_lossy()]
        }])
        .to_string(),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let changes = LineThreeChanges(tu.clone());
    let noop = super::NoopPorts;
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };

    ComputeBaseline::new(ports).run(&tree.0, "s-m5").unwrap();
    tree.write(
        "a.cpp",
        "#include \"a.hpp\"\n#include \"other.hpp\"\n// comment-only edit\nint f() { return a_val; }\n",
    );
    let edit = CheckEdit::new(ports, 20)
        .run(&EditRequest::new(&tu, &tree.0).with_session(Some("s-m5".into())));

    assert_eq!(
        edit.verdict,
        Verdict::Pass,
        "pre-existing other.hpp warning must be suppressed by baseline even with YAML inline comment: {edit:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_symlink_alias_attributes_warning_to_changed_file() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::{ChangeSource, Ports};
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::session::{ChangedLines, LineRange};
    use hookah_domain::verdict::Verdict;

    struct LineOneChanges(std::path::PathBuf);
    impl ChangeSource for LineOneChanges {
        fn changed_lines(
            &self,
            _: &std::path::Path,
            _: &std::path::Path,
        ) -> Result<ChangedLines, hookah_application::error::PortError> {
            Ok(ChangedLines::Ranges(vec![LineRange::new(1, 1).unwrap()]))
        }
        fn line_count(
            &self,
            _: &std::path::Path,
        ) -> Result<usize, hookah_application::error::PortError> {
            Ok(1)
        }
        fn changed_files(
            &self,
            _: &std::path::Path,
        ) -> Result<Vec<std::path::PathBuf>, hookah_application::error::PortError> {
            Ok(vec![self.0.clone()])
        }
    }

    let tree = Tree::new("r3-m6-alias");
    tree.write("CMakeLists.txt", "project(m6)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    let a = tree.write("a.cpp", "int* p = 0;\n");
    symlink(&a, tree.0.join("alias.cpp")).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": "a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "alias.cpp"]
        }])
        .to_string(),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = LineOneChanges(a);
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint];
    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    assert!(
        matches!(
            run.outcome.verdict,
            Verdict::Fail(ref rep)
                if rep.findings().iter().any(|f| {
                    f.location.path == std::path::Path::new("a.cpp")
                        && f.rule.as_deref() == Some("modernize-use-nullptr")
                })
        ),
        "expected symlink alias warning attributed to a.cpp under changed-line filter, got: {run:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_source_containing_compdb_error_string_reports_genuine_warning() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::Verdict;

    let tree = Tree::new("r3-m7-gutter");
    tree.write("CMakeLists.txt", "project(m7)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    let a = tree.write(
        "a.cpp",
        "const char* text = \"Error while trying to load a compilation database\"; int *s = 0;\n",
    );
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": a.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", a.to_string_lossy()]
        }])
        .to_string(),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![a] };
    let noop = super::NoopPorts;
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

    assert!(
        matches!(
            assist.outcome.verdict,
            Verdict::Fail(ref rep)
                if rep.findings().iter().any(|f| f.rule.as_deref() == Some("modernize-use-nullptr"))
        ),
        "source excerpt containing compdb error phrase must not mask real finding: {assist:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn partial_baseline_with_relative_directory_rows_leaks_zero_tidy_db_dirs() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_adapters::store::cache_dir::project_cache_dir;
    use hookah_application::ports::{BaselineState, BaselineStore, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;

    let tree = Tree::new("r3-n1-leak");
    tree.write("CMakeLists.txt", "project(n1)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    tree.write(".hookah.toml", "[slop]\nmode = \"warn\"\n");
    let a = tree.write("a.cpp", "int ok() { return 0; }\n");
    let b = tree.write("b.cpp", "int other() { return 1; }\n");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([
            {"directory": ".", "file": "a.cpp", "arguments": ["clang++", "-c", "a.cpp"]},
            {"directory": ".", "file": "b.cpp", "arguments": ["clang++", "-c", "a.cpp"]}
        ])
        .to_string(),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let changes = super::StaticChanges { files: vec![a, b] };
    let noop = super::NoopPorts;
    let slop = hookah_adapters::slop::ConfiguredSlopAnalyzer::new(llvm_host_path(&tidy_bin));
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };

    ComputeBaseline::new(ports).run(&tree.0, "s-n1").unwrap();
    let BaselineState::Ready(base) = baselines.state(&tree.0, "s-n1") else {
        panic!("expected ready baseline with uncovered Lint");
    };
    assert!(!base.covers_kind(CheckKind::Lint));
    if let Ok(cache_dir) = project_cache_dir(&tree.0)
        && cache_dir.is_dir()
    {
        let leaked: Vec<_> = std::fs::read_dir(&cache_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("tidy-db-"))
            .collect();
        assert!(
            leaked.is_empty(),
            "leaked tidy-db-* cache dirs after partial baseline: {leaked:?}"
        );
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_format_ignore_matches_native_brackets_and_dotslash() {
    let fmt_bin = require_llvm_bin("clang-format");
    use std::process::Command;

    use hookah_adapters::ecosystems::cache::CacheConfig;

    for (label, ignore_text) in [
        ("r3-n2-brackets", "*.cpp\n!f[o]o.cpp\n"),
        ("r3-n2-dotslash", "*.cpp\n!./foo.cpp\n"),
    ] {
        let native = Tree::new(&format!("{label}-native"));
        native.write(".clang-format", "BasedOnStyle: LLVM\n");
        native.write(".clang-format-ignore", ignore_text);
        native.write("foo.cpp", "int  x=1;\n");
        native.write("bar.cpp", "int  y=2;\n");
        let status = Command::new(&fmt_bin)
            .args([
                "-i",
                "--style=file",
                "--fallback-style=none",
                "foo.cpp",
                "bar.cpp",
            ])
            .current_dir(&native.0)
            .status()
            .unwrap();
        assert!(status.success());
        let native_foo_changed =
            std::fs::read_to_string(native.0.join("foo.cpp")).unwrap() != "int  x=1;\n";
        let native_bar_changed =
            std::fs::read_to_string(native.0.join("bar.cpp")).unwrap() != "int  y=2;\n";

        let hookah = Tree::new(&format!("{label}-hookah"));
        hookah.write(".clang-format", "BasedOnStyle: LLVM\n");
        hookah.write(".clang-format-ignore", ignore_text);
        hookah.write("foo.cpp", "int  x=1;\n");
        hookah.write("bar.cpp", "int  y=2;\n");
        let det = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&fmt_bin),
        );
        let fmt_tool = cpp_tool(&hookah, "clang-format", CheckKind::Format);
        let spec = det.specialize_with_coverage(
            &hookah.project(),
            &fmt_tool,
            &["foo.cpp".into(), "bar.cpp".into()],
        );
        let covered: Vec<String> = spec.commands.into_iter().flat_map(|c| c.covered).collect();

        assert!(
            native_foo_changed,
            "{label}: native clang-format should format foo.cpp"
        );
        assert!(
            !native_bar_changed,
            "{label}: native clang-format should ignore bar.cpp"
        );
        assert_eq!(
            covered,
            vec!["foo.cpp"],
            "{label}: Hookah must match native clang-format-ignore"
        );
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_external_depfile_from_different_env_never_overrides_project_env_probe() {
    let clangxx_bin = require_llvm_bin("clang++");
    use std::process::Command;

    use hookah_adapters::config::env::ProjectEnvRunner;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r4-m2-depfile-env");
    tree.write("CMakeLists.txt", "project(r4m2)\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\ntypecheck = \"clang\"\n[env]\nCPLUS_INCLUDE_PATH = \"{root}/selected\"\n",
    );
    tree.write("selected/gate.hpp", "// present only under project env\n");
    let hdr = tree.write("a.hpp", "int ok_h = 1;\n");
    let tu = tree.write(
        "a.cpp",
        "#if !__has_include(<gate.hpp>)\n#include \"a.hpp\"\n#endif\nint ok() { return 0; }\n",
    );
    let dep = tree.0.join("a.d");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [
                clangxx_bin.to_string_lossy(),
                "-MMD", "-MF", dep.to_string_lossy(),
                "-c", tu.to_string_lossy()
            ]
        }])
        .to_string(),
    );

    // Run an external build AFTER writing config and compile_commands.json WITHOUT project [env].
    std::thread::sleep(std::time::Duration::from_millis(25));
    let status = Command::new(&clangxx_bin)
        .args(["-MMD", "-MF"])
        .arg(&dep)
        .args(["-c", "-o"])
        .arg(tree.0.join("a.o"))
        .arg(&tu)
        .env_remove("CPLUS_INCLUDE_PATH")
        .current_dir(&tree.0)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(std::fs::read_to_string(&dep).unwrap().contains("a.hpp"));

    // Break a.hpp: project-aware -M omits a.hpp, so strict typecheck must skip/fail rather than trust a.d.
    std::fs::write(&hdr, "#error BROKEN_HEADER\n").unwrap();
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&clangxx_bin),
    );
    let runner = ProjectEnvRunner::new(ProcessRunner, llvm_host_path(&clangxx_bin));
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Typecheck];
    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "R4-M2: external a.d without project [env] must not falsely certify broken a.hpp: {run:?}"
    );
    assert!(
        run.checks
            .iter()
            .any(|c| c.kind == CheckKind::Typecheck && c.status == CheckStatus::Skipped),
        "R4-M2: expected skipped typecheck record, got: {:?}",
        run.checks
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_timed_out_candidate_marks_ambiguous_header_uncovered() {
    let real_clangxx = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;

    let tree = Tree::new("r4-m3-timeout-ambig");
    tree.write("CMakeLists.txt", "project(r4m3)\n");
    tree.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    tree.write(
        "a.hpp",
        "#ifdef BAD\nint broken = missing_ident;\n#else\nint ok_h = 0;\n#endif\n",
    );
    let bar = tree.write(
        "bar/a.cpp",
        "#include \"../a.hpp\"\nint b() { return 0; }\n",
    );
    let foo = tree.write(
        "foo/a.cpp",
        "#include \"../a.hpp\"\nint f() { return 0; }\n",
    );

    // Wrapper delays ONLY bar/a.cpp during -M so bar/a.cpp times out while foo/a.cpp succeeds quickly.
    let wrapper = tree.write(
        "tools/clang++",
        &format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    *bar/a.cpp) sleep 3 ;;\n  esac\ndone\nexec {:?} \"$@\"\n",
            real_clangxx
        ),
    );
    super::mark_executable(&wrapper);
    tree.write(
        "compile_commands.json",
        &serde_json::json!([
            {
                "directory": tree.0.to_string_lossy(),
                "file": bar.to_string_lossy(),
                "arguments": ["tools/clang++", "-DBAD=1", "-c", bar.to_string_lossy()]
            },
            {
                "directory": tree.0.to_string_lossy(),
                "file": foo.to_string_lossy(),
                "arguments": ["tools/clang++", "-DBAD=0", "-c", foo.to_string_lossy()]
            }
        ])
        .to_string(),
    );

    let det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&real_clangxx),
    );
    let clang_tool = Tool {
        name: "clang".into(),
        kind: CheckKind::Typecheck,
        command: CommandSpec::new(
            wrapper.to_string_lossy(),
            vec![Arg::Targets],
            &tree.0,
            Duration::from_millis(400),
        ),
    };
    let spec = det.specialize_with_coverage(&tree.project(), &clang_tool, &["a.hpp".into()]);

    assert!(
        spec.commands.is_empty(),
        "R4-M3: timed-out candidate must prevent certifying a.hpp via foo/a.cpp alone: {spec:?}"
    );
    assert_eq!(spec.skipped.len(), 1);
    assert_eq!(spec.skipped[0].targets, vec!["a.hpp"]);
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_and_tidy_share_dep_probe_cache_across_tools_and_baseline() {
    let real_clangxx = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;

    let tree = Tree::new("r4-m4-shared-cache");
    tree.write("CMakeLists.txt", "project(r4m4)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let log_file = tree.0.join("probe.log");
    let wrapper = tree.write(
        "tools/clang++",
        &format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"-H\" ]; then\n    echo probe >> {:?}\n    break\n  fi\ndone\nexec {:?} \"$@\"\n",
            log_file, real_clangxx
        ),
    );
    super::mark_executable(&wrapper);
    let hdr = tree.write("a.hpp", "inline int a_val = 1;\n");
    let tu = tree.write("a.cpp", "#include \"a.hpp\"\nint f() { return a_val; }\n");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": ["tools/clang++", "-std=c++17", "-c", tu.to_string_lossy()]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let changes = super::StaticChanges {
        files: vec![hdr.clone()],
    };
    let noop = super::NoopPorts;
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };

    // 1. Baseline runs discovery + tidy specialization -> must probe at most ONCE.
    ComputeBaseline::new(ports).run(&tree.0, "s-r4m4").unwrap();
    let baseline_probes = std::fs::read_to_string(&log_file)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(
        baseline_probes, 1,
        "R4-M4: baseline discovery + specialization must probe a.cpp once, got {baseline_probes}"
    );

    // 2. Fresh adapter running BOTH clang-tidy AND clang on a.hpp -> must probe at most ONCE total.
    let _ = std::fs::remove_file(&log_file);
    let detector2 = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let ports2 = Ports {
        detector: &detector2,
        ..ports
    };
    let run = CheckSession::new(ports2, 20)
        .run_detailed(&StopRequest::new(&tree.0), &CheckPolicy::strict());
    assert_eq!(
        run.outcome.verdict,
        hookah_domain::verdict::Verdict::Pass,
        "unexpected run: {run:?}"
    );
    let check_probes = std::fs::read_to_string(&log_file)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(
        check_probes, 1,
        "R4-M4: combined clang-tidy + clang check on a.hpp must probe a.cpp once, got {check_probes}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_fallback_rejects_c17_if_true_and_cpp23_elifdef() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clang_bin = require_llvm_bin("clang");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let run_case = |label: &str,
                    driver: &std::path::Path,
                    std_flag: &str,
                    hdr_rel: &str,
                    tu_rel: &str,
                    tu_code: &str| {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(r4m5)\n");
        tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
        let hdr = tree.write(hdr_rel, "#error BROKEN_INACTIVE_HEADER\n");
        let tu = tree.write(tu_rel, tu_code);
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": tu.to_string_lossy(),
                "arguments": [
                    driver.to_string_lossy(),
                    std_flag,
                    "-fno-sanitize=all",
                    "-c",
                    tu.to_string_lossy()
                ]
            }])
            .to_string(),
        );
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint];
        CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
    };

    let c17 = run_case(
        "r4-m5-c17",
        &clang_bin,
        "-std=c17",
        "a.h",
        "a.c",
        "#if true\n#include \"a.h\"\n#endif\nint ok(void) { return 0; }\n",
    );
    let cpp23 = run_case(
        "r4-m5-cpp23",
        &clangxx_bin,
        "-std=c++23",
        "a.hpp",
        "a.cpp",
        "#if 1\nint ok = 1;\n#elifdef UNKNOWN_MACRO\n#include \"a.hpp\"\n#endif\n",
    );

    for (label, run) in [("C17 #if true", c17), ("C++23 #elifdef", cpp23)] {
        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R4-M5 ({label}): inactive conditional include must stay uncovered: {run:?}"
        );
        assert!(
            run.checks
                .iter()
                .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped),
            "R4-M5 ({label}): expected skipped lint record, got: {:?}",
            run.checks
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_captures_transitive_dot_segment_and_symlink_header_findings() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::Verdict;

    for (label, tidy_cfg, include_line) in [
        (
            "r4-m6-transitive-default",
            "Checks: '-*,modernize-use-nullptr'\n",
            "#include \"../mid/m.hpp\"\n",
        ),
        (
            "r4-m6-transitive-empty-hfr",
            "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: ''\n",
            "#include \"../mid/m.hpp\"\n",
        ),
        (
            "r4-m6-dot-segment",
            "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: ''\n",
            "#include \"../include/./a.hpp\"\n",
        ),
        (
            "r4-m6-symlink",
            "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: ''\n",
            "#include \"../include/alias.hpp\"\n",
        ),
    ] {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(r4m6)\n");
        tree.write(".clang-tidy", tidy_cfg);
        let hdr = tree.write("include/a.hpp", "inline int* a = 0;\n");
        tree.write("include/unrelated.hpp", "inline int* ignored = 0;\n");
        tree.write("mid/m.hpp", "#include \"../include/a.hpp\"\n");
        symlink(&hdr, tree.0.join("include/alias.hpp")).unwrap();
        let tu = tree.write(
            "src/a.cpp",
            &format!(
                "{include_line}#include \"../include/unrelated.hpp\"\nint f() {{ return a != nullptr; }}\n"
            ),
        );
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": tu.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", tu.to_string_lossy()]
            }])
            .to_string(),
        );
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint];
        let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

        assert!(
            matches!(
                run.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                    f.location.path == std::path::Path::new("include/a.hpp")
                        && f.location.line == Some(1)
                        && f.rule.as_deref() == Some("modernize-use-nullptr")
                })
            ),
            "R4-M6 ({label}): expected include/a.hpp:1 modernize-use-nullptr, got: {run:?}"
        );
        if tidy_cfg.contains("HeaderFilterRegex: ''")
            && let Verdict::Fail(ref rep) = run.outcome.verdict
        {
            assert!(
                !rep.findings()
                    .iter()
                    .any(|f| f.location.path == std::path::Path::new("include/unrelated.hpp")),
                "R4-M6 ({label}): empty HeaderFilterRegex must not leak unrelated.hpp: {rep:?}"
            );
        }
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_valid_yaml_forms_preserve_baseline_parity() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{ChangeSource, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::session::{ChangedLines, LineRange};
    use hookah_domain::verdict::Verdict;

    struct LineThreeChanges(std::path::PathBuf);
    impl ChangeSource for LineThreeChanges {
        fn changed_lines(
            &self,
            _: &std::path::Path,
            _: &std::path::Path,
        ) -> Result<ChangedLines, hookah_application::error::PortError> {
            Ok(ChangedLines::Ranges(vec![LineRange::new(3, 3).unwrap()]))
        }
        fn line_count(
            &self,
            _: &std::path::Path,
        ) -> Result<usize, hookah_application::error::PortError> {
            Ok(4)
        }
        fn changed_files(
            &self,
            _: &std::path::Path,
        ) -> Result<Vec<std::path::PathBuf>, hookah_application::error::PortError> {
            Ok(vec![self.0.clone()])
        }
    }

    for (label, yaml) in [
        (
            "r4-m7-indented",
            "  Checks: '-*,modernize-use-nullptr'\n  HeaderFilterRegex: '.*'\n",
        ),
        (
            "r4-m7-flow",
            "{Checks: '-*,modernize-use-nullptr', HeaderFilterRegex: '.*'}\n",
        ),
        (
            "r4-m7-hex-escape",
            "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: \"\\x2e*\"\n",
        ),
    ] {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(r4m7)\n");
        tree.write(".clang-tidy", yaml);
        tree.write("a.hpp", "inline int a_val = 1;\n");
        tree.write("other.hpp", "inline int* old_ptr = 0;\n");
        let tu = tree.write(
            "a.cpp",
            "#include \"a.hpp\"\n#include \"other.hpp\"\nint f() { return a_val; }\n",
        );
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": tu.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", tu.to_string_lossy()]
            }])
            .to_string(),
        );
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
        let changes = LineThreeChanges(tu.clone());
        let noop = super::NoopPorts;
        let ports = Ports {
            locator: &locator,
            detector: &detector,
            runner: &ProcessRunner,
            changes: &changes,
            hasher: &noop,
            baselines: &baselines,
            spawner: &noop,
            statuses: &noop,
            slop: &noop,
        };

        ComputeBaseline::new(ports).run(&tree.0, label).unwrap();
        tree.write(
            "a.cpp",
            "#include \"a.hpp\"\n#include \"other.hpp\"\n// comment-only edit\nint f() { return a_val; }\n",
        );
        let edit = CheckEdit::new(ports, 20)
            .run(&EditRequest::new(&tu, &tree.0).with_session(Some(label.into())));

        assert_eq!(
            edit.verdict,
            Verdict::Pass,
            "R4-M7 ({label}): valid YAML must preserve baseline parity on comment-only edit: {edit:?}"
        );
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_format_ignore_matches_native_caret_and_leading_slash_patterns() {
    let fmt_bin = require_llvm_bin("clang-format");
    use std::process::Command;

    use hookah_adapters::ecosystems::cache::CacheConfig;

    for (label, ignore_text, expect_foo_formatted) in [
        ("r4-n1-caret", "f[^z]o.cpp\n", true),
        ("r4-n1-bang", "f[!z]o.cpp\n", false),
        ("r4-n2-slash-literal", "/foo.cpp\n", true),
        ("r4-n2-slash-bracket", "/f[o]o.cpp\n", true),
        ("r4-n2-dotslash-neg", "*.cpp\n!./foo.cpp\n", true),
    ] {
        let native = Tree::new(&format!("{label}-native"));
        native.write(".clang-format", "BasedOnStyle: LLVM\n");
        native.write(".clang-format-ignore", ignore_text);
        native.write("foo.cpp", "int  x=1;\n");
        let status = Command::new(&fmt_bin)
            .args(["-i", "--style=file", "--fallback-style=none", "foo.cpp"])
            .current_dir(&native.0)
            .status()
            .unwrap();
        assert!(status.success());
        let native_formatted =
            std::fs::read_to_string(native.0.join("foo.cpp")).unwrap() != "int  x=1;\n";

        let hookah = Tree::new(&format!("{label}-hookah"));
        hookah.write(".clang-format", "BasedOnStyle: LLVM\n");
        hookah.write(".clang-format-ignore", ignore_text);
        hookah.write("foo.cpp", "int  x=1;\n");
        let det = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&fmt_bin),
        );
        let fmt_tool = cpp_tool(&hookah, "clang-format", CheckKind::Format);
        let spec = det.specialize_with_coverage(&hookah.project(), &fmt_tool, &["foo.cpp".into()]);
        let hookah_formatted = !spec.commands.is_empty();

        assert_eq!(
            native_formatted, expect_foo_formatted,
            "{label}: unexpected native clang-format behavior"
        );
        assert_eq!(
            hookah_formatted, native_formatted,
            "{label}: Hookah diverged from native clang-format"
        );
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_empty_filter_keeps_compiler_errors_and_handles_warnings_as_errors() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{ChangeSource, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::{EditRequest, StopRequest};
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::session::{ChangedLines, LineRange};
    use hookah_domain::verdict::Verdict;

    struct SingleLineChange(std::path::PathBuf, u32);
    impl ChangeSource for SingleLineChange {
        fn changed_lines(
            &self,
            _: &std::path::Path,
            _: &std::path::Path,
        ) -> Result<ChangedLines, hookah_application::error::PortError> {
            Ok(ChangedLines::Ranges(vec![
                LineRange::new(self.1, self.1).unwrap(),
            ]))
        }
        fn line_count(
            &self,
            _: &std::path::Path,
        ) -> Result<usize, hookah_application::error::PortError> {
            Ok(4)
        }
        fn changed_files(
            &self,
            _: &std::path::Path,
        ) -> Result<Vec<std::path::PathBuf>, hookah_application::error::PortError> {
            Ok(vec![self.0.clone()])
        }
    }

    // Part A (R5-B3): HeaderFilterRegex: '' must NEVER drop compiler errors in other.hpp
    // in either edit or stop phase after a foreground baseline.
    let tree = Tree::new("r5-b3-compiler-err");
    tree.write("CMakeLists.txt", "project(r5b3)\n");
    tree.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: ''\n",
    );
    let hdr = tree.write(
        "a.hpp",
        "inline int* old = 0;\n\nstruct A { static const int value = 1; };\n",
    );
    tree.write("other.hpp", "inline int y = A::value;\n");
    let tu = tree.write(
        "a.cpp",
        "#include \"a.hpp\"\n#include \"other.hpp\"\nint f() { return y; }\n",
    );
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", tu.to_string_lossy()]
        }])
        .to_string(),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let changes = SingleLineChange(hdr.clone(), 3);
    let noop = super::NoopPorts;
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };

    ComputeBaseline::new(ports).run(&tree.0, "r5-b3").unwrap();
    tree.write("a.hpp", "inline int* old = 0;\n\nstruct A {};\n");
    let mut strict = CheckPolicy::strict();
    strict.required_checks = vec![CheckKind::Lint];

    let edit_run = CheckEdit::new(ports, 20).run_detailed(
        &EditRequest::new(&hdr, &tree.0).with_session(Some("r5-b3".into())),
        &strict,
    );
    let stop_run = CheckSession::new(ports, 20).run_detailed(
        &StopRequest::new(&tree.0).with_session(Some("r5-b3".into())),
        &strict,
    );

    for (phase, run) in [("edit", edit_run), ("stop", stop_run)] {
        assert!(
            matches!(
                run.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                    f.location.path == std::path::Path::new("other.hpp")
                        && f.location.line == Some(1)
                        && f.rule.as_deref() == Some("clang-diagnostic-error")
                })
            ),
            "R5-B3 ({phase}): compiler error at other.hpp:1 must block, got: {run:?}"
        );
    }

    // Part B (R5-M10): HeaderFilterRegex: '' + WarningsAsErrors: '*' with clean a.hpp and
    // unrelated warning in other.hpp must pass cleanly (no fabricated tool error).
    let wae = Tree::new("r5-m10-wae");
    wae.write("CMakeLists.txt", "project(r5m10)\n");
    wae.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: ''\nWarningsAsErrors: '*'\n",
    );
    let wae_hdr = wae.write(
        "a.hpp",
        "inline int ok = 1;\nstruct A { static const int value = 1; };\n",
    );
    wae.write(
        "other.hpp",
        "inline int* old = 0;\ninline int y = A::value;\n",
    );
    let wae_tu = wae.write(
        "a.cpp",
        "#include \"a.hpp\"\n#include \"other.hpp\"\nint f() { return ok + y; }\n",
    );
    wae.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": wae.0.to_string_lossy(),
            "file": wae_tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", wae_tu.to_string_lossy()]
        }])
        .to_string(),
    );
    let wae_det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let wae_changes = super::StaticChanges {
        files: vec![wae_hdr.clone()],
    };
    let wae_ports = Ports {
        locator: &locator,
        detector: &wae_det,
        runner: &ProcessRunner,
        changes: &wae_changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };
    let wae_clean =
        CheckSession::new(wae_ports, 20).run_detailed(&StopRequest::new(&wae.0), &strict);
    assert_eq!(
        wae_clean.outcome.verdict,
        Verdict::Pass,
        "R5-M10: clean a.hpp with WarningsAsErrors='*' and old warning in other.hpp must pass: {wae_clean:?}"
    );

    // Part C (R5-M10 + R5-B3 paired): breaking other.hpp under WarningsAsErrors='*' still blocks!
    wae.write("a.hpp", "inline int ok = 1;\nstruct A {};\n");
    let wae_broken =
        CheckSession::new(wae_ports, 20).run_detailed(&StopRequest::new(&wae.0), &strict);
    assert!(
        matches!(
            wae_broken.outcome.verdict,
            Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("other.hpp")
                    && f.rule.as_deref() == Some("clang-diagnostic-error")
            })
        ),
        "R5-M10+B3: genuine compiler error under WarningsAsErrors='*' must block: {wae_broken:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_rejects_untrusted_depfile_and_unsupported_flag_conditionals() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clang_bin = require_llvm_bin("clang");
    let clangxx_bin = require_llvm_bin("clang++");
    use std::process::Command;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let mut strict = CheckPolicy::strict();
    strict.required_checks = vec![CheckKind::Lint];

    // R5-M4: External a.d built without CPLUS_INCLUDE_PATH must NOT certify broken a.hpp
    // when -fno-sanitize=all prevents sanitized -M replay.
    let m4 = Tree::new("r5-m4-ext-dep");
    m4.write("CMakeLists.txt", "project(r5m4)\n");
    m4.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    m4.write("gate_dir/gate.hpp", "// gate\n");
    let m4_hdr = m4.write("a.hpp", "inline int ok = 1;\n");
    let m4_tu = m4.write(
        "a.cpp",
        "#if !__has_include(<gate.hpp>)\n#include \"a.hpp\"\n#endif\nint f() { return 0; }\n",
    );
    let m4_dep = m4.0.join("a.d");
    let m4_obj = m4.0.join("a.o");
    m4.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": m4.0.to_string_lossy(),
            "file": m4_tu.to_string_lossy(),
            "arguments": [
                clangxx_bin.to_string_lossy(),
                "-fno-sanitize=all",
                "-MMD",
                "-MF", m4_dep.to_string_lossy(),
                "-c", m4_tu.to_string_lossy(),
                "-o", m4_obj.to_string_lossy()
            ]
        }])
        .to_string(),
    );
    let status = Command::new(&clangxx_bin)
        .args([
            "-fno-sanitize=all",
            "-MMD",
            "-MF",
            m4_dep.to_str().unwrap(),
            "-c",
            m4_tu.to_str().unwrap(),
            "-o",
            m4_obj.to_str().unwrap(),
        ])
        .current_dir(&m4.0)
        .env_remove("CPLUS_INCLUDE_PATH")
        .status()
        .unwrap();
    assert!(status.success());
    assert!(std::fs::read_to_string(&m4_dep).unwrap().contains("a.hpp"));
    m4.write("a.hpp", "#error BAD\n");
    let llvm_dir = tidy_bin.parent().unwrap().to_string_lossy().into_owned();
    let gate_dir = m4.0.join("gate_dir").to_string_lossy().into_owned();
    let m4_det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| match k {
                "PATH" => Some(llvm_dir.clone()),
                "CPLUS_INCLUDE_PATH" => Some(gate_dir.clone()),
                _ => None,
            }),
            windows: cfg!(windows),
        },
    );
    let locator = FsLocator::with_home(None);
    let noop = super::NoopPorts;
    let m4_changes = super::StaticChanges {
        files: vec![m4_hdr],
    };
    let m4_ports = Ports {
        locator: &locator,
        detector: &m4_det,
        runner: &ProcessRunner,
        changes: &m4_changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };
    let m4_run = CheckSession::new(m4_ports, 20).run_detailed(&StopRequest::new(&m4.0), &strict);
    assert!(
        matches!(m4_run.outcome.verdict, Verdict::Fail(_)),
        "R5-M4: external depfile under inherited env must never certify broken a.hpp: {m4_run:?}"
    );
    assert!(
        m4_run
            .checks
            .iter()
            .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped),
        "R5-M4: expected skipped lint record, got: {:?}",
        m4_run.checks
    );

    // R5-M5: bar/a.cpp (#if BAD with -DBAD=1 -fno-sanitize=all) alongside foo/a.cpp (-DBAD=0)
    // must keep a.hpp uncovered (never pass via foo/a.cpp alone).
    let m5 = Tree::new("r5-m5-uncertain-cand");
    m5.write("CMakeLists.txt", "project(r5m5)\n");
    m5.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    let m5_hdr = m5.write("a.hpp", "#if BAD\nint n = missing;\n#endif\n");
    let bar = m5.write(
        "bar/a.cpp",
        "#if BAD\n#include \"../a.hpp\"\n#endif\nint b() { return 0; }\n",
    );
    let foo = m5.write(
        "foo/a.cpp",
        "#include \"../a.hpp\"\nint f() { return 0; }\n",
    );
    m5.write(
        "compile_commands.json",
        &serde_json::json!([
            {
                "directory": m5.0.to_string_lossy(),
                "file": bar.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-fno-sanitize=all", "-c", bar.to_string_lossy()]
            },
            {
                "directory": m5.0.to_string_lossy(),
                "file": foo.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", foo.to_string_lossy()]
            }
        ])
        .to_string(),
    );
    let m5_det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let m5_changes = super::StaticChanges {
        files: vec![m5_hdr],
    };
    let m5_ports = Ports {
        locator: &locator,
        detector: &m5_det,
        runner: &ProcessRunner,
        changes: &m5_changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };
    let m5_run = CheckSession::new(m5_ports, 20).run_detailed(&StopRequest::new(&m5.0), &strict);
    assert!(
        matches!(m5_run.outcome.verdict, Verdict::Fail(_)),
        "R5-M5: unprobed bar/a.cpp must block passing via foo/a.cpp alone: {m5_run:?}"
    );
    assert!(
        m5_run
            .checks
            .iter()
            .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped),
        "R5-M5: expected skipped lint record, got: {:?}",
        m5_run.checks
    );

    // R5-M8: C17 digraph %:if 0 / %:endif with -fno-sanitize=all must stay uncovered.
    let m8 = Tree::new("r5-m8-digraph");
    m8.write("CMakeLists.txt", "project(r5m8)\n");
    m8.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    let m8_hdr = m8.write("a.h", "#error BAD\n");
    let m8_tu = m8.write(
        "a.c",
        "%:if 0\n#include \"a.h\"\n%:endif\nint ok(void) { return 0; }\n",
    );
    m8.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": m8.0.to_string_lossy(),
            "file": m8_tu.to_string_lossy(),
            "arguments": [clang_bin.to_string_lossy(), "-std=c17", "-fno-sanitize=all", "-c", m8_tu.to_string_lossy()]
        }])
        .to_string(),
    );
    let m8_det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let m8_changes = super::StaticChanges {
        files: vec![m8_hdr],
    };
    let m8_ports = Ports {
        locator: &locator,
        detector: &m8_det,
        runner: &ProcessRunner,
        changes: &m8_changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };
    let m8_run = CheckSession::new(m8_ports, 20).run_detailed(&StopRequest::new(&m8.0), &strict);
    assert!(
        matches!(m8_run.outcome.verdict, Verdict::Fail(_)),
        "R5-M8: C17 digraph inactive include must stay uncovered: {m8_run:?}"
    );
    assert!(
        m8_run
            .checks
            .iter()
            .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped),
        "R5-M8: expected skipped lint record, got: {:?}",
        m8_run.checks
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_conflicting_candidate_rows_mark_header_uncovered() {
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r5-m6-conflict-rows");
    tree.write("CMakeLists.txt", "project(r5m6)\n");
    tree.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let hdr = tree.write("a.hpp", "#if BAD\nint n = missing;\n#endif\n");
    let bar = tree.write(
        "bar/a.cpp",
        "#include \"../a.hpp\"\nint b() { return 0; }\n",
    );
    let foo = tree.write(
        "foo/a.cpp",
        "#include \"../a.hpp\"\nint f() { return 0; }\n",
    );
    tree.write(
        "compile_commands.json",
        &serde_json::json!([
            {
                "directory": tree.0.to_string_lossy(),
                "file": bar.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", bar.to_string_lossy()]
            },
            {
                "directory": tree.0.to_string_lossy(),
                "file": bar.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", bar.to_string_lossy()]
            },
            {
                "directory": tree.0.to_string_lossy(),
                "file": foo.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", foo.to_string_lossy()]
            }
        ])
        .to_string(),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&clangxx_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Typecheck];

    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "R5-M6: conflicting rows for bar/a.cpp must leave a.hpp uncovered: {run:?}"
    );
    assert!(
        run.checks
            .iter()
            .any(|c| c.kind == CheckKind::Typecheck && c.status == CheckStatus::Skipped),
        "R5-M6: expected skipped typecheck record, got: {:?}",
        run.checks
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_probe_deadline_isolated_across_edits_and_short_circuits_slow_tus() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::Verdict;

    // Part A: 5.3s delayed before.cpp edit followed by a.hpp edit on the same adapter
    // must still probe and pass a.hpp cleanly.
    let tree = Tree::new("r5-m7-seq-edits");
    tree.write("CMakeLists.txt", "project(r5m7a)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    let before = tree.write("before.cpp", "int before() { return 0; }\n");
    let hdr = tree.write("a.hpp", "inline int ok = 1;\n");
    let tu = tree.write("a.cpp", "#include \"a.hpp\"\nint f() { return ok; }\n");
    let probe_log = tree.0.join("probes.log");
    let wrap_clang = tree.write(
        "wrap/clang++",
        &format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
            probe_log.display(),
            clangxx_bin.display()
        ),
    );
    let wrap_tidy = tree.write(
        "wrap/clang-tidy",
        &format!(
            "#!/bin/sh\ncase \"$*\" in *before.cpp*) sleep 5.3 ;; esac\nexec \"{}\" \"$@\"\n",
            tidy_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&wrap_tidy, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([
            {
                "directory": tree.0.to_string_lossy(),
                "file": before.to_string_lossy(),
                "arguments": [wrap_clang.to_string_lossy(), "-std=c++17", "-c", before.to_string_lossy()]
            },
            {
                "directory": tree.0.to_string_lossy(),
                "file": tu.to_string_lossy(),
                "arguments": [wrap_clang.to_string_lossy(), "-std=c++17", "-c", tu.to_string_lossy()]
            }
        ])
        .to_string(),
    );
    let path_str = format!(
        "{}:{}",
        tree.0.join("wrap").display(),
        tidy_bin.parent().unwrap().display()
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| path_str.clone())),
            windows: false,
        },
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges {
        files: vec![before.clone(), hdr.clone()],
    };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint];

    let edit1 =
        CheckEdit::new(ports, 20).run_detailed(&EditRequest::new(&before, &tree.0), &strict);
    assert_eq!(edit1.outcome.verdict, Verdict::Pass);
    assert!(
        !probe_log.exists(),
        "R5-M7: source-only edit must not spawn any -M probe"
    );

    let edit2 = CheckEdit::new(ports, 20).run_detailed(&EditRequest::new(&hdr, &tree.0), &strict);
    assert_eq!(
        edit2.outcome.verdict,
        Verdict::Pass,
        "R5-M7: a.hpp edit after 5.3s before.cpp edit must still probe and pass: {edit2:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&probe_log).unwrap().lines().count(),
        1,
        "R5-M7: a.hpp edit should run exactly one -M probe"
    );

    // Part B: 3 slow candidate TUs must short-circuit on the first timeout (1 probe, <= 2.5s).
    let slow = Tree::new("r5-m7-three-slow");
    slow.write("CMakeLists.txt", "project(r5m7b)\n");
    slow.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    slow.write("a.hpp", "inline int ok = 1;\n");
    let slow_log = slow.0.join("slow.log");
    let slow_clang = slow.write(
        "wrap/clang++",
        &format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\nsleep 3\nexec \"{}\" \"$@\"\n",
            slow_log.display(),
            clangxx_bin.display()
        ),
    );
    std::fs::set_permissions(&slow_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut entries = Vec::new();
    for dir_name in ["t1", "t2", "t3"] {
        let f = slow.write(
            &format!("{dir_name}/a.cpp"),
            "#include \"../a.hpp\"\nint f() { return ok; }\n",
        );
        entries.push(serde_json::json!({
            "directory": slow.0.to_string_lossy(),
            "file": f.to_string_lossy(),
            "arguments": [slow_clang.to_string_lossy(), "-std=c++17", "-c", f.to_string_lossy()]
        }));
    }
    slow.write(
        "compile_commands.json",
        &serde_json::Value::Array(entries).to_string(),
    );
    let slow_path = slow.0.join("wrap").to_string_lossy().into_owned();
    let slow_det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| slow_path.clone())),
            windows: false,
        },
    );
    let clang_tool = cpp_tool(&slow, "clang", CheckKind::Typecheck);
    let started = Instant::now();
    let spec = slow_det.specialize_with_coverage(&slow.project(), &clang_tool, &["a.hpp".into()]);
    let elapsed = started.elapsed();

    assert!(spec.commands.is_empty());
    assert_eq!(spec.skipped.len(), 1);
    assert_eq!(
        std::fs::read_to_string(&slow_log).unwrap().lines().count(),
        1,
        "R5-M7: 3 slow candidates must short-circuit after 1 timed-out probe"
    );
    assert!(
        elapsed < Duration::from_millis(2_500),
        "R5-M7: short-circuited 3-slow-TU edit took {elapsed:?} (must be < 2.5s)"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_custom_header_filter_preserves_relative_include_spellings() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::Verdict;

    for (label, include_line) in [
        ("r5-m9-trans", "#include \"../mid/m.hpp\"\n"),
        ("r5-m9-dot", "#include \"../include/./a.hpp\"\n"),
        ("r5-m9-alias", "#include \"../include/alias.hpp\"\n"),
    ] {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(r5m9)\n");
        tree.write(
            ".clang-tidy",
            "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: 'public/'\n",
        );
        let hdr = tree.write("include/a.hpp", "inline int* a = 0;\n");
        tree.write("mid/m.hpp", "#include \"../include/a.hpp\"\n");
        symlink(&hdr, tree.0.join("include/alias.hpp")).unwrap();
        let tu = tree.write(
            "src/a.cpp",
            &format!("{include_line}int f() {{ return a != nullptr; }}\n"),
        );
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": tu.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "src/a.cpp"]
            }])
            .to_string(),
        );
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint];
        let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

        assert!(
            matches!(
                run.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                    f.location.path == std::path::Path::new("include/a.hpp")
                        && f.location.line == Some(1)
                        && f.rule.as_deref() == Some("modernize-use-nullptr")
                })
            ),
            "R5-M9 ({label}): custom HeaderFilterRegex with relative -c src/a.cpp must report include/a.hpp:1: {run:?}"
        );
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_inherited_config_above_project_root_preserves_baseline_parity() {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let clangxx_bin = require_llvm_bin("clang++");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{ChangeSource, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::session::{ChangedLines, LineRange};
    use hookah_domain::verdict::Verdict;

    struct LineThree(std::path::PathBuf);
    impl ChangeSource for LineThree {
        fn changed_lines(
            &self,
            _: &std::path::Path,
            _: &std::path::Path,
        ) -> Result<ChangedLines, hookah_application::error::PortError> {
            Ok(ChangedLines::Ranges(vec![LineRange::new(3, 3).unwrap()]))
        }
        fn line_count(
            &self,
            _: &std::path::Path,
        ) -> Result<usize, hookah_application::error::PortError> {
            Ok(4)
        }
        fn changed_files(
            &self,
            _: &std::path::Path,
        ) -> Result<Vec<std::path::PathBuf>, hookah_application::error::PortError> {
            Ok(vec![self.0.clone()])
        }
    }

    // Place sole .clang-tidy ONE directory above the Hookah project root.
    let outer = Tree::new("r5-m11-parent-tidy");
    outer.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: '.*'\n",
    );
    let child_root = outer.0.join("child");
    outer.write("child/CMakeLists.txt", "project(r5m11)\n");
    outer.write("child/.hookah.toml", "[cpp]\nlint = \"clang-tidy\"\n");
    outer.write("child/a.hpp", "inline int a_val = 1;\n");
    outer.write("child/other.hpp", "inline int* old_ptr = 0;\n");
    let tu = outer.write(
        "child/a.cpp",
        "#include \"a.hpp\"\n#include \"other.hpp\"\n// baseline\nint f() { return a_val; }\n",
    );
    outer.write(
        "child/compile_commands.json",
        &serde_json::json!([{
            "directory": child_root.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", tu.to_string_lossy()]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let baselines = FileBaselineStore::in_dir(outer.0.join(".cache"));
    let changes = LineThree(tu.clone());
    let noop = super::NoopPorts;
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };

    ComputeBaseline::new(ports)
        .run(&child_root, "r5-m11")
        .unwrap();
    outer.write(
        "child/a.cpp",
        "#include \"a.hpp\"\n#include \"other.hpp\"\n// comment-only edit\nint f() { return a_val; }\n",
    );
    let edit = CheckEdit::new(ports, 20)
        .run(&EditRequest::new(&tu, &child_root).with_session(Some("r5-m11".into())));

    assert_eq!(
        edit.verdict,
        Verdict::Pass,
        "R5-M11: inherited .clang-tidy above project.root must preserve baseline parity: {edit:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_format_ignore_preserves_literal_absolute_patterns() {
    let fmt_bin = require_llvm_bin("clang-format");
    use std::process::Command;

    use hookah_adapters::ecosystems::cache::CacheConfig;

    for (label, pattern_fn, expect_formatted) in [
        (
            "r5-n1-abs-dot",
            (|root: &std::path::Path| format!("{}/./foo.cpp\n", root.display()))
                as fn(&std::path::Path) -> String,
            true,
        ),
        (
            "r5-n1-abs-double-slash",
            |root: &std::path::Path| format!("{}//foo.cpp\n", root.display()),
            true,
        ),
        (
            "r5-n1-abs-trailing-slash",
            |root: &std::path::Path| format!("{}/foo.cpp/\n", root.display()),
            true,
        ),
        (
            "r5-n1-abs-exact",
            |root: &std::path::Path| format!("{}/foo.cpp\n", root.display()),
            false,
        ),
        (
            "r5-n1-rel-dotslash",
            |_: &std::path::Path| "./foo.cpp\n".to_owned(),
            false,
        ),
    ] {
        let native = Tree::new(&format!("{label}-native"));
        native.write(".clang-format", "BasedOnStyle: LLVM\n");
        native.write(".clang-format-ignore", &pattern_fn(&native.0));
        let native_file = native.write("foo.cpp", "int  x=1;\n");
        let status = Command::new(&fmt_bin)
            .args([
                "-i",
                "--style=file",
                "--fallback-style=none",
                native_file.to_str().unwrap(),
            ])
            .current_dir(&native.0)
            .status()
            .unwrap();
        assert!(status.success());
        let native_formatted = std::fs::read_to_string(&native_file).unwrap() != "int  x=1;\n";

        let hookah = Tree::new(&format!("{label}-hookah"));
        hookah.write(".clang-format", "BasedOnStyle: LLVM\n");
        hookah.write(".clang-format-ignore", &pattern_fn(&hookah.0));
        hookah.write("foo.cpp", "int  x=1;\n");
        let det = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&fmt_bin),
        );
        let fmt_tool = cpp_tool(&hookah, "clang-format", CheckKind::Format);
        let spec = det.specialize_with_coverage(&hookah.project(), &fmt_tool, &["foo.cpp".into()]);
        let hookah_formatted = !spec.commands.is_empty();

        assert_eq!(
            native_formatted, expect_formatted,
            "{label}: unexpected native clang-format behavior"
        );
        assert_eq!(
            hookah_formatted, native_formatted,
            "{label}: Hookah diverged from native clang-format"
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_syntax_check_matches_probe_input_spelling_on_symlink_view() {
    let clangxx_bin = require_llvm_bin("clang++");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::Verdict;

    let tree = Tree::new("r6-b4-symlink-view");
    tree.write("CMakeLists.txt", "project(r6b4)\n");
    tree.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    tree.write("src/a.hpp", "inline int ok = 1;\n");
    let broken_view_hdr = tree.write("view/a.hpp", "int x = missing;\n");
    let src_tu = tree.write("src/a.cpp", "#include \"a.hpp\"\nint f() { return 0; }\n");
    symlink("../src/a.cpp", tree.0.join("view/a.cpp")).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": "src/a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "view/a.cpp"]
        }])
        .to_string(),
    );
    assert!(src_tu.is_file());

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&clangxx_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges {
        files: vec![broken_view_hdr],
    };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Typecheck];
    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    assert!(
        matches!(
            run.outcome.verdict,
            Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("view/a.hpp") && f.location.line == Some(1)
            })
        ),
        "R6-B4: syntax check must use view/a.cpp and fail at view/a.hpp:1: {run:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_include_trace_rejects_failed_probe_has_include_and_make_quoting_collisions() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let run_strict = |tree: &Tree, changed: std::path::PathBuf, kind: CheckKind| {
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges {
            files: vec![changed],
        };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![kind];
        CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
    };

    // R6-M2: bar/a.cpp has `#if (` before `#include "../a.hpp"` alongside foo/a.cpp.
    let m2 = Tree::new("r6-m2-failed-probe");
    m2.write("CMakeLists.txt", "project(r6m2)\n");
    m2.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let m2_hdr = m2.write("a.hpp", "inline int ok = 1;\n");
    let m2_foo = m2.write(
        "foo/a.cpp",
        "#include \"../a.hpp\"\nint f() { return ok; }\n",
    );
    let m2_bar = m2.write(
        "bar/a.cpp",
        "#if (\n#include \"../a.hpp\"\n#endif\nint b() { return 0; }\n",
    );
    m2.write(
        "compile_commands.json",
        &serde_json::json!([
            {"directory": m2.0.to_string_lossy(), "file": m2_foo.to_string_lossy(), "arguments": [clangxx_bin.to_string_lossy(), "-c", "foo/a.cpp"]},
            {"directory": m2.0.to_string_lossy(), "file": m2_bar.to_string_lossy(), "arguments": [clangxx_bin.to_string_lossy(), "-c", "bar/a.cpp"]}
        ])
        .to_string(),
    );
    let m2_run = run_strict(&m2, m2_hdr, CheckKind::Typecheck);
    assert!(
        matches!(m2_run.outcome.verdict, Verdict::Fail(_))
            && m2_run
                .checks
                .iter()
                .any(|c| c.status == CheckStatus::Skipped),
        "R6-M2: failed preprocessing probe must mark header uncovered, never pass via foo/a.cpp: {m2_run:?}"
    );

    // R6-M3: __has_include and !__has_include without entering a.hpp must stay uncovered.
    for (slug, body) in [
        ("pos", "#if __has_include(\"a.hpp\")\nint x;\n#endif\n"),
        (
            "neg",
            "#if !__has_include(\"a.hpp\")\n#include \"a.hpp\"\n#endif\nint x;\n",
        ),
    ] {
        let m3 = Tree::new(&format!("r6-m3-has-inc-{slug}"));
        m3.write("CMakeLists.txt", "project(r6m3)\n");
        m3.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
        m3.write(
            ".hookah.toml",
            "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
        );
        let m3_hdr = m3.write("a.hpp", "int n = missing;\n");
        let m3_tu = m3.write("a.cpp", body);
        m3.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": m3.0.to_string_lossy(),
                "file": m3_tu.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-c", "a.cpp"]
            }])
            .to_string(),
        );
        let r_tc = run_strict(&m3, m3_hdr.clone(), CheckKind::Typecheck);
        let r_lint = run_strict(&m3, m3_hdr, CheckKind::Lint);
        assert!(
            matches!(r_tc.outcome.verdict, Verdict::Fail(_))
                && r_tc.checks.iter().any(|c| c.status == CheckStatus::Skipped),
            "R6-M3 ({slug} typecheck): lookup-only __has_include must stay uncovered: {r_tc:?}"
        );
        assert!(
            matches!(r_lint.outcome.verdict, Verdict::Fail(_))
                && r_lint
                    .checks
                    .iter()
                    .any(|c| c.status == CheckStatus::Skipped),
            "R6-M3 ({slug} lint): lookup-only __has_include must stay uncovered: {r_lint:?}"
        );
    }

    // R6-M6 part 1: x$y/a.hpp vs x$$y/a.hpp must never collide via Make dollar escaping.
    let m6_dollar = Tree::new("r6-m6-dollar");
    m6_dollar.write("CMakeLists.txt", "project(r6m6d)\n");
    m6_dollar.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    m6_dollar.write("x$y/a.hpp", "inline int ok = 1;\n");
    let bad_double_dollar = m6_dollar.write("x$$y/a.hpp", "int bad = missing;\n");
    let tu_d = m6_dollar.write("a.cpp", "#include \"x$y/a.hpp\"\nint f() { return ok; }\n");
    m6_dollar.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": m6_dollar.0.to_string_lossy(),
            "file": tu_d.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "a.cpp"]
        }])
        .to_string(),
    );
    let r_dollar = run_strict(&m6_dollar, bad_double_dollar, CheckKind::Typecheck);
    assert!(
        matches!(r_dollar.outcome.verdict, Verdict::Fail(_))
            && r_dollar
                .checks
                .iter()
                .any(|c| c.status == CheckStatus::Skipped),
        "R6-M6 ($): untouched x$$y/a.hpp must stay uncovered: {r_dollar:?}"
    );

    // R6-M6 part 2: ../x#y/a.hpp must not be lost to Make hash escaping.
    let m6_hash = Tree::new("r6-m6-hash");
    m6_hash.write("CMakeLists.txt", "project(r6m6h)\n");
    m6_hash.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let hash_hdr = m6_hash.write("x#y/a.hpp", "#if BAD\nint bad = missing;\n#endif\n");
    symlink("x#y", m6_hash.0.join("plain")).unwrap();
    let bad_tu = m6_hash.write(
        "bar/a.cpp",
        "#include \"../x#y/a.hpp\"\nint b() { return 0; }\n",
    );
    let good_tu = m6_hash.write(
        "foo/a.cpp",
        "#include \"../plain/a.hpp\"\nint f() { return 0; }\n",
    );
    m6_hash.write(
        "compile_commands.json",
        &serde_json::json!([
            {"directory": m6_hash.0.to_string_lossy(), "file": bad_tu.to_string_lossy(), "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "bar/a.cpp"]},
            {"directory": m6_hash.0.to_string_lossy(), "file": good_tu.to_string_lossy(), "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", "foo/a.cpp"]}
        ])
        .to_string(),
    );
    let r_hash = run_strict(&m6_hash, hash_hdr, CheckKind::Typecheck);
    assert!(
        matches!(r_hash.outcome.verdict, Verdict::Fail(_))
            && r_hash
                .checks
                .iter()
                .any(|c| c.status == CheckStatus::Skipped),
        "R6-M6 (#): ../x#y/a.hpp must be seen by bar/a.cpp so ambiguous header fails closed: {r_hash:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_tidy_probe_honors_effective_extra_args_and_extra_args_before() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let run_tidy = |tree: &Tree, hdr: std::path::PathBuf| {
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint];
        CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
    };

    let tree = Tree::new("r6-m4-extra-args");
    tree.write("CMakeLists.txt", "project(r6m4)\n");
    tree.write(".hookah.toml", "[cpp]\nlint = \"clang-tidy\"\n");
    let hdr = tree.write("a.hpp", "int x = missing;\n");
    let tu = tree.write(
        "a.cpp",
        "#ifndef SKIP\n#include \"a.hpp\"\n#endif\nint ok() { return 0; }\n",
    );
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "a.cpp"]
        }])
        .to_string(),
    );

    // 1. ExtraArgs: ['-DSKIP'] hides a.hpp from clang-tidy -> MUST stay uncovered.
    tree.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nExtraArgs:\n  - '-DSKIP'\n",
    );
    let r_after = run_tidy(&tree, hdr.clone());
    assert!(
        matches!(r_after.outcome.verdict, Verdict::Fail(_))
            && r_after
                .checks
                .iter()
                .any(|c| c.status == CheckStatus::Skipped),
        "R6-M4 (ExtraArgs): -DSKIP must leave a.hpp uncovered: {r_after:?}"
    );

    // 2. ExtraArgsBefore: ['-DSKIP'] also hides a.hpp -> MUST stay uncovered.
    tree.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nExtraArgsBefore:\n  - '-DSKIP'\n",
    );
    let r_before = run_tidy(&tree, hdr.clone());
    assert!(
        matches!(r_before.outcome.verdict, Verdict::Fail(_))
            && r_before
                .checks
                .iter()
                .any(|c| c.status == CheckStatus::Skipped),
        "R6-M4 (ExtraArgsBefore): -DSKIP must leave a.hpp uncovered: {r_before:?}"
    );

    // 3. Unreplayable ExtraArgs must fail closed as uncovered.
    tree.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nExtraArgs:\n  - '-fno-sanitize=all'\n",
    );
    let r_unreplayable = run_tidy(&tree, hdr.clone());
    assert!(
        matches!(r_unreplayable.outcome.verdict, Verdict::Fail(_))
            && r_unreplayable
                .checks
                .iter()
                .any(|c| c.status == CheckStatus::Skipped),
        "R6-M4 (unreplayable ExtraArgs): must leave a.hpp uncovered: {r_unreplayable:?}"
    );

    // 4. Control: removing ExtraArgs exposes a.hpp:1 [clang-diagnostic-error].
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    let r_ctrl = run_tidy(&tree, hdr);
    assert!(
        matches!(
            r_ctrl.outcome.verdict,
            Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("a.hpp")
                    && f.location.line == Some(1)
                    && f.rule.as_deref() == Some("clang-diagnostic-error")
            })
        ),
        "R6-M4 control: removing ExtraArgs must expose a.hpp:1 error: {r_ctrl:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_conflicting_alias_rows_order_independent() {
    let clangxx_bin = require_llvm_bin("clang++");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    for (slug, alias_first) in [("alias-first", true), ("real-first", false)] {
        let tree = Tree::new(&format!("r6-m5-{slug}"));
        tree.write("CMakeLists.txt", "project(r6m5)\n");
        tree.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
        let hdr = tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
        let bar = tree.write(
            "bar/a.cpp",
            "#include \"../a.hpp\"\nint b() { return 0; }\n",
        );
        let foo = tree.write(
            "foo/a.cpp",
            "#include \"../a.hpp\"\nint f() { return 0; }\n",
        );
        let alias = tree.0.join("bar/alias.cpp");
        symlink("a.cpp", &alias).unwrap();

        let alias_row = serde_json::json!({
            "directory": tree.0.to_string_lossy(),
            "file": alias.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", "bar/alias.cpp"]
        });
        let bar_row = serde_json::json!({
            "directory": tree.0.to_string_lossy(),
            "file": bar.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "bar/a.cpp"]
        });
        let foo_row = serde_json::json!({
            "directory": tree.0.to_string_lossy(),
            "file": foo.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", "foo/a.cpp"]
        });
        let rows = if alias_first {
            vec![alias_row, bar_row, foo_row]
        } else {
            vec![bar_row, alias_row, foo_row]
        };
        tree.write(
            "compile_commands.json",
            &serde_json::Value::Array(rows).to_string(),
        );

        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&clangxx_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Typecheck];
        let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_))
                && run.checks.iter().any(|c| c.status == CheckStatus::Skipped),
            "R6-M5 ({slug}): conflicting alias rows must mark a.hpp uncovered regardless of order: {run:?}"
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_header_probe_resolves_parent_segments_through_symlinks_first() {
    let clangxx_bin = require_llvm_bin("clang++");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r6-m7-link-parent");
    tree.write("CMakeLists.txt", "project(r6m7)\n");
    tree.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    std::fs::create_dir_all(tree.0.join("nested/sub")).unwrap();
    symlink("nested/sub", tree.0.join("link")).unwrap();
    let nested_hdr = tree.write("nested/include/a.hpp", "inline int real_ok = 1;\n");
    let invalid_top_hdr = tree.write("include/a.hpp", "int x = missing;\n");
    let tu = tree.write(
        "a.cpp",
        "#include \"link/../include/a.hpp\"\nint f() { return real_ok; }\n",
    );
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let run_tc = |target: std::path::PathBuf| {
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&clangxx_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges {
            files: vec![target],
        };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Typecheck];
        CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
    };

    // Invalid top-level include/a.hpp is NOT the file Clang opened -> MUST stay uncovered.
    let r_top = run_tc(invalid_top_hdr);
    assert!(
        matches!(r_top.outcome.verdict, Verdict::Fail(_))
            && r_top
                .checks
                .iter()
                .any(|c| c.status == CheckStatus::Skipped),
        "R6-M7: top-level include/a.hpp must stay uncovered: {r_top:?}"
    );

    // Real nested/include/a.hpp IS the file Clang opened -> MUST be covered and pass.
    let r_nested = run_tc(nested_hdr);
    assert_eq!(
        r_nested.outcome.verdict,
        Verdict::Pass,
        "R6-M7: nested/include/a.hpp must be covered and pass: {r_nested:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_probe_timeout_does_not_poison_subsequent_edit_in_same_process() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::PermissionsExt;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r6-m8-timeout-isolation");
    tree.write("CMakeLists.txt", "project(r6m8)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    tree.write(
        ".hookah.toml",
        r#"
[cpp]
lint = "clang-tidy"
[[cpp.test]]
sources = ["a.hpp", "b.hpp", "a.cpp"]
target = "unit"
names = ["One"]
"#,
    );
    let hdr_a = tree.write("a.hpp", "inline int a_ok = 1;\n");
    let hdr_b = tree.write("b.hpp", "inline int b_ok = 2;\n");
    let tu = tree.write(
        "a.cpp",
        "#include \"a.hpp\"\n#include \"b.hpp\"\nint f() { return a_ok + b_ok; }\n",
    );
    let marker = tree.0.join("first-probe.seen");
    let wrap_clang = tree.write(
        "wrap/clang++",
        &format!(
            "#!/bin/sh\nif [ ! -f \"{}\" ]; then\n  : > \"{}\"\n  sleep 3\nfi\nexec \"{}\" \"$@\"\n",
            marker.display(),
            marker.display(),
            clangxx_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [wrap_clang.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );
    let path_str = format!(
        "{}:{}",
        tree.0.join("wrap").display(),
        tidy_bin.parent().unwrap().display()
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| path_str.clone())),
            windows: false,
        },
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges {
        files: vec![hdr_a.clone(), hdr_b.clone()],
    };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint];

    // 1. First edit (a.hpp) hits the 3s delay -> times out and skips.
    let edit_a =
        CheckEdit::new(ports, 20).run_detailed(&EditRequest::new(&hdr_a, &tree.0), &strict);
    assert!(
        matches!(edit_a.outcome.verdict, Verdict::Fail(_))
            && edit_a
                .checks
                .iter()
                .any(|c| c.status == CheckStatus::Skipped),
        "R6-M8: first edit a.hpp must time out and skip: {edit_a:?}"
    );

    // 2. Second edit (b.hpp) on the SAME Ecosystems instance retries fresh and PASSES!
    let edit_b =
        CheckEdit::new(ports, 20).run_detailed(&EditRequest::new(&hdr_b, &tree.0), &strict);
    assert_eq!(
        edit_b.outcome.verdict,
        Verdict::Pass,
        "R6-M8: second edit b.hpp must retry on its own budget and pass: {edit_b:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_tidy_baseline_discovery_budget_and_timeout_uncovered_kind() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::PermissionsExt;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::slop::NativeSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{BaselineState, BaselineStore, ChangeSource, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::session::{ChangedLines, LineRange};
    use hookah_domain::verdict::Verdict;

    struct LineThree(std::path::PathBuf);
    impl ChangeSource for LineThree {
        fn changed_lines(
            &self,
            _: &std::path::Path,
            _: &std::path::Path,
        ) -> Result<ChangedLines, hookah_application::error::PortError> {
            Ok(ChangedLines::Ranges(vec![LineRange::new(3, 3).unwrap()]))
        }
        fn line_count(
            &self,
            _: &std::path::Path,
        ) -> Result<usize, hookah_application::error::PortError> {
            Ok(4)
        }
        fn changed_files(
            &self,
            _: &std::path::Path,
        ) -> Result<Vec<std::path::PathBuf>, hookah_application::error::PortError> {
            Ok(vec![self.0.clone()])
        }
    }

    for (slug, sleep_secs, expect_uncovered_lint) in [
        ("within-budget-1.8s", "1.8", false),
        ("exceeds-budget-5.5s", "5.5", true),
    ] {
        let tree = Tree::new(&format!("r6-m9-{slug}"));
        tree.write("CMakeLists.txt", "project(r6m9)\n");
        tree.write(
            ".clang-tidy",
            "Checks: '-*,modernize-use-nullptr'\nHeaderFilterRegex: ''\n",
        );
        tree.write(".hookah.toml", "[cpp]\nlint = \"clang-tidy\"\n");
        let hdr = tree.write(
            "a.hpp",
            "inline int* old = 0;\ninline int ok = 1;\n// line 3\n",
        );
        let tu = tree.write("a.cpp", "#include \"a.hpp\"\nint f() { return ok; }\n");
        let marker = tree.0.join("delayed.once");
        let wrap_clang = tree.write(
            "wrap/clang++",
            &format!(
                "#!/bin/sh\nif [ ! -f \"{}\" ]; then\n  : > \"{}\"\n  sleep {sleep_secs}\nfi\nexec \"{}\" \"$@\"\n",
                marker.display(),
                marker.display(),
                clangxx_bin.display()
            ),
        );
        std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": tu.to_string_lossy(),
                "arguments": [wrap_clang.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
            }])
            .to_string(),
        );
        let path_str = format!(
            "{}:{}",
            tree.0.join("wrap").display(),
            tidy_bin.parent().unwrap().display()
        );
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            Host {
                var: Box::new(move |k| (k == "PATH").then(|| path_str.clone())),
                windows: false,
            },
        );
        let locator = FsLocator::with_home(None);
        let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
        let changes = LineThree(hdr.clone());
        let slop = NativeSlopAnalyzer;
        let noop = super::NoopPorts;
        let ports = Ports {
            locator: &locator,
            detector: &detector,
            runner: &ProcessRunner,
            changes: &changes,
            hasher: &noop,
            baselines: &baselines,
            spawner: &noop,
            statuses: &noop,
            slop: &slop,
        };

        ComputeBaseline::new(ports).run(&tree.0, "s-r6m9").unwrap();
        let BaselineState::Ready(saved) = baselines.state(&tree.0, "s-r6m9") else {
            panic!("R6-M9 ({slug}): expected ready baseline");
        };
        let lint_uncovered = saved.uncovered_kinds().any(|k| k == CheckKind::Lint);
        assert_eq!(
            lint_uncovered, expect_uncovered_lint,
            "R6-M9 ({slug}): unexpected uncovered_kinds lint flag"
        );

        // Comment-only edit on line 3 MUST pass in both cases (either counted in baseline or
        // falling back to changed-line filtering via uncovered_kinds=[Lint]).
        tree.write(
            "a.hpp",
            "inline int* old = 0;\ninline int ok = 1;\n// edited comment on line 3\n",
        );
        let edit = CheckEdit::new(ports, 20)
            .run(&EditRequest::new(&hdr, &tree.0).with_session(Some("s-r6m9".into())));
        assert_eq!(
            edit.verdict,
            Verdict::Pass,
            "R6-M9 ({slug}): comment-only edit on line 3 must pass: {edit:?}"
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_format_ignore_preserves_posix_literal_backslashes() {
    let fmt_bin = require_llvm_bin("clang-format");
    use std::process::Command;

    use hookah_adapters::ecosystems::cache::CacheConfig;

    for (label, target_rel, pattern_fn) in [
        (
            "r6-n1-abs-subdir-backslash",
            "src/foo.cpp",
            (|root: &std::path::Path| format!("{}/src\\foo.cpp\n", root.display()))
                as fn(&std::path::Path) -> String,
        ),
        (
            "r6-n1-abs-root-backslash",
            "foo.cpp",
            |root: &std::path::Path| format!("{}\\foo.cpp\n", root.display()),
        ),
        (
            "r6-n1-rel-backslash",
            "src/foo.cpp",
            |_: &std::path::Path| "src\\foo.cpp\n".to_owned(),
        ),
    ] {
        let native = Tree::new(&format!("{label}-native"));
        native.write(".clang-format", "BasedOnStyle: LLVM\n");
        native.write(".clang-format-ignore", &pattern_fn(&native.0));
        let native_file = native.write(target_rel, "int  x=1;\n");
        let status = Command::new(&fmt_bin)
            .args([
                "-i",
                "--style=file",
                "--fallback-style=none",
                native_file.to_str().unwrap(),
            ])
            .current_dir(&native.0)
            .status()
            .unwrap();
        assert!(status.success());
        let native_formatted = std::fs::read_to_string(&native_file).unwrap() != "int  x=1;\n";

        let hookah = Tree::new(&format!("{label}-hookah"));
        hookah.write(".clang-format", "BasedOnStyle: LLVM\n");
        hookah.write(".clang-format-ignore", &pattern_fn(&hookah.0));
        hookah.write(target_rel, "int  x=1;\n");
        let det = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&fmt_bin),
        );
        let fmt_tool = cpp_tool(&hookah, "clang-format", CheckKind::Format);
        let spec = det.specialize_with_coverage(&hookah.project(), &fmt_tool, &[target_rel.into()]);
        let hookah_formatted = !spec.commands.is_empty();

        assert!(
            native_formatted,
            "{label}: expected native POSIX clang-format to format file"
        );
        assert_eq!(
            hookah_formatted, native_formatted,
            "{label}: Hookah must match POSIX clang-format on literal backslash patterns"
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_resolves_row_directory_ending_in_symlink_parent() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::Verdict;

    let tree = Tree::new("r7-b3-dir-symlink-parent");
    tree.write("CMakeLists.txt", "project(r7b3)\n");
    tree.write(".clang-tidy", "Checks: '-*,bugprone-*'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    std::fs::create_dir_all(tree.0.join("nested/sub")).unwrap();
    symlink("nested/sub", tree.0.join("link")).unwrap();
    let hdr = tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    tree.write("a.cpp", "#define BAD 0\n#include \"a.hpp\"\n");
    tree.write("nested/a.cpp", "#define BAD 1\n#include \"../a.hpp\"\n");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": format!("{}/link/..", tree.0.display()),
            "file": "a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];
    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    let Verdict::Fail(ref rep) = run.outcome.verdict else {
        panic!("R7-B3: expected nested/a.cpp failure on a.hpp:2:9, got: {run:?}");
    };
    assert!(
        rep.findings().iter().any(|f| {
            f.kind == CheckKind::Typecheck
                && f.location.path == std::path::Path::new("a.hpp")
                && f.location.line == Some(2)
                && f.location.column == Some(9)
        }),
        "R7-B3: expected clang typecheck finding at a.hpp:2:9, got: {:?}",
        rep.findings()
    );
    assert!(
        rep.findings().iter().any(|f| {
            f.kind == CheckKind::Lint
                && f.location.path == std::path::Path::new("a.hpp")
                && f.location.line == Some(2)
                && f.location.column == Some(9)
        }),
        "R7-B3: expected clang-tidy finding at a.hpp:2:9, got: {:?}",
        rep.findings()
    );

    // Unresolvable `<root>/missing_link/..` must never lexically collapse to root `a.cpp`.
    let bad_tree = Tree::new("r7-b3-unresolvable-parent");
    bad_tree.write("CMakeLists.txt", "project(r7b3bad)\n");
    bad_tree.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let bad_hdr = bad_tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    bad_tree.write("a.cpp", "#define BAD 0\n#include \"a.hpp\"\n");
    bad_tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": format!("{}/missing_link/..", bad_tree.0.display()),
            "file": "a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "a.cpp"]
        }])
        .to_string(),
    );
    let bad_det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&clangxx_bin),
    );
    let bad_changes = super::StaticChanges {
        files: vec![bad_hdr],
    };
    let bad_ports = Ports {
        locator: &locator,
        detector: &bad_det,
        runner: &ProcessRunner,
        changes: &bad_changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };
    let mut strict_tc = CheckPolicy::strict();
    strict_tc.required_checks = vec![CheckKind::Typecheck];
    let bad_run =
        CheckSession::new(bad_ports, 20).run_detailed(&StopRequest::new(&bad_tree.0), &strict_tc);
    assert!(
        matches!(bad_run.outcome.verdict, Verdict::Fail(_)),
        "R7-B3: unresolvable link/.. directory must stay uncovered, got: {bad_run:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_retains_duplicate_command_spellings_before_later_conflict() {
    let clangxx_bin = require_llvm_bin("clang++");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let run_case = |label: &str, rows: serde_json::Value| {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(r7m3)\n");
        tree.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
        let hdr = tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
        let impl_cpp = tree.write(
            "bar/impl.cpp",
            "#include \"../a.hpp\"\nint b() { return 0; }\n",
        );
        symlink(&impl_cpp, tree.0.join("bar/a.cpp")).unwrap();
        symlink(&impl_cpp, tree.0.join("bar/alias.cpp")).unwrap();
        tree.write(
            "foo/a.cpp",
            "#include \"../a.hpp\"\nint f() { return 0; }\n",
        );
        let rendered = rows
            .to_string()
            .replace("__DIR__", &tree.0.to_string_lossy())
            .replace("__CLANG__", &clangxx_bin.to_string_lossy());
        tree.write("compile_commands.json", &rendered);

        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&clangxx_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Typecheck];
        CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
    };

    let row_impl = serde_json::json!({"directory":"__DIR__","file":"bar/impl.cpp","arguments":["__CLANG__","-DBAD=0","-c","bar/impl.cpp"]});
    let row_a = serde_json::json!({"directory":"__DIR__","file":"bar/a.cpp","arguments":["__CLANG__","-DBAD=0","-c","bar/impl.cpp"]});
    let row_alias_bad = serde_json::json!({"directory":"__DIR__","file":"bar/alias.cpp","arguments":["__CLANG__","-DBAD=1","-c","bar/alias.cpp"]});
    let row_foo = serde_json::json!({"directory":"__DIR__","file":"foo/a.cpp","arguments":["__CLANG__","-DBAD=0","-c","foo/a.cpp"]});

    for (label, rows) in [
        (
            "r7-m3-4row-impl-first",
            serde_json::json!([
                row_impl.clone(),
                row_a.clone(),
                row_alias_bad.clone(),
                row_foo.clone()
            ]),
        ),
        (
            "r7-m3-4row-a-first",
            serde_json::json!([
                row_a.clone(),
                row_impl.clone(),
                row_alias_bad,
                row_foo.clone()
            ]),
        ),
        (
            "r7-m3-3row-impl-first",
            serde_json::json!([row_impl.clone(), row_a.clone(), row_foo.clone()]),
        ),
        (
            "r7-m3-3row-a-first",
            serde_json::json!([row_a, row_impl, row_foo]),
        ),
    ] {
        let run = run_case(label, rows);
        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R7-M3 ({label}): duplicate command alias must never hide ambiguity or conflict: {run:?}"
        );
        assert!(
            run.checks
                .iter()
                .any(|c| c.kind == CheckKind::Typecheck && c.status == CheckStatus::Skipped),
            "R7-M3 ({label}): expected skipped typecheck check, got: {:?}",
            run.checks
        );
    }
}

#[cfg(unix)]
fn run_imacros_or_include_case(
    label: &str,
    flag_arg: &[&str],
) -> hookah_application::usecases::request::CheckRun {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;

    let tree = Tree::new(label);
    tree.write("CMakeLists.txt", "project(r7m4)\n");
    tree.write(".clang-tidy", "Checks: '-*,bugprone-*'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = tree.write("a.hpp", "int x = missing;\n");
    tree.write("pre.h", "#include \"a.hpp\"\n");
    let tu = tree.write("a.cpp", "int a;\n");
    let mut args = vec![clangxx_bin.to_string_lossy().into_owned()];
    args.extend(flag_arg.iter().copied().map(str::to_owned));
    args.extend(["-c".into(), "a.cpp".into()]);
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": args
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];
    CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict)
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_rejects_direct_imacros_coverage() {
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let run = run_imacros_or_include_case("r7-m4-imacros-direct", &["-imacros", "a.hpp"]);

    assert!(matches!(run.outcome.verdict, Verdict::Fail(_)));
    assert!(
        run.checks
            .iter()
            .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped)
    );
    assert!(
        run.checks
            .iter()
            .any(|c| c.kind == CheckKind::Typecheck && c.status == CheckStatus::Skipped)
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_rejects_transitive_imacros_coverage() {
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let run = run_imacros_or_include_case("r7-m4-imacros-transitive", &["-imacros", "pre.h"]);

    assert!(matches!(run.outcome.verdict, Verdict::Fail(_)));
    assert!(
        run.checks
            .iter()
            .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped)
    );
    assert!(
        run.checks
            .iter()
            .any(|c| c.kind == CheckKind::Typecheck && c.status == CheckStatus::Skipped)
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_preserves_include_flag_coverage() {
    use hookah_domain::verdict::Verdict;

    let run = run_imacros_or_include_case("r7-m4-include-control", &["-include", "a.hpp"]);

    let Verdict::Fail(ref rep) = run.outcome.verdict else {
        panic!("expected strict failure for -include control: {run:?}");
    };
    assert!(rep.findings().iter().any(|f| {
        f.kind == CheckKind::Lint
            && f.location.path == std::path::Path::new("a.hpp")
            && f.location.line == Some(1)
            && f.location.column == Some(9)
    }));
    assert!(rep.findings().iter().any(|f| {
        f.kind == CheckKind::Typecheck
            && f.location.path == std::path::Path::new("a.hpp")
            && f.location.line == Some(1)
            && f.location.column == Some(9)
    }));
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_rejects_synthetic_gnu_linemarkers_impersonating_header() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::{EditRequest, StopRequest};
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r7-m5-synthetic-linemarker");
    tree.write("CMakeLists.txt", "project(r7m5)\n");
    tree.write(".clang-tidy", "Checks: '-*,bugprone-*'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = tree.write("a.hpp", "int x = missing;\n");
    let tu = tree.write("a.cpp", "# 1 \"a.hpp\" 1\nint a;\n# 2 \"a.cpp\" 2\n");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges {
        files: vec![hdr.clone()],
    };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];

    let edit = CheckEdit::new(ports, 20).run_detailed(&EditRequest::new(&hdr, &tree.0), &strict);
    let stop = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);
    for (phase, run) in [("edit", edit), ("stop", stop)] {
        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R7-M5 ({phase}): synthetic # 1 linemarker must never pass: {run:?}"
        );
        for kind in [CheckKind::Lint, CheckKind::Typecheck] {
            assert!(
                run.checks
                    .iter()
                    .any(|c| c.kind == kind && c.status == CheckStatus::Skipped),
                "R7-M5 ({phase}): expected {kind:?} skipped for synthetic linemarker, got: {:?}",
                run.checks
            );
        }
    }

    // Control: real `#include "a.hpp"` exposes a.hpp:1:9 in both tools.
    tree.write("a.cpp", "#include \"a.hpp\"\nint a;\n");
    let ctrl = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);
    let Verdict::Fail(ref rep) = ctrl.outcome.verdict else {
        panic!("R7-M5 control: expected failure on real include, got: {ctrl:?}");
    };
    for kind in [CheckKind::Lint, CheckKind::Typecheck] {
        assert!(
            rep.findings().iter().any(|f| {
                f.kind == kind
                    && f.location.path == std::path::Path::new("a.hpp")
                    && f.location.line == Some(1)
                    && f.location.column == Some(9)
            }),
            "R7-M5 control: expected {kind:?} error at a.hpp:1:9, got: {:?}",
            rep.findings()
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_preserves_trailing_extra_args_x_language_order() {
    let clang_bin = require_llvm_bin("clang");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::{EditRequest, StopRequest};
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    for (label, extra_key, expect_diag) in [
        ("r7-m6-extra-after", "ExtraArgs", false),
        ("r7-m6-extra-before", "ExtraArgsBefore", true),
    ] {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(r7m6)\n");
        tree.write(
            ".clang-tidy",
            &format!("Checks: '-*,bugprone-*'\n{extra_key}: ['-x', 'c++']\n"),
        );
        tree.write(".hookah.toml", "[cpp]\nlint = \"clang-tidy\"\n");
        let hdr = tree.write("a.h", "int x = missing;\n");
        let tu = tree.write(
            "a.c",
            "#ifdef __cplusplus\n#include \"a.h\"\n#endif\nint ok;\n",
        );
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": tu.to_string_lossy(),
                "arguments": [clang_bin.to_string_lossy(), "-c", "a.c"]
            }])
            .to_string(),
        );

        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges {
            files: vec![hdr.clone()],
        };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint];

        let edit =
            CheckEdit::new(ports, 20).run_detailed(&EditRequest::new(&hdr, &tree.0), &strict);
        let stop = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);
        for (phase, run) in [("edit", edit), ("stop", stop)] {
            assert!(
                matches!(run.outcome.verdict, Verdict::Fail(_)),
                "R7-M6 ({label}/{phase}): must not falsely pass: {run:?}"
            );
            if expect_diag {
                let Verdict::Fail(ref rep) = run.outcome.verdict else {
                    unreachable!()
                };
                assert!(
                    rep.findings().iter().any(|f| {
                        f.location.path == std::path::Path::new("a.h")
                            && f.location.line == Some(1)
                            && f.location.column == Some(9)
                    }),
                    "R7-M6 ({label}/{phase}): ExtraArgsBefore must expose a.h:1:9, got: {:?}",
                    rep.findings()
                );
            } else {
                assert!(
                    run.checks
                        .iter()
                        .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped),
                    "R7-M6 ({label}/{phase}): trailing ExtraArgs -x c++ must stay uncovered, got: {:?}",
                    run.checks
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_incomplete_stderr_capture_makes_probe_inconclusive() {
    let clangxx_bin = require_llvm_bin("clang++");
    use std::os::unix::fs::PermissionsExt;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r7-m7-incomplete-pipe-capture");
    tree.write("CMakeLists.txt", "project(r7m7)\n");
    tree.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    let hdr = tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    let bar = tree.write(
        "bar/a.cpp",
        "#include \"../a.hpp\"\nint b() { return 0; }\n",
    );
    let foo = tree.write(
        "foo/a.cpp",
        "#include \"../a.hpp\"\nint f() { return 0; }\n",
    );
    // Forwarding wrapper holds stderr open via a background `sleep 2` ONLY for bar/a.cpp's -H probe.
    let wrap_clang = tree.write(
        "wrap/clang++",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "is_probe=0\n",
                "is_bar=0\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"-H\" ]; then is_probe=1; fi\n",
                "  case \"$a\" in *bar/a.cpp) is_bar=1 ;; esac\n",
                "done\n",
                "if [ \"$is_probe\" = \"1\" ] && [ \"$is_bar\" = \"1\" ]; then\n",
                "  sleep 2 >/dev/null &\n",
                "fi\n",
                "exec \"{}\" \"$@\"\n",
            ),
            clangxx_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([
            {
                "directory": tree.0.to_string_lossy(),
                "file": bar.to_string_lossy(),
                "arguments": [wrap_clang.to_string_lossy(), "-DBAD=1", "-c", "bar/a.cpp"]
            },
            {
                "directory": tree.0.to_string_lossy(),
                "file": foo.to_string_lossy(),
                "arguments": [wrap_clang.to_string_lossy(), "-DBAD=0", "-c", "foo/a.cpp"]
            }
        ])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&clangxx_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Typecheck];
    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "R7-M7: drain-timeout stderr capture must never certify negative trace and pass via foo/a.cpp: {run:?}"
    );
    assert!(
        run.checks
            .iter()
            .any(|c| c.kind == CheckKind::Typecheck && c.status == CheckStatus::Skipped),
        "R7-M7: expected skipped typecheck due to incomplete capture, got: {:?}",
        run.checks
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_nonzero_probe_never_certifies_clean_pass_but_surfaces_errors() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::PermissionsExt;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    // Case A: clean header where discovery probe lets trace through then exits 1.
    let tree = Tree::new("r7-m8-nonzero-clean");
    tree.write("CMakeLists.txt", "project(r7m8)\n");
    tree.write(".clang-tidy", "Checks: '-*,bugprone-*'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = tree.write("a.hpp", "inline int ok = 1;\n");
    let tu = tree.write("a.cpp", "#include \"a.hpp\"\nint f() { return ok; }\n");
    let wrap_clang = tree.write(
        "wrap/clang++",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "is_probe=0\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"-H\" ]; then is_probe=1; fi\n",
                "done\n",
                "\"{}\" \"$@\"\n",
                "rc=$?\n",
                "if [ \"$is_probe\" = \"1\" ]; then exit 1; fi\n",
                "exit $rc\n",
            ),
            clangxx_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [wrap_clang.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges {
        files: vec![hdr.clone()],
    };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];
    let clean_run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    assert!(
        matches!(clean_run.outcome.verdict, Verdict::Fail(_)),
        "R7-M8 (clean): non-zero probe exit must NEVER pass strict stop: {clean_run:?}"
    );
    for kind in [CheckKind::Lint, CheckKind::Typecheck] {
        assert!(
            clean_run
                .checks
                .iter()
                .any(|c| c.kind == kind && c.status == CheckStatus::Skipped),
            "R7-M8 (clean): expected {kind:?} skipped/incomplete on non-zero probe, got: {:?}",
            clean_run.checks
        );
        assert!(
            !clean_run
                .checks
                .iter()
                .any(|c| c.kind == kind && c.status == CheckStatus::Pass),
            "R7-M8 (clean): {kind:?} must never record Pass on non-zero probe: {:?}",
            clean_run.checks
        );
    }

    // Case B: genuine `#error broken` in a.hpp still surfaces a.hpp:1:2 in both tools.
    tree.write("a.hpp", "#error broken\n");
    let err_run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);
    let Verdict::Fail(ref rep) = err_run.outcome.verdict else {
        panic!("R7-M8 (#error): expected failure on #error broken, got: {err_run:?}");
    };
    for kind in [CheckKind::Lint, CheckKind::Typecheck] {
        assert!(
            rep.findings().iter().any(|f| {
                f.kind == kind
                    && f.location.path == std::path::Path::new("a.hpp")
                    && f.location.line == Some(1)
                    && f.location.column == Some(2)
            }),
            "R7-M8 (#error): expected {kind:?} error at a.hpp:1:2, got: {:?}",
            rep.findings()
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_dump_config_respects_edit_and_baseline_discovery_budgets() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::slop::NativeSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{BaselineState, BaselineStore, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    // Part A: 6 same-stem candidates in different directories with 1.7s delayed `--dump-config`.
    let edit_tree = Tree::new("r7-m9-edit-dump-budget");
    edit_tree.write("CMakeLists.txt", "project(r7m9edit)\n");
    edit_tree.write(".clang-tidy", "Checks: '-*,bugprone-*'\n");
    edit_tree.write(".hookah.toml", "[cpp]\nlint = \"clang-tidy\"\n");
    let hdr = edit_tree.write("a.hpp", "inline int ok = 1;\n");
    let dump_log = edit_tree.0.join("dump.log");
    let wrap_tidy = edit_tree.write(
        "wrap/clang-tidy",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"--dump-config\" ]; then\n",
                "    echo dump >> \"{}\"\n",
                "    sleep 1.7\n",
                "  fi\n",
                "done\n",
                "exec \"{}\" \"$@\"\n",
            ),
            dump_log.display(),
            tidy_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_tidy, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut rows = Vec::new();
    for i in 0..6 {
        let tu = edit_tree.write(&format!("d{i}/a.cpp"), "int f() { return 0; }\n");
        rows.push(serde_json::json!({
            "directory": edit_tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-c", format!("d{i}/a.cpp")]
        }));
    }
    edit_tree.write(
        "compile_commands.json",
        &serde_json::Value::Array(rows).to_string(),
    );
    let edit_path = format!(
        "{}:{}",
        edit_tree.0.join("wrap").display(),
        clangxx_bin.parent().unwrap().display()
    );
    let edit_det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| edit_path.clone())),
            windows: false,
        },
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges {
        files: vec![hdr.clone()],
    };
    let noop = super::NoopPorts;
    let edit_ports = Ports {
        locator: &locator,
        detector: &edit_det,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };
    let mut strict = CheckPolicy::strict();
    strict.required_checks = vec![CheckKind::Lint];

    let started = Instant::now();
    let edit_run =
        CheckEdit::new(edit_ports, 20).run_detailed(&EditRequest::new(&hdr, &edit_tree.0), &strict);
    let edit_elapsed = started.elapsed();
    let dump_calls = std::fs::read_to_string(&dump_log)
        .unwrap_or_default()
        .lines()
        .count();

    assert!(
        matches!(edit_run.outcome.verdict, Verdict::Fail(_)),
        "R7-M9 (edit): slow --dump-config must fail closed in strict mode: {edit_run:?}"
    );
    assert!(
        edit_run
            .checks
            .iter()
            .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped),
        "R7-M9 (edit): expected skipped lint check, got: {:?}",
        edit_run.checks
    );
    assert!(
        edit_elapsed.as_secs_f64() < 4.0,
        "R7-M9 (edit): edit discovery must stay within ~2.5s budget, took {edit_elapsed:?} ({dump_calls} dumps)"
    );
    assert!(
        dump_calls <= 2,
        "R7-M9 (edit): expected at most 2 --dump-config launches within edit budget, got {dump_calls}"
    );

    // Part B: 11 source/header pairs in 11 directories with 2.3s delayed `--dump-config`.
    let base_tree = Tree::new("r7-m9-baseline-dump-budget");
    base_tree.write("CMakeLists.txt", "project(r7m9base)\n");
    base_tree.write(".clang-tidy", "Checks: '-*,bugprone-*'\n");
    base_tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\n[slop]\nmode = \"warn\"\n",
    );
    let base_dump_log = base_tree.0.join("dump.log");
    let base_wrap_tidy = base_tree.write(
        "wrap/clang-tidy",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"--dump-config\" ]; then\n",
                "    echo dump >> \"{}\"\n",
                "    sleep 2.3\n",
                "  fi\n",
                "done\n",
                "exec \"{}\" \"$@\"\n",
            ),
            base_dump_log.display(),
            tidy_bin.display()
        ),
    );
    std::fs::set_permissions(&base_wrap_tidy, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut base_rows = Vec::new();
    for i in 0..11 {
        base_tree.write(
            &format!("d{i}/h{i}.hpp"),
            &format!("inline int v{i} = {i};\n"),
        );
        let tu = base_tree.write(
            &format!("d{i}/h{i}.cpp"),
            &format!("#include \"h{i}.hpp\"\nint f{i}() {{ return v{i}; }}\n"),
        );
        base_rows.push(serde_json::json!({
            "directory": base_tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", format!("d{i}/h{i}.cpp")]
        }));
    }
    base_tree.write(
        "compile_commands.json",
        &serde_json::Value::Array(base_rows).to_string(),
    );
    let base_path = format!(
        "{}:{}",
        base_tree.0.join("wrap").display(),
        clangxx_bin.parent().unwrap().display()
    );
    let base_det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| base_path.clone())),
            windows: false,
        },
    );
    let baselines = FileBaselineStore::in_dir(base_tree.0.join(".cache"));
    let slop = NativeSlopAnalyzer;
    let base_changes = super::StaticChanges { files: vec![] };
    let base_ports = Ports {
        locator: &locator,
        detector: &base_det,
        runner: &ProcessRunner,
        changes: &base_changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };

    let base_started = Instant::now();
    ComputeBaseline::new(base_ports)
        .run(&base_tree.0, "s-r7m9")
        .unwrap();
    let base_elapsed = base_started.elapsed();
    let base_dumps = std::fs::read_to_string(&base_dump_log)
        .unwrap_or_default()
        .lines()
        .count();

    assert!(
        base_elapsed.as_secs_f64() < 15.0,
        "R7-M9 (baseline): baseline discovery must stay under 15s budget, took {base_elapsed:?} ({base_dumps} dumps)"
    );
    let BaselineState::Ready(saved) = baselines.state(&base_tree.0, "s-r7m9") else {
        panic!("R7-M9 (baseline): expected ready baseline with uncovered lint");
    };
    assert!(
        saved.uncovered_kinds().any(|k| k == CheckKind::Lint),
        "R7-M9 (baseline): timed-out --dump-config must mark CheckKind::Lint uncovered"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_and_clang_unify_request_local_failure_cache_across_tools_and_reset_between_edits() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::PermissionsExt;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::{EditRequest, StopRequest};
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    // Part A: Two clean headers mapped to `a.cpp`; delay ONLY the first `--dump-config` by 3s.
    // Two sequential CheckEdit requests in the same process must skip `a.hpp` and pass `b.hpp`.
    let tree_a = Tree::new("r7-m10-tidy-retry-between-edits");
    tree_a.write("CMakeLists.txt", "project(r7m10a)\n");
    tree_a.write(".clang-tidy", "Checks: '-*,bugprone-*'\n");
    tree_a.write(
        ".hookah.toml",
        concat!(
            "[cpp]\nlint = \"clang-tidy\"\n",
            "[[cpp.test]]\nsources = [\"a.cpp\", \"a.hpp\", \"b.hpp\"]\ntarget = \"unit\"\nnames = [\"One\"]\n",
        ),
    );
    let ha = tree_a.write("a.hpp", "inline int a_ok = 1;\n");
    let hb = tree_a.write("b.hpp", "inline int b_ok = 2;\n");
    let tu_a = tree_a.write(
        "a.cpp",
        "#include \"a.hpp\"\n#include \"b.hpp\"\nint f() { return a_ok + b_ok; }\n",
    );
    let marker = tree_a.0.join("first-dump-delayed");
    let wrap_tidy = tree_a.write(
        "wrap/clang-tidy",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"--dump-config\" ]; then\n",
                "    if [ ! -f \"{}\" ]; then\n",
                "      touch \"{}\"\n",
                "      sleep 3\n",
                "    fi\n",
                "  fi\n",
                "done\n",
                "exec \"{}\" \"$@\"\n",
            ),
            marker.display(),
            marker.display(),
            tidy_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_tidy, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree_a.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree_a.0.to_string_lossy(),
            "file": tu_a.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );
    let path_a = format!(
        "{}:{}",
        tree_a.0.join("wrap").display(),
        clangxx_bin.parent().unwrap().display()
    );
    let det_a = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| path_a.clone())),
            windows: false,
        },
    );
    let locator = FsLocator::with_home(None);
    let changes_a = super::StaticChanges {
        files: vec![ha.clone(), hb.clone()],
    };
    let noop = super::NoopPorts;
    let ports_a = Ports {
        locator: &locator,
        detector: &det_a,
        runner: &ProcessRunner,
        changes: &changes_a,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };
    let mut strict_lint = CheckPolicy::strict();
    strict_lint.required_checks = vec![CheckKind::Lint];

    let edit_a =
        CheckEdit::new(ports_a, 20).run_detailed(&EditRequest::new(&ha, &tree_a.0), &strict_lint);
    let edit_b =
        CheckEdit::new(ports_a, 20).run_detailed(&EditRequest::new(&hb, &tree_a.0), &strict_lint);

    assert!(
        matches!(edit_a.outcome.verdict, Verdict::Fail(_)),
        "R7-M10 (part A): first edit a.hpp must skip after --dump-config timeout: {edit_a:?}"
    );
    assert!(
        edit_a
            .checks
            .iter()
            .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped),
        "R7-M10 (part A): expected skipped lint on a.hpp, got: {:?}",
        edit_a.checks
    );
    assert_eq!(
        edit_b.outcome.verdict,
        Verdict::Pass,
        "R7-M10 (part A): second edit b.hpp must retry --dump-config fresh and pass: {edit_b:?}"
    );

    // Part B: Single strict stop with BOTH clang-tidy and clang on `a.hpp` and a 3s delayed
    // compiler probe must run ONLY ONE `-E -H` invocation across both tools.
    let tree_b = Tree::new("r7-m10-single-stop-dedup-probe");
    tree_b.write("CMakeLists.txt", "project(r7m10b)\n");
    tree_b.write(".clang-tidy", "Checks: '-*,bugprone-*'\n");
    tree_b.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr_b = tree_b.write("a.hpp", "inline int ok = 1;\n");
    let tu_b = tree_b.write("a.cpp", "#include \"a.hpp\"\nint f() { return ok; }\n");
    let probe_log = tree_b.0.join("probe.log");
    let wrap_clang = tree_b.write(
        "wrap/clang++",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"-H\" ]; then\n",
                "    echo probe >> \"{}\"\n",
                "    sleep 3\n",
                "  fi\n",
                "done\n",
                "exec \"{}\" \"$@\"\n",
            ),
            probe_log.display(),
            clangxx_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree_b.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree_b.0.to_string_lossy(),
            "file": tu_b.to_string_lossy(),
            "arguments": [wrap_clang.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );
    let det_b = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let changes_b = super::StaticChanges { files: vec![hdr_b] };
    let ports_b = Ports {
        locator: &locator,
        detector: &det_b,
        runner: &ProcessRunner,
        changes: &changes_b,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };
    let mut strict_both = CheckPolicy::strict();
    strict_both.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];

    let stop_b =
        CheckSession::new(ports_b, 20).run_detailed(&StopRequest::new(&tree_b.0), &strict_both);
    let probe_count = std::fs::read_to_string(&probe_log)
        .unwrap_or_default()
        .lines()
        .count();

    assert!(
        matches!(stop_b.outcome.verdict, Verdict::Fail(_)),
        "R7-M10 (part B): timed-out probe must fail closed in strict stop: {stop_b:?}"
    );
    assert_eq!(
        probe_count, 1,
        "R7-M10 (part B): single stop with clang-tidy + clang must run ONLY ONE -E -H probe, got {probe_count}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_cpp_baseline_incomplete_discovery_with_slop_off_records_incomplete_reason() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::PermissionsExt;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{BaselineState, BaselineStore, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;

    let tree = Tree::new("r7-n3-baseline-slop-off-incomplete");
    tree.write("CMakeLists.txt", "project(r7n3)\n");
    tree.write(".clang-tidy", "Checks: '-*,bugprone-*'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\n[slop]\nmode = \"off\"\n",
    );
    tree.write("a.hpp", "inline int ok = 1;\n");
    let tu = tree.write("a.cpp", "#include \"a.hpp\"\nint f() { return ok; }\n");
    // Delay --dump-config past its 2s timeout so baseline discovery is incomplete with slop off.
    let wrap_tidy = tree.write(
        "wrap/clang-tidy",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"--dump-config\" ]; then sleep 2.5; fi\n",
                "done\n",
                "exec \"{}\" \"$@\"\n",
            ),
            tidy_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_tidy, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );
    let path_str = format!(
        "{}:{}",
        tree.0.join("wrap").display(),
        clangxx_bin.parent().unwrap().display()
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| path_str.clone())),
            windows: false,
        },
    );
    let locator = FsLocator::with_home(None);
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let changes = super::StaticChanges { files: vec![] };
    let slop = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(|_| None),
        windows: false,
    });
    let noop = super::NoopPorts;
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };

    let err = ComputeBaseline::new(ports)
        .run(&tree.0, "s-r7n3")
        .unwrap_err();
    let BaselineState::Failed(reason) = baselines.state(&tree.0, "s-r7n3") else {
        panic!(
            "R7-N3: expected failed baseline when slop is off and sole lint discovery timed out"
        );
    };

    assert!(
        !reason.contains("no static check tools"),
        "R7-N3: must not blame missing static check tools: {reason}"
    );
    assert!(
        reason.contains("incomplete") && reason.contains("lint"),
        "R7-N3: expected incomplete discovery reason naming lint, got: {reason}"
    );
    assert_eq!(err.message(), reason);
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_and_tidy_preserve_trailing_space_in_compdb_directory() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::Verdict;

    let tree = Tree::new("r8-b5-trailing-space-dir");
    tree.write("CMakeLists.txt", "project(r8b5)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    tree.write("src/a.cpp", "#define BAD 0\n#include \"../a.hpp\"\n");
    tree.write("src /a.cpp", "#define BAD 1\n#include \"../a.hpp\"\n");
    let spaced_dir = tree.0.join("src ");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": spaced_dir.to_string_lossy(),
            "file": "a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];
    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    let Verdict::Fail(ref rep) = run.outcome.verdict else {
        panic!("R8-B5: trailing-space directory must fail with a.hpp:2:9, got: {run:?}");
    };
    for kind in [CheckKind::Lint, CheckKind::Typecheck] {
        assert!(
            rep.findings().iter().any(|f| {
                f.kind == kind
                    && f.location.path == std::path::Path::new("a.hpp")
                    && f.location.line == Some(2)
                    && f.location.column == Some(9)
            }),
            "R8-B5: expected {kind:?} finding at a.hpp:2:9, got: {:?}",
            rep.findings()
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_and_tidy_retain_unresolvable_compdb_rows_as_inconclusive_competitors() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    for (label, second_rel) in [("same-file", "a.cpp"), ("other-same-stem", "other/a.cpp")] {
        let tree = Tree::new(&format!("r8-m2-{label}"));
        tree.write("CMakeLists.txt", "project(r8m2)\n");
        tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
        tree.write(
            ".hookah.toml",
            "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
        );
        let hdr = tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
        let root_tu = tree.write("a.cpp", "#include \"a.hpp\"\nint f() { return 0; }\n");
        let second_tu = if second_rel == "a.cpp" {
            root_tu.clone()
        } else {
            tree.write(second_rel, "#include \"../a.hpp\"\nint g() { return 0; }\n")
        };
        let missing_parent = format!("{}/missing/..", tree.0.display());
        tree.write(
            "compile_commands.json",
            &serde_json::json!([
                {
                    "directory": tree.0.to_string_lossy(),
                    "file": root_tu.to_string_lossy(),
                    "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", root_tu.to_string_lossy()]
                },
                {
                    "directory": missing_parent,
                    "file": second_tu.to_string_lossy(),
                    "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", second_tu.to_string_lossy()]
                }
            ])
            .to_string(),
        );

        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];
        let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R8-M2 ({label}): unresolvable competing row must fail closed, got: {run:?}"
        );
        for kind in [CheckKind::Lint, CheckKind::Typecheck] {
            assert!(
                run.checks
                    .iter()
                    .any(|c| c.kind == kind && c.status == CheckStatus::Skipped),
                "R8-M2 ({label}): expected {kind:?} skipped/inconclusive, got: {:?}",
                run.checks
            );
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_detects_conflicting_tidy_configs_across_aliased_rows_in_both_orders() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::symlink;

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    for view_first in [true, false] {
        let tree = Tree::new(&format!("r8-m3-view-first-{view_first}"));
        tree.write("CMakeLists.txt", "project(r8m3)\n");
        tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
        tree.write(
            "view/.clang-tidy",
            "InheritParentConfig: true\nExtraArgs: ['-DSKIP']\n",
        );
        tree.write(".hookah.toml", "[cpp]\nlint = \"clang-tidy\"\n");
        let hdr = tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
        tree.write(
            "real/a.cpp",
            "#ifndef SKIP\n#include \"../a.hpp\"\n#endif\nint r() { return 0; }\n",
        );
        symlink("../real/a.cpp", tree.0.join("view/a.cpp")).unwrap();
        tree.write(
            "good/a.cpp",
            "#include \"../a.hpp\"\nint g() { return 0; }\n",
        );

        let view_row = serde_json::json!({
            "directory": tree.0.to_string_lossy(),
            "file": "view/a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "real/a.cpp"]
        });
        let real_row = serde_json::json!({
            "directory": tree.0.to_string_lossy(),
            "file": "real/a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "real/a.cpp"]
        });
        let good_row = serde_json::json!({
            "directory": tree.0.to_string_lossy(),
            "file": "good/a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", "good/a.cpp"]
        });
        let rows = if view_first {
            vec![view_row, real_row, good_row]
        } else {
            vec![real_row, view_row, good_row]
        };
        tree.write(
            "compile_commands.json",
            &serde_json::Value::Array(rows).to_string(),
        );

        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint];
        let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R8-M3 (view_first={view_first}): conflicting alias .clang-tidy must fail closed, got: {run:?}"
        );
        assert!(
            run.checks
                .iter()
                .any(|c| c.kind == CheckKind::Lint && c.status == CheckStatus::Skipped),
            "R8-M3 (view_first={view_first}): expected skipped lint check, got: {:?}",
            run.checks
        );
    }

    // Control: truly identical effective tidy configs across aliases deduplicate to one candidate.
    let ctrl = Tree::new("r8-m3-identical-aliases");
    ctrl.write("CMakeLists.txt", "project(r8m3ctrl)\n");
    ctrl.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    ctrl.write(".hookah.toml", "[cpp]\nlint = \"clang-tidy\"\n");
    let hdr = ctrl.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    ctrl.write(
        "real/a.cpp",
        "#include \"../a.hpp\"\nint r() { return 0; }\n",
    );
    std::fs::create_dir_all(ctrl.0.join("view")).unwrap();
    symlink("../real/a.cpp", ctrl.0.join("view/a.cpp")).unwrap();
    ctrl.write(
        "compile_commands.json",
        &serde_json::json!([
            {
                "directory": ctrl.0.to_string_lossy(),
                "file": "view/a.cpp",
                "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "real/a.cpp"]
            },
            {
                "directory": ctrl.0.to_string_lossy(),
                "file": "real/a.cpp",
                "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "real/a.cpp"]
            }
        ])
        .to_string(),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint];
    let ctrl_run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&ctrl.0), &strict);
    let Verdict::Fail(ref rep) = ctrl_run.outcome.verdict else {
        panic!("R8-M3 (control): expected a.hpp:2:9 error, got: {ctrl_run:?}");
    };
    assert!(
        rep.findings().iter().any(|f| {
            f.kind == CheckKind::Lint
                && f.location.path == std::path::Path::new("a.hpp")
                && f.location.line == Some(2)
                && f.location.column == Some(9)
        }),
        "R8-M3 (control): identical aliases must deduplicate and expose a.hpp:2:9, got: {:?}",
        rep.findings()
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_and_tidy_reject_has_include_paired_with_synthetic_linemarker() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::{EditRequest, StopRequest};
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r8-m4-has-include-and-synthetic");
    tree.write("CMakeLists.txt", "project(r8m4)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = tree.write("a.hpp", "int x = missing;\n");
    tree.write(
        "a.cpp",
        "#if __has_include(\"a.hpp\")\n#endif\n# 1 \"a.hpp\" 1\nint a;\n# 2 \"a.cpp\" 2\n",
    );
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": "a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges {
        files: vec![hdr.clone()],
    };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];

    let edit_run =
        CheckEdit::new(ports, 20).run_detailed(&EditRequest::new(&hdr, &tree.0), &strict);
    let stop_run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    for (phase, run) in [("edit", &edit_run), ("stop", &stop_run)] {
        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R8-M4 ({phase}): __has_include + synthetic linemarker must fail closed: {run:?}"
        );
        for kind in [CheckKind::Lint, CheckKind::Typecheck] {
            assert!(
                run.checks
                    .iter()
                    .any(|c| c.kind == kind && c.status == CheckStatus::Skipped),
                "R8-M4 ({phase}): expected {kind:?} skipped/inconclusive, got: {:?}",
                run.checks
            );
            assert!(
                !run.checks
                    .iter()
                    .any(|c| c.kind == kind && c.status == CheckStatus::Pass),
                "R8-M4 ({phase}): {kind:?} must never pass on synthetic marker, got: {:?}",
                run.checks
            );
        }
    }

    // Genuine `#include "a.hpp"` and genuine `-include a.hpp` both expose a.hpp:1:9.
    for (label, source, args) in [
        (
            "real-include",
            "#include \"a.hpp\"\nint a;\n",
            vec![
                clangxx_bin.to_string_lossy().into_owned(),
                "-c".into(),
                "a.cpp".into(),
            ],
        ),
        (
            "forced-include",
            "int a;\n",
            vec![
                clangxx_bin.to_string_lossy().into_owned(),
                "-include".into(),
                "a.hpp".into(),
                "-c".into(),
                "a.cpp".into(),
            ],
        ),
    ] {
        tree.write("a.cpp", source);
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": "a.cpp",
                "arguments": args
            }])
            .to_string(),
        );
        let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);
        let Verdict::Fail(ref rep) = run.outcome.verdict else {
            panic!("R8-M4 ({label}): expected failure at a.hpp:1:9, got: {run:?}");
        };
        for kind in [CheckKind::Lint, CheckKind::Typecheck] {
            assert!(
                rep.findings().iter().any(|f| {
                    f.kind == kind
                        && f.location.path == std::path::Path::new("a.hpp")
                        && f.location.line == Some(1)
                        && f.location.column == Some(9)
                }),
                "R8-M4 ({label}): expected {kind:?} error at a.hpp:1:9, got: {:?}",
                rep.findings()
            );
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_clang_and_tidy_preserve_unicode_whitespace_and_reject_truncated_depfile() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::{PermissionsExt, symlink};

    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    // Part A: Unicode whitespace (U+00A0 and U+2003) in symlink alias directories preserves ambiguity.
    for (label, space) in [("nbsp", "\u{00a0}"), ("emspace", "\u{2003}")] {
        let tree = Tree::new(&format!("r8-m5-unicode-{label}"));
        tree.write("CMakeLists.txt", "project(r8m5)\n");
        tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
        tree.write(
            ".hookah.toml",
            "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
        );
        let hdr = tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
        let alias_dir_name = format!("x{space}y");
        std::fs::create_dir_all(tree.0.join(&alias_dir_name)).unwrap();
        symlink("../a.hpp", tree.0.join(&alias_dir_name).join("a.hpp")).unwrap();
        tree.write(
            "bar/a.cpp",
            &format!("#include \"../{alias_dir_name}/a.hpp\"\nint b() {{ return 0; }}\n"),
        );
        tree.write(
            "foo/a.cpp",
            "#include \"../a.hpp\"\nint f() { return 0; }\n",
        );
        tree.write(
            "compile_commands.json",
            &serde_json::json!([
                {
                    "directory": tree.0.to_string_lossy(),
                    "file": "bar/a.cpp",
                    "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "bar/a.cpp"]
                },
                {
                    "directory": tree.0.to_string_lossy(),
                    "file": "foo/a.cpp",
                    "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", "foo/a.cpp"]
                }
            ])
            .to_string(),
        );

        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        );
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: vec![hdr] };
        let noop = super::NoopPorts;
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
        strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];
        let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R8-M5 ({label}): Unicode space alias must preserve ambiguity, got: {run:?}"
        );
        for kind in [CheckKind::Lint, CheckKind::Typecheck] {
            assert!(
                run.checks
                    .iter()
                    .any(|c| c.kind == kind && c.status == CheckStatus::Skipped),
                "R8-M5 ({label}): expected {kind:?} skipped for ambiguity, got: {:?}",
                run.checks
            );
        }
    }

    // Part B: Controlled tampered depfile missing bar's included header must be Inconclusive.
    let tree = Tree::new("r8-m5-missing-depfile-key");
    tree.write("CMakeLists.txt", "project(r8m5b)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = tree.write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    tree.write(
        "bar/a.cpp",
        "#include \"../a.hpp\"\nint b() { return 0; }\n",
    );
    tree.write(
        "foo/a.cpp",
        "#include \"../a.hpp\"\nint f() { return 0; }\n",
    );
    let wrap_clang = tree.write(
        "wrap/clang++",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "\"{}\" \"$@\"\n",
                "rc=$?\n",
                "mf=\"\"\n",
                "is_bar=0\n",
                "prev=\"\"\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$prev\" = \"-MF\" ]; then mf=\"$a\"; fi\n",
                "  if [ \"$a\" = \"bar/a.cpp\" ]; then is_bar=1; fi\n",
                "  prev=\"$a\"\n",
                "done\n",
                "if [ \"$is_bar\" = \"1\" ] && [ -n \"$mf\" ]; then\n",
                "  printf 'probe: bar/a.cpp\\n' > \"$mf\"\n",
                "fi\n",
                "exit $rc\n",
            ),
            clangxx_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([
            {
                "directory": tree.0.to_string_lossy(),
                "file": "bar/a.cpp",
                "arguments": [wrap_clang.to_string_lossy(), "-DBAD=1", "-c", "bar/a.cpp"]
            },
            {
                "directory": tree.0.to_string_lossy(),
                "file": "foo/a.cpp",
                "arguments": [wrap_clang.to_string_lossy(), "-DBAD=0", "-c", "foo/a.cpp"]
            }
        ])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges { files: vec![hdr] };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];
    let run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "R8-M5 (tampered depfile): missing depfile key must be inconclusive, NEVER pass via foo: {run:?}"
    );
    for kind in [CheckKind::Lint, CheckKind::Typecheck] {
        assert!(
            run.checks
                .iter()
                .any(|c| c.kind == kind && c.status == CheckStatus::Skipped),
            "R8-M5 (tampered depfile): expected {kind:?} skipped/inconclusive, got: {:?}",
            run.checks
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_incomplete_final_stdout_fails_closed_in_edit_stop_and_baseline() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::PermissionsExt;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{BaselineState, BaselineStore, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::{EditRequest, StopRequest};
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r8-m6-incomplete-final-stdout");
    tree.write("CMakeLists.txt", "project(r8m6)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\n[slop]\nmode = \"off\"\n",
    );
    let hdr = tree.write("a.hpp", "int *p = 0;\n");
    let tu = tree.write(
        "a.cpp",
        "#include \"a.hpp\"\nint f() { return p != nullptr; }\n",
    );
    let wrap_tidy = tree.write(
        "wrap/clang-tidy",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "is_dump=0\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"--dump-config\" ]; then is_dump=1; fi\n",
                "done\n",
                "if [ \"$is_dump\" = \"0\" ]; then\n",
                "  sleep 2 2>/dev/null &\n",
                "fi\n",
                "exec \"{}\" \"$@\"\n",
            ),
            tidy_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_tidy, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );
    let path_str = format!(
        "{}:{}",
        tree.0.join("wrap").display(),
        clangxx_bin.parent().unwrap().display()
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| path_str.clone())),
            windows: false,
        },
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges {
        files: vec![hdr.clone()],
    };
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let slop = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(|_| None),
        windows: false,
    });
    let noop = super::NoopPorts;
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };
    let mut strict = CheckPolicy::strict();
    strict.required_checks = vec![CheckKind::Lint];

    let edit_run =
        CheckEdit::new(ports, 20).run_detailed(&EditRequest::new(&hdr, &tree.0), &strict);
    let stop_run = CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), &strict);
    let base_res = ComputeBaseline::new(ports).run(&tree.0, "s-r8m6");

    for (phase, run) in [("edit", &edit_run), ("stop", &stop_run)] {
        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R8-M6 ({phase}): incomplete final stdout must NEVER pass: {run:?}"
        );
        assert!(
            run.checks
                .iter()
                .any(|c| c.kind == CheckKind::Lint && c.status != CheckStatus::Pass),
            "R8-M6 ({phase}): expected incomplete/error lint status, got: {:?}",
            run.checks
        );
    }
    assert!(
        base_res.is_err(),
        "R8-M6 (baseline): incomplete final stdout must fail baseline rather than save clean pass"
    );
    assert!(
        matches!(baselines.state(&tree.0, "s-r8m6"), BaselineState::Failed(_)),
        "R8-M6 (baseline): expected Failed baseline state"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_baseline_filtering_preserves_uncertified_probe_incomplete_in_edit_and_stop() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::PermissionsExt;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::ports::{BaselineState, BaselineStore, Ports};
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::{EditRequest, StopRequest};
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r8-m7-baseline-preserves-uncertified");
    tree.write("CMakeLists.txt", "project(r8m7)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n[slop]\nmode = \"off\"\n",
    );
    let hdr = tree.write("a.hpp", "int x = missing;\n");
    let tu = tree.write("a.cpp", "#include \"a.hpp\"\nint f() { return 0; }\n");
    let fail_probe_flag = tree.0.join("fail-probe");
    let wrap_clang = tree.write(
        "wrap/clang++",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "is_probe=0\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"-H\" ]; then is_probe=1; fi\n",
                "done\n",
                "\"{}\" \"$@\"\n",
                "rc=$?\n",
                "if [ \"$is_probe\" = \"1\" ] && [ -f \"{}\" ]; then exit 1; fi\n",
                "exit $rc\n",
            ),
            clangxx_bin.display(),
            fail_probe_flag.display()
        ),
    );
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [wrap_clang.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        llvm_host_path(&tidy_bin),
    );
    let locator = FsLocator::with_home(None);
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let slop = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(|_| None),
        windows: false,
    });
    let noop = super::NoopPorts;

    // 1. Foreground SessionStart baseline captures the pre-existing error in both tools.
    let empty_changes = super::StaticChanges { files: vec![] };
    let base_ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &empty_changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };
    ComputeBaseline::new(base_ports)
        .run(&tree.0, "s-r8m7")
        .unwrap();
    assert!(
        matches!(baselines.state(&tree.0, "s-r8m7"), BaselineState::Ready(_)),
        "R8-M7: initial baseline must be Ready"
    );

    // 2. Append a clean line and make the `-H` probe exit 1; pre-existing error is filtered by
    //    baseline, yet incomplete coverage MUST survive in BOTH edit and stop.
    tree.write("a.hpp", "int x = missing;\nint changed;\n");
    std::fs::write(&fail_probe_flag, "1").unwrap();
    let changes = super::StaticChanges {
        files: vec![hdr.clone()],
    };
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };
    let mut strict = CheckPolicy::strict();
    strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];

    let edit_run = CheckEdit::new(ports, 20).run_detailed(
        &EditRequest::new(&hdr, &tree.0).with_session(Some("s-r8m7".into())),
        &strict,
    );
    let stop_run = CheckSession::new(ports, 20).run_detailed(
        &StopRequest::new(&tree.0).with_session(Some("s-r8m7".into())),
        &strict,
    );

    for (phase, run) in [("edit", &edit_run), ("stop", &stop_run)] {
        assert!(
            matches!(run.outcome.verdict, Verdict::Fail(_)),
            "R8-M7 ({phase}): failed probe must NEVER pass after baseline filters pre-existing error: {run:?}"
        );
        for kind in [CheckKind::Lint, CheckKind::Typecheck] {
            assert!(
                run.checks
                    .iter()
                    .any(|c| c.kind == kind && c.status == CheckStatus::Skipped),
                "R8-M7 ({phase}): expected {kind:?} skipped/incomplete check, got: {:?}",
                run.checks
            );
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_tidy_and_clang_share_one_lazy_edit_budget_across_distinct_arguments() {
    let clangxx_bin = require_llvm_bin("clang++");
    let tidy_bin = require_llvm_bin("clang-tidy");
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let tree = Tree::new("r8-m8-shared-edit-budget");
    tree.write("CMakeLists.txt", "project(r8m8)\n");
    tree.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nExtraArgs: ['-DSPECIAL']\n",
    );
    tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n[slop]\nmode = \"off\"\n",
    );
    let hdr = tree.write("a.hpp", "inline int ok = 1;\n");
    let tu = tree.write("a.cpp", "#include \"a.hpp\"\nint f() { return ok; }\n");
    let probe_log = tree.0.join("probe.log");
    let wrap_tidy = tree.write(
        "wrap/clang-tidy",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"--dump-config\" ]; then sleep 1.1; fi\n",
                "done\n",
                "exec \"{}\" \"$@\"\n",
            ),
            tidy_bin.display()
        ),
    );
    let wrap_clang = tree.write(
        "wrap/clang++",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"-H\" ]; then\n",
                "    echo probe >> \"{}\"\n",
                "    sleep 1.8\n",
                "  fi\n",
                "done\n",
                "exec \"{}\" \"$@\"\n",
            ),
            probe_log.display(),
            clangxx_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_tidy, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [wrap_clang.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );
    let path_str = format!(
        "{}:{}",
        tree.0.join("wrap").display(),
        clangxx_bin.parent().unwrap().display()
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| path_str.clone())),
            windows: false,
        },
    );
    let locator = FsLocator::with_home(None);
    let changes = super::StaticChanges {
        files: vec![hdr.clone()],
    };
    let noop = super::NoopPorts;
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
    strict.required_checks = vec![CheckKind::Lint, CheckKind::Typecheck];

    let started = Instant::now();
    let run = CheckEdit::new(ports, 20).run_detailed(&EditRequest::new(&hdr, &tree.0), &strict);
    let elapsed = started.elapsed();
    let probes = std::fs::read_to_string(&probe_log)
        .unwrap_or_default()
        .lines()
        .count();

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "R8-M8: exhausted shared edit budget must fail closed in strict mode: {run:?}"
    );
    for kind in [CheckKind::Lint, CheckKind::Typecheck] {
        assert!(
            run.checks
                .iter()
                .any(|c| c.kind == kind && c.status == CheckStatus::Skipped),
            "R8-M8: expected {kind:?} skipped when shared budget expires, got: {:?}",
            run.checks
        );
    }
    assert_eq!(
        probes, 1,
        "R8-M8: second tool must see shared 2.5s budget already expired (expected 1 probe, got {probes})"
    );
    assert!(
        elapsed.as_secs_f64() < 3.4,
        "R8-M8: combined edit with shared 2.5s budget must finish well under 3.4s, took {elapsed:?}"
    );
}

#[cfg(unix)]
fn require_llvm_tool(test_name: &str, tool: &str) -> std::path::PathBuf {
    find_real_llvm_bin(tool)
        .unwrap_or_else(|| panic!("{test_name}: requires live C/C++ host tool {tool} on PATH"))
}

struct StrictSemanticHarness {
    tree: Tree,
    host_bin: std::path::PathBuf,
    required: Vec<CheckKind>,
}

impl StrictSemanticHarness {
    fn new(label: &str, host_bin: std::path::PathBuf, required: Vec<CheckKind>) -> Self {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(semantic_fixture)\n");
        Self {
            tree,
            host_bin,
            required,
        }
    }

    fn run_edit(
        &self,
        target: &std::path::Path,
    ) -> hookah_application::usecases::request::CheckRun {
        self.run_with_host(
            llvm_host_path(&self.host_bin),
            vec![target.to_path_buf()],
            Some(target),
        )
    }

    fn run_stop(
        &self,
        changed: Vec<std::path::PathBuf>,
    ) -> hookah_application::usecases::request::CheckRun {
        self.run_with_host(llvm_host_path(&self.host_bin), changed, None)
    }

    fn run_with_host(
        &self,
        host: hookah_adapters::config::env::Host,
        changed: Vec<std::path::PathBuf>,
        edit_target: Option<&std::path::Path>,
    ) -> hookah_application::usecases::request::CheckRun {
        use hookah_adapters::ecosystems::cache::CacheConfig;
        use hookah_adapters::fs::FsLocator;
        use hookah_adapters::process::ProcessRunner;
        use hookah_application::ports::Ports;
        use hookah_application::usecases::check_edit::CheckEdit;
        use hookah_application::usecases::check_session::CheckSession;
        use hookah_application::usecases::request::{EditRequest, StopRequest};
        use hookah_domain::light::CheckPolicy;

        let detector =
            Ecosystems::with_cache_and_host(CacheConfig::from_lookup(|_| Some("1".into())), host);
        let locator = FsLocator::with_home(None);
        let changes = super::StaticChanges { files: changed };
        let noop = super::NoopPorts;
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
        strict.required_checks = self.required.clone();
        match edit_target {
            Some(target) => CheckEdit::new(ports, 20)
                .run_detailed(&EditRequest::new(target, &self.tree.0), &strict),
            None => {
                CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&self.tree.0), &strict)
            }
        }
    }
}

fn assert_skipped_kinds(
    run: &hookah_application::usecases::request::CheckRun,
    kinds: &[CheckKind],
    label: &str,
) {
    use hookah_domain::verdict::{CheckStatus, Verdict};

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "{label}: expected strict fail-closed skip, got: {run:?}"
    );
    for &kind in kinds {
        assert!(
            run.checks
                .iter()
                .any(|c| c.kind == kind && c.status == CheckStatus::Skipped),
            "{label}: expected {kind:?} skipped, got: {:?}",
            run.checks
        );
    }
}

fn run_r9_m2_unresolved_same_name_case(label: &str, reverse: bool) {
    let clangxx_bin = require_llvm_tool(label, "clang++");
    let fx = StrictSemanticHarness::new(label, clangxx_bin.clone(), vec![CheckKind::Typecheck]);
    let hdr = fx
        .tree
        .write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    fx.tree
        .write("a.cpp", "#include \"a.hpp\"\nint main() { return 0; }\n");
    fx.tree.write(
        ".hookah.toml",
        concat!(
            "[cpp]\n",
            "typecheck = \"clang\"\n",
            "[[cpp.test]]\n",
            "sources = [\"a.cpp\", \"a.hpp\"]\n",
            "target = \"unit\"\n",
            "names = [\"One\"]\n",
        ),
    );
    let good_row = serde_json::json!({
        "directory": fx.tree.0.to_string_lossy(),
        "file": "a.cpp",
        "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", "a.cpp"]
    });
    let unresolved_row = serde_json::json!({
        "directory": format!("{}/missing/..", fx.tree.0.display()),
        "file": "a.cpp",
        "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "a.cpp"]
    });
    let rows = if reverse {
        serde_json::json!([unresolved_row, good_row])
    } else {
        serde_json::json!([good_row, unresolved_row])
    };
    fx.tree.write("compile_commands.json", &rows.to_string());

    let edit_run = fx.run_edit(&hdr);
    let stop_run = fx.run_stop(vec![hdr]);
    assert_skipped_kinds(&edit_run, &[CheckKind::Typecheck], label);
    assert_skipped_kinds(&stop_run, &[CheckKind::Typecheck], label);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m2_unresolved_relative_competitor_good_first_skips() {
    run_r9_m2_unresolved_same_name_case("r9-m2-good-first", false);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m2_unresolved_relative_competitor_unresolved_first_skips() {
    run_r9_m2_unresolved_same_name_case("r9-m2-unresolved-first", true);
}

#[cfg(unix)]
fn run_r9_m3_relative_compdb_alias_case(label: &str, two_aliases: bool) {
    let clangxx_bin = require_llvm_tool(label, "clang++");
    let tidy_bin = require_llvm_tool(label, "clang-tidy");
    use hookah_domain::verdict::Verdict;
    use std::os::unix::fs::symlink;

    let fx = StrictSemanticHarness::new(label, tidy_bin, vec![CheckKind::Lint]);
    fx.tree
        .write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    fx.tree
        .write(".hookah.toml", "[cpp]\nlint = \"clang-tidy\"\n");
    let hdr = fx.tree.write("a.hpp", "int x = missing;\n");
    fx.tree.write(
        "real/a.cpp",
        "#ifndef SKIP\n#include \"../a.hpp\"\n#endif\nint ok() { return 0; }\n",
    );
    fx.tree.write(
        "real/.clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nExtraArgs: ['-DSKIP']\n",
    );
    std::fs::create_dir_all(fx.tree.0.join("v1")).unwrap();
    symlink("../real/a.cpp", fx.tree.0.join("v1/a.cpp")).unwrap();
    let mut rows = vec![serde_json::json!({
        "directory": ".",
        "file": "v1/a.cpp",
        "arguments": [clangxx_bin.to_string_lossy(), "-c", "v1/a.cpp"]
    })];
    if two_aliases {
        std::fs::create_dir_all(fx.tree.0.join("v2")).unwrap();
        symlink("../real/a.cpp", fx.tree.0.join("v2/a.cpp")).unwrap();
        rows.push(serde_json::json!({
            "directory": ".",
            "file": "v2/a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "v1/a.cpp"]
        }));
    }
    fx.tree.write(
        "compile_commands.json",
        &serde_json::Value::Array(rows).to_string(),
    );

    let edit_run = fx.run_edit(&hdr);
    let stop_run = fx.run_stop(vec![hdr]);
    assert!(
        matches!(
            edit_run.outcome.verdict,
            Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("a.hpp") && f.location.line == Some(1)
            })
        ),
        "{label} edit: expected a.hpp:1 error, got: {edit_run:?}"
    );
    assert!(
        matches!(
            stop_run.outcome.verdict,
            Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("a.hpp") && f.location.line == Some(1)
            })
        ),
        "{label} stop: expected a.hpp:1 error, got: {stop_run:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m3_relative_compdb_single_alias_preserves_lexical_path() {
    run_r9_m3_relative_compdb_alias_case("r9-m3-single-alias", false);
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m3_relative_compdb_two_aliases_preserves_lexical_path() {
    run_r9_m3_relative_compdb_alias_case("r9-m3-two-aliases", true);
}

#[cfg(unix)]
fn run_spoofed_include_never_certifies_case(label: &str, extra_flags: &[&str], source: &str) {
    let clangxx_bin = require_llvm_tool(label, "clang++");
    let tidy_bin = require_llvm_tool(label, "clang-tidy");
    let fx =
        StrictSemanticHarness::new(label, tidy_bin, vec![CheckKind::Lint, CheckKind::Typecheck]);
    fx.tree
        .write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    fx.tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = fx.tree.write("a.hpp", "int x = missing;\n");
    fx.tree.write("other/a.hpp", "#pragma once\nint other;\n");
    let tu = fx.tree.write("a.cpp", source);
    let mut args = vec![
        clangxx_bin.to_string_lossy().into_owned(),
        "-std=c++17".into(),
    ];
    args.extend(extra_flags.iter().map(|s| (*s).to_owned()));
    args.extend(["-c".into(), "a.cpp".into()]);
    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": fx.tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": args
        }])
        .to_string(),
    );

    let edit_run = fx.run_edit(&hdr);
    let stop_run = fx.run_stop(vec![hdr]);
    assert_skipped_kinds(&edit_run, &[CheckKind::Lint, CheckKind::Typecheck], label);
    assert_skipped_kinds(&stop_run, &[CheckKind::Lint, CheckKind::Typecheck], label);
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m4_raw_string_never_certifies_header() {
    run_spoofed_include_never_certifies_case(
        "r9-m4-raw-string",
        &[],
        concat!(
            "#if __has_include(\"a.hpp\")\n",
            "#endif\n",
            "const char* sample=R\"cpp(\n",
            "#include \"a.hpp\" /* clang -E -dI */\n",
            "# 2 \"a.cpp\"\n",
            "# 1 \"a.hpp\" 1\n",
            ")cpp\";\n",
        ),
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m4_raw_string_plus_marker_never_certifies_header() {
    run_spoofed_include_never_certifies_case(
        "r9-m4-raw-string-plus-marker",
        &[],
        concat!(
            "#if __has_include(\"a.hpp\")\n",
            "#endif\n",
            "const char* sample=R\"cpp(\n",
            "#include \"a.hpp\" /* clang -E -dI */\n",
            "# 2 \"a.cpp\"\n",
            "# 1 \"a.hpp\" 1\n",
            ")cpp\";\n",
            "# 1 \"a.hpp\" 1\n",
            "int fake;\n",
            "# 10 \"a.cpp\" 2\n",
        ),
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m5_skipped_pragma_once_gnu_marker_never_certifies_header() {
    run_spoofed_include_never_certifies_case(
        "r9-m5-gnu-marker",
        &[],
        concat!(
            "#if __has_include(\"a.hpp\")\n",
            "#endif\n",
            "#include \"other/a.hpp\"\n",
            "#include \"other/a.hpp\"\n",
            "# 4 \"a.cpp\"\n",
            "# 1 \"a.hpp\" 1\n",
            "int a;\n",
            "# 2 \"a.cpp\" 2\n",
        ),
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m5_skipped_pragma_once_line_directive_never_certifies_header() {
    run_spoofed_include_never_certifies_case(
        "r9-m5-line-directive",
        &[],
        concat!(
            "#if __has_include(\"a.hpp\")\n",
            "#endif\n",
            "#include \"other/a.hpp\"\n",
            "#include \"other/a.hpp\"\n",
            "#line 4 \"a.cpp\"\n",
            "# 1 \"a.hpp\" 1\n",
            "int a;\n",
            "# 2 \"a.cpp\" 2\n",
        ),
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m5_skipped_pragma_once_warning_suppressed_never_certifies_header() {
    run_spoofed_include_never_certifies_case(
        "r9-m5-warning-suppressed",
        &[],
        concat!(
            "#pragma clang diagnostic ignored \"-Wgnu-line-marker\"\n",
            "#if __has_include(\"a.hpp\")\n",
            "#endif\n",
            "#include \"other/a.hpp\"\n",
            "#include \"other/a.hpp\"\n",
            "#line 5 \"a.cpp\"\n",
            "# 1 \"a.hpp\" 1\n",
            "int a;\n",
            "# 2 \"a.cpp\" 2\n",
        ),
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m6_octal_escape_collision_never_credits_literal_digits_dir() {
    let clangxx_bin = require_llvm_tool("r9-m6-octal", "clang++");
    let tidy_bin = require_llvm_tool("r9-m6-octal", "clang-tidy");
    let fx = StrictSemanticHarness::new(
        "r9-m6-octal-collision",
        tidy_bin,
        vec![CheckKind::Lint, CheckKind::Typecheck],
    );
    fx.tree
        .write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    fx.tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    fx.tree.write("x\u{00A0}y/a.hpp", "int decl;\n");
    let target_hdr = fx.tree.write("x302240y/a.hpp", "int x = missing;\n");
    let tu = fx.tree.write(
        "a.cpp",
        "#if __has_include(\"x302240y/a.hpp\")\n#endif\n#include \"x\u{00A0}y/a.hpp\"\nint f() { return decl; }\n",
    );
    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": fx.tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let edit_run = fx.run_edit(&target_hdr);
    let stop_run = fx.run_stop(vec![target_hdr]);
    assert_skipped_kinds(
        &edit_run,
        &[CheckKind::Lint, CheckKind::Typecheck],
        "r9-m6-octal edit",
    );
    assert_skipped_kinds(
        &stop_run,
        &[CheckKind::Lint, CheckKind::Typecheck],
        "r9-m6-octal stop",
    );
}

#[cfg(unix)]
fn run_r9_m6_unrelated_nonascii_include_case(label: &str, dir_name: &str) {
    let clangxx_bin = require_llvm_tool(label, "clang++");
    let tidy_bin = require_llvm_tool(label, "clang-tidy");
    use hookah_domain::verdict::Verdict;

    let fx =
        StrictSemanticHarness::new(label, tidy_bin, vec![CheckKind::Lint, CheckKind::Typecheck]);
    fx.tree
        .write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    fx.tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    fx.tree
        .write(&format!("{dir_name}/lib.hpp"), "int lib_val = 0;\n");
    let hdr = fx.tree.write("a.hpp", "int x = missing;\n");
    let tu = fx.tree.write(
        "a.cpp",
        &format!(
            "#include \"{dir_name}/lib.hpp\"\n#include \"a.hpp\"\nint f() {{ return lib_val; }}\n"
        ),
    );
    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": fx.tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let run = fx.run_edit(&hdr);
    assert!(
        matches!(
            run.outcome.verdict,
            Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("a.hpp")
                    && f.kind == CheckKind::Typecheck
            }) && rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("a.hpp")
                    && f.kind == CheckKind::Lint
            })
        ),
        "{label}: unrelated non-ASCII include must preserve real diagnostics: {run:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m6_unrelated_cyrillic_include_preserves_diagnostics() {
    run_r9_m6_unrelated_nonascii_include_case("r9-m6-cyrillic", "тест");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m6_unrelated_cjk_include_preserves_diagnostics() {
    run_r9_m6_unrelated_nonascii_include_case("r9-m6-cjk", "中文");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m6_unrelated_nbsp_include_preserves_diagnostics() {
    run_r9_m6_unrelated_nonascii_include_case("r9-m6-nbsp", "u\u{00A0}d");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m6_unrelated_em_space_include_preserves_diagnostics() {
    run_r9_m6_unrelated_nonascii_include_case("r9-m6-em-space", "u\u{2003}d");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m6_unique_nonascii_header_and_exact_two_tu_ambiguity() {
    let clangxx_bin = require_llvm_tool("r9-m6-unique", "clang++");
    let tidy_bin = require_llvm_tool("r9-m6-unique", "clang-tidy");
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let fx = StrictSemanticHarness::new(
        "r9-m6-unique-and-ambig",
        tidy_bin,
        vec![CheckKind::Lint, CheckKind::Typecheck],
    );
    fx.tree
        .write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    fx.tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = fx.tree.write("тест/a.hpp", "int x = missing;\n");
    let tu1 = fx.tree.write(
        "foo/a.cpp",
        "#include \"../тест/a.hpp\"\nint f() { return 0; }\n",
    );
    let tu2 = fx.tree.write(
        "bar/a.cpp",
        "#include \"../тест/a.hpp\"\nint b() { return 0; }\n",
    );
    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": fx.tree.0.to_string_lossy(),
            "file": tu1.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "foo/a.cpp"]
        }])
        .to_string(),
    );

    let unique_run = fx.run_edit(&hdr);
    assert!(
        matches!(
            unique_run.outcome.verdict,
            Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("тест/a.hpp")
            })
        ),
        "R9-M6 unique non-ASCII header must expose error: {unique_run:?}"
    );

    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([
            {
                "directory": fx.tree.0.to_string_lossy(),
                "file": tu1.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "foo/a.cpp"]
            },
            {
                "directory": fx.tree.0.to_string_lossy(),
                "file": tu2.to_string_lossy(),
                "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", "bar/a.cpp"]
            }
        ])
        .to_string(),
    );
    let ambig_run = fx.run_edit(&hdr);
    assert!(
        ambig_run.checks.iter().any(|c| {
            c.status == CheckStatus::Skipped
                && c.reason
                    .as_deref()
                    .is_some_and(|r| r.contains("multiple translation units"))
        }),
        "R9-M6 exact ambiguity must report multiple translation units, got: {:?}",
        ambig_run.checks
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m7_unmatched_trace_with_missing_depfile_key_skips() {
    let clangxx_bin = require_llvm_tool("r9-m7", "clang++");
    let tidy_bin = require_llvm_tool("r9-m7", "clang-tidy");
    use std::os::unix::fs::{PermissionsExt, symlink};

    let fx = StrictSemanticHarness::new(
        "r9-m7-unmatched-trace-missing-dep",
        tidy_bin,
        vec![CheckKind::Lint, CheckKind::Typecheck],
    );
    fx.tree
        .write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    fx.tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = fx
        .tree
        .write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    std::fs::create_dir_all(fx.tree.0.join("bar")).unwrap();
    symlink("../a.hpp", fx.tree.0.join("bar/тест.hpp")).unwrap();
    fx.tree.write(
        "bar/a.cpp",
        "#include \"тест.hpp\"\nint b() { return 0; }\n",
    );
    fx.tree.write(
        "foo/a.cpp",
        "#include \"../a.hpp\"\nint f() { return 0; }\n",
    );
    let wrap_clang = fx.tree.write(
        "wrap/clang++",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "mf=\"\"\n",
                "is_bar=0\n",
                "is_probe=0\n",
                "prev=\"\"\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$prev\" = \"-MF\" ]; then mf=\"$a\"; fi\n",
                "  if [ \"$a\" = \"-H\" ]; then is_probe=1; fi\n",
                "  if [ \"$a\" = \"bar/a.cpp\" ]; then is_bar=1; fi\n",
                "  prev=\"$a\"\n",
                "done\n",
                "if [ \"$is_probe\" = \"1\" ] && [ \"$is_bar\" = \"1\" ]; then\n",
                "  \"{}\" \"$@\" >/dev/null\n",
                "  rc=$?\n",
                "  if [ -n \"$mf\" ]; then printf 'probe: bar/a.cpp\\n' > \"$mf\"; fi\n",
                "  exit $rc\n",
                "fi\n",
                "exec \"{}\" \"$@\"\n",
            ),
            clangxx_bin.display(),
            clangxx_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([
            {
                "directory": fx.tree.0.to_string_lossy(),
                "file": "bar/a.cpp",
                "arguments": [wrap_clang.to_string_lossy(), "-DBAD=1", "-c", "bar/a.cpp"]
            },
            {
                "directory": fx.tree.0.to_string_lossy(),
                "file": "foo/a.cpp",
                "arguments": [wrap_clang.to_string_lossy(), "-DBAD=0", "-c", "foo/a.cpp"]
            }
        ])
        .to_string(),
    );

    let edit_run = fx.run_edit(&hdr);
    let stop_run = fx.run_stop(vec![hdr]);
    assert_skipped_kinds(
        &edit_run,
        &[CheckKind::Lint, CheckKind::Typecheck],
        "r9-m7 edit",
    );
    assert_skipped_kinds(
        &stop_run,
        &[CheckKind::Lint, CheckKind::Typecheck],
        "r9-m7 stop",
    );
}

#[cfg(unix)]
fn run_relative_dir_diagnostic_preservation_case(label: &str, dir_name: &str) {
    run_relative_dir_diagnostic_preservation_with_decoy(label, dir_name, None);
}

fn run_relative_dir_diagnostic_preservation_with_decoy(
    label: &str,
    dir_name: &str,
    decoy_file: Option<&str>,
) {
    let clangxx_bin = require_llvm_tool(label, "clang++");
    let tidy_bin = require_llvm_tool(label, "clang-tidy");
    use hookah_domain::verdict::Verdict;

    let fx =
        StrictSemanticHarness::new(label, tidy_bin, vec![CheckKind::Lint, CheckKind::Typecheck]);
    fx.tree
        .write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    fx.tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    if let Some(decoy) = decoy_file {
        fx.tree.write(decoy, "unrelated regular file\n");
    }
    let hdr = fx
        .tree
        .write("a.hpp", "int *p = 0;\n#warning new_warning\n");
    let tu_rel = format!("{dir_name}/a.cpp");
    fx.tree.write(
        &tu_rel,
        "#include \"../a.hpp\"\nint f() { return p != nullptr; }\n",
    );
    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": fx.tree.0.to_string_lossy(),
            "file": tu_rel,
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-c", tu_rel]
        }])
        .to_string(),
    );

    let edit_run = fx.run_edit(&hdr);
    let stop_run = fx.run_stop(vec![hdr]);
    let has_both = |run: &hookah_application::usecases::request::CheckRun| {
        matches!(
            run.outcome.verdict,
            Verdict::Fail(ref rep)
                if rep.findings().iter().any(|f| {
                    f.kind == CheckKind::Lint
                        && f.location.path == std::path::Path::new("a.hpp")
                        && f.location.line == Some(1)
                        && f.rule.as_deref() == Some("modernize-use-nullptr")
                }) && rep.findings().iter().any(|f| {
                    f.kind == CheckKind::Typecheck
                        && f.location.path == std::path::Path::new("a.hpp")
                        && f.location.line == Some(2)
                })
        )
    };
    assert!(
        has_both(&edit_run),
        "{label} edit: must preserve both clang-tidy and clang warnings: {edit_run:?}"
    );
    assert!(
        has_both(&stop_run),
        "{label} stop: must preserve both clang-tidy and clang warnings: {stop_run:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m8_leading_whitespace_relative_path_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r9-m8-leading-space", " src");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r9_m10_shared_edit_budget_bounds_post_exit_pipe_collection() {
    let clangxx_bin = require_llvm_tool("r9-m10", "clang++");
    let tidy_bin = require_llvm_tool("r9-m10", "clang-tidy");
    use hookah_adapters::config::env::Host;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    let fx = StrictSemanticHarness::new(
        "r9-m10-pipe-drain-budget",
        tidy_bin.clone(),
        vec![CheckKind::Lint, CheckKind::Typecheck],
    );
    fx.tree.write(
        ".clang-tidy",
        "Checks: '-*,modernize-use-nullptr'\nExtraArgs: ['-DSPECIAL']\n",
    );
    fx.tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = fx.tree.write("a.hpp", "int *p = 0;\n");
    let tu = fx.tree.write(
        "a.cpp",
        "#include \"a.hpp\"\nint f() { return p != nullptr; }\n",
    );
    let dump_log = fx.tree.0.join("dump.log");
    let probe_log = fx.tree.0.join("probe.log");
    let wrap_tidy = fx.tree.write(
        "wrap/clang-tidy",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"--dump-config\" ]; then\n",
                "    echo dump >> \"{}\"\n",
                "    sleep 1\n",
                "  fi\n",
                "done\n",
                "exec \"{}\" \"$@\"\n",
            ),
            dump_log.display(),
            tidy_bin.display()
        ),
    );
    let wrap_clang = fx.tree.write(
        "wrap/clang++",
        &format!(
            concat!(
                "#!/bin/sh\n",
                "is_h=0\n",
                "for a in \"$@\"; do\n",
                "  if [ \"$a\" = \"-H\" ]; then is_h=1; fi\n",
                "done\n",
                "if [ \"$is_h\" = \"1\" ]; then\n",
                "  echo probe >> \"{}\"\n",
                "  sleep 1\n",
                "  sleep 3 &\n",
                "fi\n",
                "exec \"{}\" \"$@\"\n",
            ),
            probe_log.display(),
            clangxx_bin.display()
        ),
    );
    std::fs::set_permissions(&wrap_tidy, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&wrap_clang, std::fs::Permissions::from_mode(0o755)).unwrap();
    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": fx.tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [wrap_clang.to_string_lossy(), "-std=c++17", "-c", "a.cpp"]
        }])
        .to_string(),
    );
    let path_str = format!(
        "{}:{}",
        fx.tree.0.join("wrap").display(),
        clangxx_bin.parent().unwrap().display()
    );
    let host = Host {
        var: Box::new(move |k| (k == "PATH").then(|| path_str.clone())),
        windows: false,
    };

    let started = Instant::now();
    let run = fx.run_with_host(host, vec![hdr.clone()], Some(&hdr));
    let elapsed = started.elapsed();
    let finished_wall = std::time::SystemTime::now();
    let dump_started = std::fs::metadata(&dump_log).unwrap().modified().unwrap();
    let since_dump_entry = finished_wall
        .duration_since(dump_started)
        .unwrap_or_default();
    let dumps = std::fs::read_to_string(&dump_log)
        .unwrap_or_default()
        .lines()
        .count();
    let probes = std::fs::read_to_string(&probe_log)
        .unwrap_or_default()
        .lines()
        .count();

    assert_skipped_kinds(&run, &[CheckKind::Lint, CheckKind::Typecheck], "r9-m10");
    assert_eq!(dumps, 1, "R9-M10: expected 1 dump, got {dumps}");
    assert_eq!(probes, 1, "R9-M10: expected 1 probe, got {probes}");
    assert!(
        since_dump_entry.as_secs_f64() < 2.85,
        "R10-M5: production tidy discovery from --dump-config entry must enforce 2.5s hard drain deadline (took {since_dump_entry:?}, total {elapsed:?})"
    );
    assert!(
        elapsed.as_secs_f64() < 3.2,
        "R10-M5: total edit discovery must stay bounded near 2.5s (took {elapsed:?}, from dump {since_dump_entry:?})"
    );
}

#[cfg(unix)]
fn run_r10_m2_diff_basename_alias_case(label: &str, reverse: bool) {
    let clangxx_bin = require_llvm_tool(label, "clang++");
    use std::os::unix::fs::symlink;

    let fx = StrictSemanticHarness::new(label, clangxx_bin.clone(), vec![CheckKind::Typecheck]);
    let hdr = fx
        .tree
        .write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    let tu = fx
        .tree
        .write("a.cpp", "#include \"a.hpp\"\nint main() { return 0; }\n");
    symlink("a.cpp", fx.tree.0.join("alias.cpp")).unwrap();
    fx.tree.write(
        ".hookah.toml",
        concat!(
            "[cpp]\n",
            "typecheck = \"clang\"\n",
            "[[cpp.test]]\n",
            "sources = [\"a.cpp\", \"a.hpp\"]\n",
            "target = \"unit\"\n",
            "names = [\"One\"]\n",
        ),
    );
    let good_row = serde_json::json!({
        "directory": fx.tree.0.to_string_lossy(),
        "file": "a.cpp",
        "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=0", "-c", "a.cpp"]
    });
    let unresolved_row = serde_json::json!({
        "directory": format!("{}/missing/..", fx.tree.0.display()),
        "file": "alias.cpp",
        "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "alias.cpp"]
    });
    let rows = if reverse {
        serde_json::json!([unresolved_row, good_row])
    } else {
        serde_json::json!([good_row, unresolved_row])
    };
    fx.tree.write("compile_commands.json", &rows.to_string());

    let hdr_edit = fx.run_edit(&hdr);
    let tu_edit = fx.run_edit(&tu);
    let stop_run = fx.run_stop(vec![hdr, tu]);
    assert_skipped_kinds(&hdr_edit, &[CheckKind::Typecheck], label);
    assert_skipped_kinds(&tu_edit, &[CheckKind::Typecheck], label);
    assert_skipped_kinds(&stop_run, &[CheckKind::Typecheck], label);
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m2_unresolved_diff_basename_alias_good_first_skips() {
    run_r10_m2_diff_basename_alias_case("r10-m2-good-first", false);
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m2_unresolved_diff_basename_alias_unresolved_first_skips() {
    run_r10_m2_diff_basename_alias_case("r10-m2-unresolved-first", true);
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m2_restoring_alias_dir_conflicts_and_sole_alias_exposes_error() {
    let clangxx_bin = require_llvm_tool("r10-m2-restore", "clang++");
    use hookah_domain::verdict::Verdict;
    use std::os::unix::fs::symlink;

    let fx = StrictSemanticHarness::new(
        "r10-m2-restore",
        clangxx_bin.clone(),
        vec![CheckKind::Typecheck],
    );
    let hdr = fx
        .tree
        .write("a.hpp", "#if BAD\nint x = missing;\n#endif\n");
    fx.tree
        .write("a.cpp", "#include \"a.hpp\"\nint main() { return 0; }\n");
    symlink("a.cpp", fx.tree.0.join("alias.cpp")).unwrap();
    std::fs::create_dir_all(fx.tree.0.join("missing")).unwrap();
    fx.tree.write(
        ".hookah.toml",
        concat!(
            "[cpp]\n",
            "typecheck = \"clang\"\n",
            "[[cpp.test]]\n",
            "sources = [\"a.cpp\", \"a.hpp\"]\n",
            "target = \"unit\"\n",
            "names = [\"One\"]\n",
        ),
    );
    let alias_row = serde_json::json!({
        "directory": format!("{}/missing/..", fx.tree.0.display()),
        "file": "alias.cpp",
        "arguments": [clangxx_bin.to_string_lossy(), "-DBAD=1", "-c", "alias.cpp"]
    });
    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([alias_row]).to_string(),
    );

    let run = fx.run_edit(&hdr);
    assert!(
        matches!(
            run.outcome.verdict,
            Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("a.hpp") && f.location.line == Some(2)
            })
        ),
        "R10-M2 sole alias row after creating directory must expose a.hpp:2: {run:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m3_suppressed_angle_skip_line_reset_skips() {
    run_spoofed_include_never_certifies_case(
        "r10-m3-line-reset",
        &["-Iother"],
        concat!(
            "#pragma clang diagnostic ignored \"-Wgnu-line-marker\"\n",
            "#if __has_include(\"a.hpp\")\n",
            "#endif\n",
            "#include \"other/a.hpp\"\n",
            "#include <a.hpp>\n",
            "#line 6 \"a.cpp\"\n",
            "# 1 \"a.hpp\" 1\n",
            "int a;\n",
            "# 2 \"a.cpp\" 2\n",
        ),
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m3_suppressed_angle_skip_gnu_reset_skips() {
    run_spoofed_include_never_certifies_case(
        "r10-m3-gnu-reset",
        &["-Iother"],
        concat!(
            "#pragma clang diagnostic ignored \"-Wgnu-line-marker\"\n",
            "#if __has_include(\"a.hpp\")\n",
            "#endif\n",
            "#include \"other/a.hpp\"\n",
            "#include <a.hpp>\n",
            "# 6 \"a.cpp\"\n",
            "# 1 \"a.hpp\" 1\n",
            "int a;\n",
            "# 2 \"a.cpp\" 2\n",
        ),
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m3_genuine_quoted_root_include_exposes_error() {
    let clangxx_bin = require_llvm_tool("r10-m3-real", "clang++");
    let tidy_bin = require_llvm_tool("r10-m3-real", "clang-tidy");
    use hookah_domain::verdict::Verdict;

    let fx = StrictSemanticHarness::new(
        "r10-m3-real-control",
        tidy_bin,
        vec![CheckKind::Lint, CheckKind::Typecheck],
    );
    fx.tree
        .write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    fx.tree.write(
        ".hookah.toml",
        "[cpp]\nlint = \"clang-tidy\"\ntypecheck = \"clang\"\n",
    );
    let hdr = fx.tree.write("a.hpp", "int x = missing;\n");
    fx.tree.write("other/a.hpp", "#pragma once\nint other;\n");
    let tu = fx
        .tree
        .write("a.cpp", "#include \"other/a.hpp\"\n#include \"a.hpp\"\n");
    fx.tree.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": fx.tree.0.to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [clangxx_bin.to_string_lossy(), "-std=c++17", "-Iother", "-c", "a.cpp"]
        }])
        .to_string(),
    );

    let run = fx.run_edit(&hdr);
    assert!(
        matches!(
            run.outcome.verdict,
            Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("a.hpp") && f.kind == CheckKind::Typecheck
            }) && rep.findings().iter().any(|f| {
                f.location.path == std::path::Path::new("a.hpp") && f.kind == CheckKind::Lint
            })
        ),
        "R10-M3 real quoted root include control must expose errors: {run:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m4_tilde_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r10-m4-tilde", "~src");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m4_caret_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r10-m4-caret", "^src");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m4_in_function_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r10-m4-in-fn", "In function src");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r10_m4_in_file_included_from_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case(
        "r10-m4-in-file-inc",
        "In file included from src",
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r11_m2_pipe_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r11-m2-pipe", "|src");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r11_m2_numbered_pipe_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r11-m2-numbered-pipe", "123 |src");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r11_m3_repeated_severity_marker_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r11-m3-severity-dir", "test: warning: x");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r12_m1_numeric_warning_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r12-m1-num-warn", "test:1: warning: x");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r12_m1_line_col_warning_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r12-m1-line-col-warn", "test:42:2: warning: x");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r12_m1_numeric_note_dir_preserves_clang_and_tidy_warnings() {
    run_relative_dir_diagnostic_preservation_case("r12-m1-num-note", "test:1: note: x");
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_m2_numeric_warning_dir_with_existing_test_file_preserves_warnings() {
    run_relative_dir_diagnostic_preservation_with_decoy(
        "r13-m2-num-warn-decoy",
        "test:1: warning: x",
        Some("test"),
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_m2_line_col_warning_dir_with_existing_test_file_preserves_warnings() {
    run_relative_dir_diagnostic_preservation_with_decoy(
        "r13-m2-line-col-warn-decoy",
        "test:42:2: warning: x",
        Some("test"),
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_m2_numeric_note_dir_with_existing_test_file_preserves_warnings() {
    run_relative_dir_diagnostic_preservation_with_decoy(
        "r13-m2-num-note-decoy",
        "test:1: note: x",
        Some("test"),
    );
}
