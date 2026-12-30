//! Round 18 cache invalidation regression tests: resetting `ObjectDepProbeCache` across
//! `ctest --show-only=json-v1` symlink retargeting (B1) and independent `.ninja_deps` removal
//! detection without touching `CMakeCache.txt` (B6).

use std::fs;
use std::os::unix::fs::symlink;

use hookah_domain::verdict::{CheckStatus, Verdict};

use super::super::super::Tree;
use super::super::super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, assert_stale_freshness_error, configure_and_build,
    ensure_cmake_prereqs, run_strict_test_session, write_unit_hookah_toml,
};

fn unit_exe_path(root_str: &str, generator: GeneratorSpec) -> String {
    match generator.config() {
        Some(cfg) => format!("{root_str}/build/{cfg}/unit"),
        None => format!("{root_str}/build/unit"),
    }
}

fn run_show_only_symlink_retarget_case(
    label: &str,
    generator: GeneratorSpec,
    mapping: ExeMapping,
    scanner_only: bool,
) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let root_str = tree.0.to_string_lossy().replace('\\', "/");
    let unit_exe = unit_exe_path(&root_str, generator);
    let ran_marker = tree.0.join("ctest-ran.marker");
    let scanner = if scanner_only {
        "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n"
    } else {
        ""
    };
    fs::create_dir_all(tree.0.join("live/sub")).unwrap();
    fs::create_dir_all(tree.0.join("new/sub")).unwrap();
    tree.write("a.hpp", "#define ANSWER 0\n");
    tree.write("live/a.hpp", "#define ANSWER 0\n");
    let new_hdr = tree.write("new/a.hpp", "#define ANSWER 1\n");
    symlink("live/sub", tree.0.join("link")).unwrap();
    tree.write(
        "a.cpp",
        &format!(
            concat!(
                "#include <fstream>\n",
                "#include \"new/a.hpp\"\n",
                "#undef ANSWER\n",
                "#include \"link/../a.hpp\"\n",
                "int main() {{ std::ofstream(\"{}\") << 1; return ANSWER; }}\n",
            ),
            ran_marker.display()
        ),
    );
    tree.write("b.cpp", "int unused_fn() { return 0; }\n");
    tree.write(
        "cases.cmake",
        &format!(
            concat!(
                "if(EXISTS \"{root}/go\")\n",
                "  file(REMOVE \"{root}/go\")\n",
                "  file(REMOVE \"{root}/link\")\n",
                "  file(CREATE_LINK \"new/sub\" \"{root}/link\" SYMBOLIC)\n",
                "endif()\n",
            ),
            root = root_str
        ),
    );
    tree.write(
        "CMakeLists.txt",
        &format!(
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "{scanner}project(r18_b1 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp b.cpp)\n",
                "set_property(DIRECTORY APPEND PROPERTY TEST_INCLUDE_FILES \"{root}/cases.cmake\")\n",
                "add_test(NAME One COMMAND \"{exe}\")\n",
            ),
            scanner = scanner,
            root = root_str,
            exe = unit_exe,
        ),
    );
    configure_and_build(&tree.0, generator, false);
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_unit_hookah_toml(&tree.0, generator, mapping, &["new/a.hpp"]);
    tree.write("go", "trigger\n");

    let run = run_strict_test_session(&tree, vec![new_hdr], true);

    assert_stale_freshness_error(&run, label);
    assert!(
        !ran_marker.exists(),
        "{label}: stale executable must never run after symlink retarget during --show-only"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b1_show_only_symlink_retarget_ninja_explicit() {
    run_show_only_symlink_retarget_case(
        "r18-b1-ninja-exp",
        GeneratorSpec::Ninja,
        ExeMapping::Explicit,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b1_show_only_symlink_retarget_ninja_omitted() {
    run_show_only_symlink_retarget_case(
        "r18-b1-ninja-om",
        GeneratorSpec::Ninja,
        ExeMapping::Omitted,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b1_show_only_symlink_retarget_multiconfig_explicit() {
    run_show_only_symlink_retarget_case(
        "r18-b1-mc-exp",
        GeneratorSpec::NinjaMultiConfigDebug,
        ExeMapping::Explicit,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b1_show_only_symlink_retarget_multiconfig_omitted() {
    run_show_only_symlink_retarget_case(
        "r18-b1-mc-om",
        GeneratorSpec::NinjaMultiConfigDebug,
        ExeMapping::Omitted,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b1_show_only_symlink_retarget_scanner_make_explicit() {
    run_show_only_symlink_retarget_case(
        "r18-b1-scan-exp",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Explicit,
        true,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b1_show_only_symlink_retarget_scanner_make_omitted() {
    run_show_only_symlink_retarget_case(
        "r18-b1-scan-om",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Omitted,
        true,
    );
}

fn run_show_only_remove_ninja_deps_case(label: &str, generator: GeneratorSpec) {
    ensure_cmake_prereqs(label, true);
    let tree = Tree::new(label);
    let root_str = tree.0.to_string_lossy().replace('\\', "/");
    let unit_exe = unit_exe_path(&root_str, generator);
    let ran_marker = tree.0.join("ctest-ran.marker");
    let live_hdr = tree.write("live/a.hpp", "const int answer = 0;\n");
    tree.write(
        "a.cpp",
        &format!(
            "#include <fstream>\n#include \"live/a.hpp\"\nint main() {{ std::ofstream(\"{}\") << 1; return answer; }}\n",
            ran_marker.display()
        ),
    );
    tree.write("b.cpp", "int unused_fn() { return 0; }\n");
    tree.write(
        "cases.cmake",
        &format!(
            concat!(
                "if(EXISTS \"{root}/go\")\n",
                "  file(REMOVE \"{root}/go\")\n",
                "  file(REMOVE \"{root}/build/.ninja_deps\")\n",
                "endif()\n",
            ),
            root = root_str
        ),
    );
    tree.write(
        "CMakeLists.txt",
        &format!(
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "project(r18_b6 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp b.cpp)\n",
                "set_property(DIRECTORY APPEND PROPERTY TEST_INCLUDE_FILES \"{root}/cases.cmake\")\n",
                "add_test(NAME One COMMAND \"{exe}\")\n",
            ),
            root = root_str,
            exe = unit_exe,
        ),
    );
    configure_and_build(&tree.0, generator, false);
    write_unit_hookah_toml(&tree.0, generator, ExeMapping::Omitted, &["live/a.hpp"]);
    tree.write("go", "trigger\n");

    let run = run_strict_test_session(&tree, vec![live_hdr], true);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "{label}: removing only .ninja_deps during --show-only must reject before CTest: {run:?}"
    );
    assert!(
        run.checks.iter().any(|c| {
            c.status == CheckStatus::Error
                && c.reason
                    .as_deref()
                    .is_some_and(|r| r.contains("Ninja dependency record") && r.contains("missing"))
        }),
        "{label}: expected missing Ninja dependency record error, got: {:?}",
        run.checks
    );
    assert!(
        !ran_marker.exists(),
        "{label}: CTest must never execute when .ninja_deps was removed"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b6_show_only_remove_ninja_deps_ninja() {
    run_show_only_remove_ninja_deps_case("r18-b6-ninja", GeneratorSpec::Ninja);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b6_show_only_remove_ninja_deps_multiconfig() {
    run_show_only_remove_ninja_deps_case("r18-b6-mc", GeneratorSpec::NinjaMultiConfigDebug);
}
