//! Round 15 CMake freshness (directory swap followed by sibling write, 17-link symlink chain
//! retargeting) and GNU Make multi-target special-target rejection regression tests.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use hookah_domain::verdict::{CheckStatus, Verdict};

use super::super::Tree;
use super::super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, assert_ctest_one_failure, assert_stale_freshness_error,
    configure_and_build, ensure_cmake_prereqs, run_makefile2_tamper_case, run_strict_test_session,
    write_unit_hookah_toml,
};

fn setup_dir_swap_with_sibling_fixture(
    label: &str,
    generator: GeneratorSpec,
    scanner_only: bool,
    mapping: ExeMapping,
    new_header_content: &str,
) -> (Tree, PathBuf) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let scanner_line = if scanner_only {
        "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n"
    } else {
        ""
    };
    tree.write("new/a.hpp", new_header_content);
    tree.write("live/a.hpp", "const int answer = 0;\n");
    tree.write(
        "a.cpp",
        "#include \"live/a.hpp\"\nint main() { return answer; }\n",
    );
    tree.write("b.cpp", "int unused_fn() { return 0; }\n");
    tree.write(
        "CMakeLists.txt",
        &format!(
            "cmake_minimum_required(VERSION 3.20)\n{scanner_line}project(r15_b1 CXX)\nenable_testing()\nadd_executable(unit a.cpp b.cpp)\nadd_test(NAME One COMMAND unit)\n"
        ),
    );
    std::thread::sleep(std::time::Duration::from_millis(50));
    configure_and_build(&tree.0, generator, false);
    std::thread::sleep(std::time::Duration::from_millis(50));

    fs::rename(tree.0.join("live"), tree.0.join("old")).unwrap();
    fs::rename(tree.0.join("new"), tree.0.join("live")).unwrap();
    tree.write("live/sibling.txt", "masks ctime > mtime\n");
    let selected_abs = tree.0.join("live/a.hpp");
    write_unit_hookah_toml(&tree.0, generator, mapping, &["live/a.hpp"]);
    (tree, selected_abs)
}

fn run_dir_swap_with_sibling_case(
    label: &str,
    generator: GeneratorSpec,
    scanner_only: bool,
    mapping: ExeMapping,
) {
    let (tree, selected_abs) = setup_dir_swap_with_sibling_fixture(
        label,
        generator,
        scanner_only,
        mapping,
        "const int answer = 1;\n",
    );

    let run = run_strict_test_session(&tree, vec![selected_abs], true);

    assert_ctest_one_failure(&run, label);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b1_dir_swap_sibling_ninja_explicit_fails_ctest() {
    run_dir_swap_with_sibling_case(
        "r15-b1-ninja-exp",
        GeneratorSpec::Ninja,
        false,
        ExeMapping::Explicit,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b1_dir_swap_sibling_ninja_omitted_fails_ctest() {
    run_dir_swap_with_sibling_case(
        "r15-b1-ninja-om",
        GeneratorSpec::Ninja,
        false,
        ExeMapping::Omitted,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b1_dir_swap_sibling_multiconfig_explicit_fails_ctest() {
    run_dir_swap_with_sibling_case(
        "r15-b1-mc-exp",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
        ExeMapping::Explicit,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b1_dir_swap_sibling_multiconfig_omitted_fails_ctest() {
    run_dir_swap_with_sibling_case(
        "r15-b1-mc-om",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
        ExeMapping::Omitted,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b1_dir_swap_sibling_default_make_explicit_fails_ctest() {
    run_dir_swap_with_sibling_case(
        "r15-b1-make-exp",
        GeneratorSpec::UnixMakefiles,
        false,
        ExeMapping::Explicit,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b1_dir_swap_sibling_default_make_omitted_fails_ctest() {
    run_dir_swap_with_sibling_case(
        "r15-b1-make-om",
        GeneratorSpec::UnixMakefiles,
        false,
        ExeMapping::Omitted,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b1_dir_swap_sibling_scanner_make_explicit_fails_ctest() {
    run_dir_swap_with_sibling_case(
        "r15-b1-scan-exp",
        GeneratorSpec::UnixMakefiles,
        true,
        ExeMapping::Explicit,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b1_dir_swap_sibling_scanner_make_omitted_fails_ctest() {
    run_dir_swap_with_sibling_case(
        "r15-b1-scan-om",
        GeneratorSpec::UnixMakefiles,
        true,
        ExeMapping::Omitted,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b1_dir_swap_sibling_broken_header_fails_closed_on_rebuild() {
    let (tree, selected_abs) = setup_dir_swap_with_sibling_fixture(
        "r15-b1-broken-rebuild",
        GeneratorSpec::Ninja,
        false,
        ExeMapping::Omitted,
        "#error BROKEN_SWAP_HEADER\n",
    );

    let run = run_strict_test_session(&tree, vec![selected_abs], true);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "R15-B1 broken targeted rebuild must fail closed: {run:?}"
    );
    assert!(
        run.checks.iter().any(|c| c.status == CheckStatus::Error
            && c.reason
                .as_deref()
                .is_some_and(|r| r.contains("targeted rebuild"))),
        "R15-B1 expected targeted rebuild error, got: {:?}",
        run.checks
    );
}

fn setup_17_link_chain_fixture(
    label: &str,
    generator: GeneratorSpec,
    scanner_only: bool,
    retarget_last: bool,
) -> (Tree, PathBuf) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let scanner_line = if scanner_only {
        "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n"
    } else {
        ""
    };
    tree.write("orig/a.hpp", "const int answer = 0;\n");
    tree.write("new/a.hpp", "const int answer = 1;\n");
    symlink("l1", tree.0.join("live")).unwrap();
    for i in 1..16 {
        symlink(format!("l{}", i + 1), tree.0.join(format!("l{i}"))).unwrap();
    }
    symlink("orig", tree.0.join("l16")).unwrap();
    tree.write(
        "a.cpp",
        "#include \"live/a.hpp\"\nint main() { return answer; }\n",
    );
    tree.write("b.cpp", "int unused_fn() { return 0; }\n");
    tree.write(
        "CMakeLists.txt",
        &format!(
            "cmake_minimum_required(VERSION 3.20)\n{scanner_line}project(r15_b2 CXX)\nenable_testing()\nadd_executable(unit a.cpp b.cpp)\nadd_test(NAME One COMMAND unit)\n"
        ),
    );
    std::thread::sleep(std::time::Duration::from_millis(50));
    configure_and_build(&tree.0, generator, false);
    std::thread::sleep(std::time::Duration::from_millis(50));

    let selected_rel = if retarget_last {
        fs::remove_file(tree.0.join("l16")).unwrap();
        symlink("new", tree.0.join("l16")).unwrap();
        "new/a.hpp"
    } else {
        "orig/a.hpp"
    };
    let selected_abs = tree.0.join(selected_rel);
    write_unit_hookah_toml(&tree.0, generator, ExeMapping::Omitted, &[selected_rel]);
    (tree, selected_abs)
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b2_clean_17_link_chain_ninja_passes() {
    let (tree, selected_abs) =
        setup_17_link_chain_fixture("r15-b2-clean-17", GeneratorSpec::Ninja, false, false);

    let run = run_strict_test_session(&tree, vec![selected_abs], true);

    assert_eq!(
        run.outcome.verdict,
        Verdict::Pass,
        "R15-B2 clean 17-link symlink chain must pass: {run:?}"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b2_retarget_17th_link_ninja_rejects_stale() {
    let (tree, selected_abs) =
        setup_17_link_chain_fixture("r15-b2-retarget-ninja", GeneratorSpec::Ninja, false, true);

    let run = run_strict_test_session(&tree, vec![selected_abs], true);

    assert_stale_freshness_error(&run, "r15-b2-retarget-ninja");
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b2_retarget_17th_link_multiconfig_rejects_stale() {
    let (tree, selected_abs) = setup_17_link_chain_fixture(
        "r15-b2-retarget-mc",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
        true,
    );

    let run = run_strict_test_session(&tree, vec![selected_abs], true);

    assert_stale_freshness_error(&run, "r15-b2-retarget-mc");
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b2_retarget_17th_link_default_make_rejects_stale() {
    let (tree, selected_abs) = setup_17_link_chain_fixture(
        "r15-b2-retarget-make",
        GeneratorSpec::UnixMakefiles,
        false,
        true,
    );

    let run = run_strict_test_session(&tree, vec![selected_abs], true);

    assert_stale_freshness_error(&run, "r15-b2-retarget-make");
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b2_retarget_17th_link_scanner_make_rejects_stale() {
    let (tree, selected_abs) = setup_17_link_chain_fixture(
        "r15-b2-retarget-scan-make",
        GeneratorSpec::UnixMakefiles,
        true,
        true,
    );

    let run = run_strict_test_session(&tree, vec![selected_abs], true);

    assert_stale_freshness_error(&run, "r15-b2-retarget-scan-make");
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b3_makefile2_rejects_multitarget_ignore_all_explicit() {
    run_makefile2_tamper_case(
        "r15-b3-ignore-all-explicit",
        ExeMapping::Explicit,
        |_, mf2| format!("{mf2}\nunused .IGNORE: CMakeFiles/unit.dir/all\n"),
        true,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b3_makefile2_rejects_multitarget_ignore_all_omitted() {
    run_makefile2_tamper_case(
        "r15-b3-ignore-all-omitted",
        ExeMapping::Omitted,
        |_, mf2| format!("{mf2}\nunused .IGNORE: CMakeFiles/unit.dir/all\n"),
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b3_makefile2_rejects_multitarget_ignore_rule_explicit() {
    run_makefile2_tamper_case(
        "r15-b3-ignore-rule-explicit",
        ExeMapping::Explicit,
        |_, mf2| format!("{mf2}\nunused .IGNORE: CMakeFiles/unit.dir/rule\n"),
        true,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r15_b3_makefile2_rejects_multitarget_ignore_rule_omitted() {
    run_makefile2_tamper_case(
        "r15-b3-ignore-rule-omitted",
        ExeMapping::Omitted,
        |_, mf2| format!("{mf2}\nunused .IGNORE: CMakeFiles/unit.dir/rule\n"),
        false,
    );
}
