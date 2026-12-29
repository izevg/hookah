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
    tree.write(".clang-format-ignore", "vendor/\n");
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
