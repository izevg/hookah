//! Round 14 CMake recorded-dependency freshness (leaf replacement, directory swap, symlink
//! retarget) and Make dispatch (`SHELL`, conditionals) regression tests.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;

use super::super::Tree;
use super::super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, assert_ctest_one_failure, assert_stale_freshness_error,
    configure_and_build, ensure_cmake_prereqs, run_makefile2_tamper_case, run_strict_test_session,
    write_unit_hookah_toml,
};

enum HeaderSwapMode {
    LeafReplace,
    DirSwap,
    SymlinkRetarget,
}

fn run_recorded_dep_swap_case(
    label: &str,
    generator: GeneratorSpec,
    scanner_only: bool,
    mode: HeaderSwapMode,
    verify_clean_rebuild: bool,
) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let scanner_line = if scanner_only {
        "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n"
    } else {
        ""
    };
    tree.write("new/a.hpp", "const int answer = 1;\n");
    match mode {
        HeaderSwapMode::LeafReplace | HeaderSwapMode::DirSwap => {
            tree.write("live/a.hpp", "const int answer = 0;\n");
        }
        HeaderSwapMode::SymlinkRetarget => {
            tree.write("orig/a.hpp", "const int answer = 0;\n");
            symlink("orig", tree.0.join("live")).unwrap();
        }
    }
    tree.write(
        "a.cpp",
        "#include \"live/a.hpp\"\nint main() { return answer; }\n",
    );
    tree.write("b.cpp", "int unused_fn() { return 0; }\n");
    tree.write(
        "CMakeLists.txt",
        &format!(
            "cmake_minimum_required(VERSION 3.20)\n{scanner_line}project(r14_fresh CXX)\nenable_testing()\nadd_executable(unit a.cpp b.cpp)\nadd_test(NAME One COMMAND unit)\n"
        ),
    );
    std::thread::sleep(std::time::Duration::from_millis(50));
    configure_and_build(&tree.0, generator, false);
    std::thread::sleep(std::time::Duration::from_millis(50));

    let selected_rel = match mode {
        HeaderSwapMode::LeafReplace => {
            fs::rename(tree.0.join("new/a.hpp"), tree.0.join("live/a.hpp")).unwrap();
            "live/a.hpp"
        }
        HeaderSwapMode::DirSwap => {
            fs::rename(tree.0.join("live"), tree.0.join("old")).unwrap();
            fs::rename(tree.0.join("new"), tree.0.join("live")).unwrap();
            "live/a.hpp"
        }
        HeaderSwapMode::SymlinkRetarget => {
            fs::remove_file(tree.0.join("live")).unwrap();
            symlink("new", tree.0.join("live")).unwrap();
            "new/a.hpp"
        }
    };
    let selected_abs = tree.0.join(selected_rel);
    write_unit_hookah_toml(&tree.0, generator, ExeMapping::Omitted, &[selected_rel]);

    let stale_run = run_strict_test_session(&tree, vec![selected_abs.clone()], true);
    assert_stale_freshness_error(&stale_run, label);

    if verify_clean_rebuild {
        configure_and_build(&tree.0, generator, true);
        let clean_run = run_strict_test_session(&tree, vec![selected_abs], true);
        assert_ctest_one_failure(&clean_run, label);
    }
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b1_leaf_replace_ninja_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b1-leaf-ninja",
        GeneratorSpec::Ninja,
        false,
        HeaderSwapMode::LeafReplace,
        true,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b1_leaf_replace_multiconfig_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b1-leaf-mc",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
        HeaderSwapMode::LeafReplace,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b1_leaf_replace_default_make_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b1-leaf-make",
        GeneratorSpec::UnixMakefiles,
        false,
        HeaderSwapMode::LeafReplace,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b1_leaf_replace_scanner_make_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b1-leaf-scan-make",
        GeneratorSpec::UnixMakefiles,
        true,
        HeaderSwapMode::LeafReplace,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b1_dir_swap_ninja_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b1-dir-ninja",
        GeneratorSpec::Ninja,
        false,
        HeaderSwapMode::DirSwap,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b1_dir_swap_multiconfig_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b1-dir-mc",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
        HeaderSwapMode::DirSwap,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b1_dir_swap_default_make_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b1-dir-make",
        GeneratorSpec::UnixMakefiles,
        false,
        HeaderSwapMode::DirSwap,
        true,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b1_dir_swap_scanner_make_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b1-dir-scan-make",
        GeneratorSpec::UnixMakefiles,
        true,
        HeaderSwapMode::DirSwap,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b2_symlink_retarget_ninja_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b2-sym-ninja",
        GeneratorSpec::Ninja,
        false,
        HeaderSwapMode::SymlinkRetarget,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b2_symlink_retarget_multiconfig_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b2-sym-mc",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
        HeaderSwapMode::SymlinkRetarget,
        true,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b2_symlink_retarget_default_make_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b2-sym-make",
        GeneratorSpec::UnixMakefiles,
        false,
        HeaderSwapMode::SymlinkRetarget,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b2_symlink_retarget_scanner_make_rejects_stale() {
    run_recorded_dep_swap_case(
        "r14-b2-sym-scan-make",
        GeneratorSpec::UnixMakefiles,
        true,
        HeaderSwapMode::SymlinkRetarget,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b3_makefile2_rejects_shell_override_explicit() {
    run_makefile2_tamper_case(
        "r14-b3-shell-explicit",
        ExeMapping::Explicit,
        |_, mf2| format!("{mf2}\nSHELL := /usr/bin/true\n"),
        true,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b3_makefile2_rejects_shell_override_omitted() {
    run_makefile2_tamper_case(
        "r14-b3-shell-omitted",
        ExeMapping::Omitted,
        |_, mf2| format!("{mf2}\nSHELL := /usr/bin/true\n"),
        false,
    );
}

fn wrap_unit_all_in_false_ifeq(mf2: &str) -> String {
    let target_line = "CMakeFiles/unit.dir/all:";
    let phony_line = ".PHONY : CMakeFiles/unit.dir/all";
    let with_if = mf2.replacen(target_line, &format!("ifeq (1,0)\n{target_line}"), 1);
    with_if.replacen(
        phony_line,
        &format!("else\n{target_line}\nendif\n{phony_line}"),
        1,
    )
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b4_makefile2_rejects_inactive_ifeq_rule_explicit() {
    run_makefile2_tamper_case(
        "r14-b4-ifeq-explicit",
        ExeMapping::Explicit,
        |_, mf2| wrap_unit_all_in_false_ifeq(mf2),
        true,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r14_b4_makefile2_rejects_inactive_ifeq_rule_omitted() {
    run_makefile2_tamper_case(
        "r14-b4-ifeq-omitted",
        ExeMapping::Omitted,
        |_, mf2| wrap_unit_all_in_false_ifeq(mf2),
        false,
    );
}
