//! Round 17 CMake regression tests: Ninja cache fingerprinting across `ctest --show-only`
//! regeneration (B1), dual-include symlink retargeting (B2), GNU Make inline-recipe `.IGNORE`
//! rejection with absent pre-link marker (B3), and distinct-input shared static library
//! cross-target relinking (B5).

#![cfg(unix)]

mod r18_cache;
pub(super) mod r18_make;
mod r18_probes;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use hookah_domain::verdict::{CheckStatus, Verdict};

use super::super::Tree;
use super::super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, assert_ctest_one_failure, configure_and_build, ensure_cmake_prereqs,
    run_checked_cmake, run_strict_test_session, write_unit_hookah_toml,
};
use super::r16::{build_targets_for_gen, swap_live_with_sibling};
use super::run_stale_case;

fn find_on_path(bin: &str) -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|dir| dir.join(bin))
                .find(|cand| cand.is_file())
        })
        .unwrap()
}

fn run_show_only_regen_cache_case(label: &str, generator: GeneratorSpec) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let cmake_bin = find_on_path("cmake");
    let root_str = tree.0.to_string_lossy().replace('\\', "/");
    let unit_exe = match generator.config() {
        Some(cfg) => format!("{root_str}/build/{cfg}/unit"),
        None => format!("{root_str}/build/unit"),
    };
    let ran_marker = tree.0.join("ctest-ran.marker");
    tree.write("live/a.hpp", "const int answer = 0;\n");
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
                "  execute_process(COMMAND \"{cmake}\" -S \"{root}\" -B \"{root}/build\" -DRENAMED=ON OUTPUT_QUIET)\n",
                "endif()\n",
            ),
            root = root_str,
            cmake = cmake_bin.display(),
        ),
    );
    tree.write(
        "CMakeLists.txt",
        &format!(
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "project(r17_b1 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp b.cpp)\n",
                "if(RENAMED)\n",
                "  set_target_properties(unit PROPERTIES OUTPUT_NAME replacement)\n",
                "endif()\n",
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

    let run = run_strict_test_session(&tree, vec![tree.0.join("live/a.hpp")], true);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "{label}: regenerated Ninja graph during ctest --show-only must reject on first check: {run:?}"
    );
    assert!(
        run.checks.iter().any(|c| {
            c.status == CheckStatus::Error
                && c.reason
                    .as_deref()
                    .is_some_and(|r| r.contains("replacement") && r.contains("mapped executable"))
        }),
        "{label}: expected target ownership mismatch error mentioning replacement, got: {:?}",
        run.checks
    );
    assert!(
        !ran_marker.exists(),
        "{label}: stale unit binary must never execute after graph regeneration"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b1_ninja_cache_invalidates_on_show_only_regen_omitted() {
    run_show_only_regen_cache_case("r17-b1-ninja-om", GeneratorSpec::Ninja);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b1_multiconfig_cache_invalidates_on_show_only_regen_omitted() {
    run_show_only_regen_cache_case("r17-b1-mc-om", GeneratorSpec::NinjaMultiConfigDebug);
}

fn run_dual_include_symlink_retarget_case(
    label: &str,
    generator: GeneratorSpec,
    mapping: ExeMapping,
    scanner_only: bool,
) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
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
        "#include \"new/a.hpp\"\n#undef ANSWER\n#include \"link/../a.hpp\"\nint main() { return ANSWER; }\n",
    );
    tree.write("b.cpp", "int unused_fn() { return 0; }\n");
    tree.write(
        "CMakeLists.txt",
        &format!(
            "cmake_minimum_required(VERSION 3.20)\n{scanner}project(r17_b2 CXX)\nenable_testing()\nadd_executable(unit a.cpp b.cpp)\nadd_test(NAME One COMMAND unit)\n"
        ),
    );
    configure_and_build(&tree.0, generator, false);
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::remove_file(tree.0.join("link")).unwrap();
    symlink("new/sub", tree.0.join("link")).unwrap();
    write_unit_hookah_toml(&tree.0, generator, mapping, &["new/a.hpp"]);

    run_stale_case(label, tree, new_hdr);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b2_dual_include_symlink_retarget_ninja_omitted() {
    run_dual_include_symlink_retarget_case(
        "r17-b2-ninja-om",
        GeneratorSpec::Ninja,
        ExeMapping::Omitted,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b2_dual_include_symlink_retarget_ninja_explicit() {
    run_dual_include_symlink_retarget_case(
        "r17-b2-ninja-exp",
        GeneratorSpec::Ninja,
        ExeMapping::Explicit,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b2_dual_include_symlink_retarget_multiconfig_omitted() {
    run_dual_include_symlink_retarget_case(
        "r17-b2-mc-om",
        GeneratorSpec::NinjaMultiConfigDebug,
        ExeMapping::Omitted,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b2_dual_include_symlink_retarget_multiconfig_explicit() {
    run_dual_include_symlink_retarget_case(
        "r17-b2-mc-exp",
        GeneratorSpec::NinjaMultiConfigDebug,
        ExeMapping::Explicit,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b2_dual_include_symlink_retarget_scanner_make_omitted() {
    run_dual_include_symlink_retarget_case(
        "r17-b2-scan-om",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Omitted,
        true,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b2_dual_include_symlink_retarget_scanner_make_explicit() {
    run_dual_include_symlink_retarget_case(
        "r17-b2-scan-exp",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Explicit,
        true,
    );
}

fn run_inline_recipe_ignore_case(
    label: &str,
    mapping: ExeMapping,
    rule_suffix: &str,
    inline_recipe: &str,
) {
    ensure_cmake_prereqs(label, false);
    let tree = Tree::new(label);
    let a_src = tree.write("a.cpp", "int main() { return 1; }\n");
    tree.write("old.cpp", "int main() { return 0; }\n");
    tree.write(
        "CMakeLists.txt",
        concat!(
            "cmake_minimum_required(VERSION 3.20)\n",
            "project(r17_b3 CXX)\n",
            "enable_testing()\n",
            "add_executable(unit old.cpp)\n",
            "add_test(NAME One COMMAND unit)\n",
        ),
    );
    configure_and_build(&tree.0, GeneratorSpec::UnixMakefiles, false);
    tree.write(
        "CMakeLists.txt",
        concat!(
            "cmake_minimum_required(VERSION 3.20)\n",
            "project(r17_b3 CXX)\n",
            "enable_testing()\n",
            "add_executable(unit a.cpp)\n",
            "add_custom_command(TARGET unit PRE_LINK\n",
            "  COMMAND \"${CMAKE_COMMAND}\" -E touch \"${CMAKE_BINARY_DIR}/attempt\"\n",
            "  COMMAND \"${CMAKE_COMMAND}\" -E false)\n",
            "add_test(NAME One COMMAND unit)\n",
        ),
    );
    run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
    let mf2_path = tree.0.join("build/CMakeFiles/Makefile2");
    let orig = fs::read_to_string(&mf2_path).unwrap();
    let tampered =
        format!("{orig}\nunused .IGNORE: CMakeFiles/unit.dir/{rule_suffix} {inline_recipe}\n");
    fs::write(&mf2_path, tampered).unwrap();
    let attempt = tree.0.join("build/attempt");
    let _ = fs::remove_file(&attempt);
    write_unit_hookah_toml(&tree.0, GeneratorSpec::UnixMakefiles, mapping, &["a.cpp"]);

    let run = run_strict_test_session(&tree, vec![a_src], true);

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "{label}: inline-recipe .IGNORE rule must fail closed: {run:?}"
    );
    assert!(
        run.checks.iter().any(|c| {
            c.status == CheckStatus::Error
                && c.reason
                    .as_deref()
                    .is_some_and(|r| r.contains("does not dispatch"))
        }),
        "{label}: expected Makefile2 dispatch error, got: {:?}",
        run.checks
    );
    assert!(
        !attempt.exists(),
        "{label}: pre-link attempt marker must not be created when Makefile2 is rejected"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_assign_all_explicit() {
    run_inline_recipe_ignore_case(
        "r17-b3-assign-all-exp",
        ExeMapping::Explicit,
        "all",
        "; flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_assign_all_omitted() {
    run_inline_recipe_ignore_case(
        "r17-b3-assign-all-om",
        ExeMapping::Omitted,
        "all",
        "; flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_echo_all_explicit() {
    run_inline_recipe_ignore_case(
        "r17-b3-echo-all-exp",
        ExeMapping::Explicit,
        "all",
        "; echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_echo_all_omitted() {
    run_inline_recipe_ignore_case(
        "r17-b3-echo-all-om",
        ExeMapping::Omitted,
        "all",
        "; echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_comment_all_explicit() {
    run_inline_recipe_ignore_case(
        "r17-b3-comment-all-exp",
        ExeMapping::Explicit,
        "all",
        "; @echo flag=on # trailing",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_comment_all_omitted() {
    run_inline_recipe_ignore_case(
        "r17-b3-comment-all-om",
        ExeMapping::Omitted,
        "all",
        "; @echo flag=on # trailing",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_assign_rule_explicit() {
    run_inline_recipe_ignore_case(
        "r17-b3-assign-rule-exp",
        ExeMapping::Explicit,
        "rule",
        "; flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_assign_rule_omitted() {
    run_inline_recipe_ignore_case(
        "r17-b3-assign-rule-om",
        ExeMapping::Omitted,
        "rule",
        "; flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_echo_rule_explicit() {
    run_inline_recipe_ignore_case(
        "r17-b3-echo-rule-exp",
        ExeMapping::Explicit,
        "rule",
        "; echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_echo_rule_omitted() {
    run_inline_recipe_ignore_case(
        "r17-b3-echo-rule-om",
        ExeMapping::Omitted,
        "rule",
        "; echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_comment_rule_explicit() {
    run_inline_recipe_ignore_case(
        "r17-b3-comment-rule-exp",
        ExeMapping::Explicit,
        "rule",
        "; @echo flag=on # trailing",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b3_inline_recipe_comment_rule_omitted() {
    run_inline_recipe_ignore_case(
        "r17-b3-comment-rule-om",
        ExeMapping::Omitted,
        "rule",
        "; @echo flag=on # trailing",
    );
}

fn run_distinct_input_shared_static_lib_case(
    label: &str,
    generator: GeneratorSpec,
    scanner_only: bool,
) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let scanner = if scanner_only {
        "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n"
    } else {
        ""
    };
    tree.write("live/a.hpp", "const int answer = 0;\n");
    tree.write("new/a.hpp", "const int answer = 1;\n");
    tree.write(
        "a.cpp",
        "#include \"live/a.hpp\"\nint get() { return answer; }\n",
    );
    tree.write(
        "second.cpp",
        "int get();\nint main() { get(); return 0; }\n",
    );
    let unit_src = tree.write("unit.cpp", "int get();\nint main() { return get(); }\n");
    tree.write(
        "CMakeLists.txt",
        &format!(
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "{scanner}project(r17_b5 CXX)\n",
                "enable_testing()\n",
                "add_library(sharedlib STATIC a.cpp)\n",
                "add_executable(second second.cpp)\n",
                "target_link_libraries(second PRIVATE sharedlib)\n",
                "add_executable(unit unit.cpp)\n",
                "target_link_libraries(unit PRIVATE sharedlib)\n",
                "add_test(NAME Two COMMAND second)\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
            scanner = scanner
        ),
    );
    build_targets_for_gen(&tree.0, generator, &["second", "unit"]);
    let unit_bin = match generator.config() {
        Some(cfg) => tree.0.join(format!("build/{cfg}/unit")),
        None => tree.0.join("build/unit"),
    };
    let before_unit = fs::metadata(&unit_bin).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    swap_live_with_sibling(&tree);
    let cfg = generator
        .config()
        .map_or_else(String::new, |c| format!("configuration = \"{c}\"\n"));
    tree.write(
        ".hookah.toml",
        &format!(
            concat!(
                "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n{cfg}",
                "[[cpp.test]]\nsources = [\"live/a.hpp\"]\ntarget = \"second\"\nnames = [\"Two\"]\n",
                "[[cpp.test]]\nsources = [\"unit.cpp\"]\ntarget = \"unit\"\nnames = [\"One\"]\n",
            ),
            cfg = cfg
        ),
    );

    let run = run_strict_test_session(&tree, vec![tree.0.join("live/a.hpp"), unit_src], true);
    let after_unit = fs::metadata(&unit_bin).unwrap().modified().unwrap();

    assert_ne!(
        before_unit, after_unit,
        "{label}: shared static library consumer unit must be relinked"
    );
    assert_ctest_one_failure(&run, label);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b5_distinct_input_shared_static_lib_relinks_unit_ninja() {
    run_distinct_input_shared_static_lib_case("r17-b5-ninja", GeneratorSpec::Ninja, false);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b5_distinct_input_shared_static_lib_relinks_unit_multiconfig() {
    run_distinct_input_shared_static_lib_case(
        "r17-b5-mc",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b5_distinct_input_shared_static_lib_relinks_unit_default_make() {
    run_distinct_input_shared_static_lib_case("r17-b5-make", GeneratorSpec::UnixMakefiles, false);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r17_b5_distinct_input_shared_static_lib_relinks_unit_scanner_make() {
    run_distinct_input_shared_static_lib_case("r17-b5-scan", GeneratorSpec::UnixMakefiles, true);
}
