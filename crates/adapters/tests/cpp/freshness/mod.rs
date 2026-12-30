//! Round 13 CMake freshness (deep directory moves, unrelated sibling controls) and Make dispatch
//! regression tests.

#![cfg(unix)]

mod r14;
mod r15;
mod r16;
mod r17;
mod r19;

use std::fs;
use std::path::PathBuf;

use hookah_domain::verdict::Verdict;

use super::Tree;
use super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, assert_ctest_one_failure, assert_stale_freshness_error,
    configure_and_build, ensure_cmake_prereqs, run_makefile2_tamper_case, run_strict_test_session,
    write_unit_hookah_toml,
};

fn setup_deep_moved_dir_fixture(
    label: &str,
    generator: GeneratorSpec,
    mapping: ExeMapping,
    depth: usize,
) -> (Tree, std::path::PathBuf) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let nested = "e/".repeat(depth);
    let incoming_hdr = format!("incoming/{nested}a.hpp");
    let future_hdr = format!("sub/{nested}a.hpp");
    tree.write(&incoming_hdr, "const int answer = 1;\n");
    tree.write("fallback/a.hpp", "const int answer = 0;\n");
    let include_block = format!(
        "#if __has_include(\"{future_hdr}\")\n#include \"{future_hdr}\"\n#else\nconst int answer = 0;\n#endif\n"
    );
    tree.write(
        "a.cpp",
        &format!("{include_block}int main() {{ return answer; }}\n"),
    );
    tree.write(
        "b.cpp",
        &format!("{include_block}int unused_fn() {{ return answer; }}\n"),
    );
    tree.write(
        "CMakeLists.txt",
        concat!(
            "cmake_minimum_required(VERSION 3.20)\n",
            "project(deep_move CXX)\n",
            "enable_testing()\n",
            "add_executable(unit a.cpp b.cpp)\n",
            "target_include_directories(unit PRIVATE sub fallback)\n",
            "add_test(NAME One COMMAND unit)\n",
        ),
    );
    std::thread::sleep(std::time::Duration::from_millis(generator.edit_delay_ms()));
    configure_and_build(&tree.0, generator, false);

    fs::rename(tree.0.join("incoming"), tree.0.join("sub")).unwrap();
    let moved_hdr = tree.0.join(&future_hdr);
    write_unit_hookah_toml(&tree.0, generator, mapping, &[future_hdr.as_str()]);
    (tree, moved_hdr)
}

pub(super) fn run_stale_case(label: &str, tree: Tree, selected: PathBuf) {
    let stale_run = run_strict_test_session(&tree, vec![selected], true);

    assert_stale_freshness_error(&stale_run, label);
}

pub(super) fn run_clean_rebuild_ctest_case(
    label: &str,
    generator: GeneratorSpec,
    tree: Tree,
    selected: PathBuf,
) {
    configure_and_build(&tree.0, generator, true);

    let clean_run = run_strict_test_session(&tree, vec![selected], true);

    assert_ctest_one_failure(&clean_run, label);
}

fn run_deep_moved_dir_stale_case(
    label: &str,
    generator: GeneratorSpec,
    mapping: ExeMapping,
    depth: usize,
) {
    let (tree, moved_hdr) = setup_deep_moved_dir_fixture(label, generator, mapping, depth);
    run_stale_case(label, tree, moved_hdr);
}

fn run_deep_moved_dir_clean_rebuild_case(
    label: &str,
    generator: GeneratorSpec,
    mapping: ExeMapping,
    depth: usize,
) {
    let (tree, moved_hdr) = setup_deep_moved_dir_fixture(label, generator, mapping, depth);
    run_clean_rebuild_ctest_case(label, generator, tree, moved_hdr);
}

fn run_ignored_sibling_clean_control(label: &str, generator: GeneratorSpec, scanner_only: bool) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let scanner_line = if scanner_only {
        "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n"
    } else {
        ""
    };
    let hdr = tree.write("nested/a.hpp", "const int a_val = 1;\n");
    tree.write("other/b.hpp", "const int b_val = 0;\n");
    tree.write(
        "a.cpp",
        "#include \"nested/a.hpp\"\nint unused_a() { return a_val; }\n",
    );
    tree.write(
        "b.cpp",
        "#include \"other/b.hpp\"\nint main() { return b_val; }\n",
    );
    tree.write(
        "CMakeLists.txt",
        &format!(
            "cmake_minimum_required(VERSION 3.20)\n{scanner_line}project(r13_m1 CXX)\nenable_testing()\nadd_executable(unit a.cpp b.cpp)\nadd_test(NAME One COMMAND unit)\n"
        ),
    );
    configure_and_build(&tree.0, generator, false);
    std::thread::sleep(std::time::Duration::from_millis(generator.edit_delay_ms()));
    tree.write("nested/sibling.txt", "unrelated\n");
    write_unit_hookah_toml(&tree.0, generator, ExeMapping::Omitted, &["nested/a.hpp"]);

    let run = run_strict_test_session(&tree, vec![hdr], true);

    assert_eq!(
        run.outcome.verdict,
        Verdict::Pass,
        "{label}: unrelated sibling file in recorded header directory must pass cleanly: {run:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b1_moved_31_level_dir_ninja_explicit_rejects_stale() {
    run_deep_moved_dir_stale_case(
        "r13-b1-31-ninja-explicit",
        GeneratorSpec::Ninja,
        ExeMapping::Explicit,
        31,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b1_moved_33_level_dir_ninja_explicit_rejects_stale() {
    run_deep_moved_dir_stale_case(
        "r13-b1-33-ninja-explicit",
        GeneratorSpec::Ninja,
        ExeMapping::Explicit,
        33,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b1_moved_33_level_dir_ninja_explicit_clean_rebuild_fails_ctest() {
    run_deep_moved_dir_clean_rebuild_case(
        "r13-b1-33-ninja-clean",
        GeneratorSpec::Ninja,
        ExeMapping::Explicit,
        33,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b1_moved_33_level_dir_multiconfig_omitted_rejects_stale() {
    run_deep_moved_dir_stale_case(
        "r13-b1-33-mc-omitted",
        GeneratorSpec::NinjaMultiConfigDebug,
        ExeMapping::Omitted,
        33,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b1_moved_33_level_dir_make_explicit_rejects_stale() {
    run_deep_moved_dir_stale_case(
        "r13-b1-33-make-explicit",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Explicit,
        33,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_m1_ignored_sibling_file_passes_on_ninja() {
    run_ignored_sibling_clean_control("r13-m1-ninja", GeneratorSpec::Ninja, false);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_m1_ignored_sibling_file_passes_on_multiconfig() {
    run_ignored_sibling_clean_control(
        "r13-m1-multiconfig",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_m1_ignored_sibling_file_passes_on_default_make() {
    run_ignored_sibling_clean_control("r13-m1-default-make", GeneratorSpec::UnixMakefiles, false);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_m1_ignored_sibling_file_passes_on_scanner_only_make() {
    run_ignored_sibling_clean_control("r13-m1-scanner-make", GeneratorSpec::UnixMakefiles, true);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b2_makefile2_rejects_call_eval_explicit() {
    run_makefile2_tamper_case(
        "r13-b2-call-eval-explicit",
        ExeMapping::Explicit,
        |_, mf2| format!("{mf2}\n$(call eval,MAKESILENT := -n)\n"),
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b2_makefile2_rejects_call_eval_omitted() {
    run_makefile2_tamper_case("r13-b2-call-eval-omitted", ExeMapping::Omitted, |_, mf2| {
        format!("{mf2}\n$(call eval,MAKESILENT := -n)\n")
    });
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b3_makefile2_rejects_export_makefiles_explicit() {
    run_makefile2_tamper_case(
        "r13-b3-makefiles-explicit",
        ExeMapping::Explicit,
        |root, mf2| {
            fs::write(root.join("build/flags.mk"), "MAKEFLAGS += -n\n").unwrap();
            format!("{mf2}\nexport MAKEFILES := flags.mk\n")
        },
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b3_makefile2_rejects_export_makefiles_omitted() {
    run_makefile2_tamper_case(
        "r13-b3-makefiles-omitted",
        ExeMapping::Omitted,
        |root, mf2| {
            fs::write(root.join("build/flags.mk"), "MAKEFLAGS += -n\n").unwrap();
            format!("{mf2}\nexport MAKEFILES := flags.mk\n")
        },
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b4_makefile2_rejects_tab_led_include_before_rule_explicit() {
    run_makefile2_tamper_case(
        "r13-b4-tab-include-explicit",
        ExeMapping::Explicit,
        |root, mf2| {
            fs::write(root.join("build/dry.mk"), "override MAKESILENT := -n\n").unwrap();
            format!("\tinclude dry.mk\n{mf2}")
        },
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b4_makefile2_rejects_tab_led_include_before_rule_omitted() {
    run_makefile2_tamper_case(
        "r13-b4-tab-include-omitted",
        ExeMapping::Omitted,
        |root, mf2| {
            fs::write(root.join("build/dry.mk"), "override MAKESILENT := -n\n").unwrap();
            format!("\tinclude dry.mk\n{mf2}")
        },
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b4_makefile2_rejects_tab_led_override_before_rule_explicit() {
    run_makefile2_tamper_case(
        "r13-b4-tab-override-explicit",
        ExeMapping::Explicit,
        |_, mf2| format!("\toverride MAKESILENT := -n\n{mf2}"),
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r13_b4_makefile2_rejects_tab_led_override_before_rule_omitted() {
    run_makefile2_tamper_case(
        "r13-b4-tab-override-omitted",
        ExeMapping::Omitted,
        |_, mf2| format!("\toverride MAKESILENT := -n\n{mf2}"),
    );
}
