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
fn clang_tidy_specializes_header_via_explicit_mapping_with_escaped_header_filter() {
    let tree = Tree::new("tidy-header");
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
            "arguments": ["clang++", "-I../include", "-c", tu.to_string_lossy()],
        }]),
    );
    let adapter = Ecosystems::from_env();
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
            src.to_string_lossy().into_owned(),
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
    let candidates = [
        std::path::PathBuf::from(format!("/opt/homebrew/opt/llvm/bin/{tool}")),
        std::path::PathBuf::from(format!("/usr/local/opt/llvm/bin/{tool}")),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        let exe = if cfg!(windows) {
            format!("{tool}.exe")
        } else {
            tool.to_owned()
        };
        for dir in std::env::split_paths(&path_var) {
            let full = dir.join(&exe);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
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

#[test]
fn real_clang_tidy_rejects_mismatched_input_handles_relative_dir_and_out_of_source_diags() {
    let Some(tidy_bin) = find_real_llvm_bin("clang-tidy") else {
        return;
    };
    let Some(clangxx_bin) = find_real_llvm_bin("clang++") else {
        return;
    };
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::fs::FsLocator;
    use hookah_adapters::process::ProcessRunner;
    use hookah_application::ports::Ports;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::{CheckStatus, Verdict};

    let run_strict_lint = |tree: &Tree, changed: Vec<std::path::PathBuf>| {
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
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
    };

    // B3: mismatched operand in tidy row must NOT credit coverage and must fail strict lint.
    let t_b3 = Tree::new("real-b3");
    t_b3.write("CMakeLists.txt", "project(b3)\n");
    t_b3.write(".clang-tidy", "Checks: 'modernize-use-nullptr'\n");
    let a_b3 = t_b3.write("a.cpp", "int val = undeclared;\n");
    t_b3.write("bogus.cpp", "int ok = 1;\n");
    t_b3.write(
        "compile_commands.json",
        &serde_json::json!([{
            "directory": t_b3.0.to_string_lossy(),
            "file": "a.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "bogus.cpp"]
        }])
        .to_string(),
    );
    let r_b3 = run_strict_lint(&t_b3, vec![a_b3.clone()]);
    assert!(matches!(r_b3.outcome.verdict, Verdict::Fail(_)));
    assert!(r_b3.checks.iter().any(|c| c.status == CheckStatus::Skipped));

    // B4: relative directory "." in both root and build-tree databases must check the real file.
    for (label, db_rel, dir_val, src_rel, arg_src) in [
        (
            "real-b4-root",
            "compile_commands.json",
            ".",
            "a.cpp",
            "a.cpp",
        ),
        (
            "real-b4-build",
            "build/compile_commands.json",
            ".",
            "src/a.cpp",
            "../src/a.cpp",
        ),
    ] {
        let t_b4 = Tree::new(label);
        t_b4.write("CMakeLists.txt", "project(b4)\n");
        t_b4.write(".clang-tidy", "Checks: 'modernize-use-nullptr'\n");
        let src = t_b4.write(src_rel, "int x = bad_symbol;\n");
        t_b4.write(
            db_rel,
            &serde_json::json!([{
                "directory": dir_val,
                "file": arg_src,
                "arguments": [clangxx_bin.to_string_lossy(), "-c", arg_src]
            }])
            .to_string(),
        );
        let r_b4 = run_strict_lint(&t_b4, vec![src]);
        assert!(
            matches!(r_b4.outcome.verdict, Verdict::Fail(ref rep) if rep.findings().iter().any(|f| f.message.contains("bad_symbol"))),
            "{label}: expected real error on bad_symbol, got: {r_b4:?}"
        );
    }

    // M3: out-of-source build with relative "../src/test.cpp" resolves diagnostic into project scope.
    let t_m3 = Tree::new("real-m3");
    t_m3.write("CMakeLists.txt", "project(m3)\n");
    t_m3.write(".clang-tidy", "Checks: 'modernize-use-nullptr'\n");
    let src_m3 = t_m3.write("src/test.cpp", "int* p = 0;\n");
    let build_m3 = t_m3.0.join("build");
    t_m3.write(
        "build/compile_commands.json",
        &serde_json::json!([{
            "directory": build_m3.to_string_lossy(),
            "file": "../src/test.cpp",
            "arguments": [clangxx_bin.to_string_lossy(), "-c", "../src/test.cpp"]
        }])
        .to_string(),
    );
    let r_m3 = run_strict_lint(&t_m3, vec![src_m3]);
    assert!(
        matches!(
            r_m3.outcome.verdict,
            Verdict::Fail(ref rep)
                if rep.findings().iter().any(|f| {
                    f.location.path == std::path::Path::new("src/test.cpp")
                        && f.rule.as_deref() == Some("modernize-use-nullptr")
                })
        ),
        "M3: expected out-of-source relative warning at src/test.cpp, got: {r_m3:?}"
    );
}

#[test]
fn real_clang_tidy_relative_header_filter_stays_consistent_across_baseline_edit_and_stop() {
    let Some(tidy_bin) = find_real_llvm_bin("clang-tidy") else {
        return;
    };
    let Some(clangxx_bin) = find_real_llvm_bin("clang++") else {
        return;
    };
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
fn real_clang_format_ignore_matches_installed_clang_format_on_counterexamples() {
    let Some(fmt_bin) = find_real_llvm_bin("clang-format") else {
        return;
    };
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
fn real_relative_clang_driver_resolves_against_row_directory_regardless_of_launch_cwd() {
    let Some(real_clangxx) = find_real_llvm_bin("clang++") else {
        return;
    };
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
fn real_clang_rejects_inactive_if0_raw_string_and_stale_intermediate_depfile_header_coverage() {
    let Some(clangxx_bin) = find_real_llvm_bin("clang++") else {
        return;
    };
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
