//! Round 18 Unix Makefiles regression tests: ignoring stale leftover `.o.d` files after switching
//! a build tree to scanner-only Make (B2) and rejecting overridden recipes on single-colon rules
//! in `CMakeFiles/Makefile2` (B3).

use std::fs;
use std::os::unix::fs::symlink;

use hookah_domain::verdict::{CheckStatus, Verdict};

use super::super::super::Tree;
use super::super::super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, assert_ctest_one_failure, assert_stale_freshness_error,
    configure_and_build, ensure_cmake_prereqs, run_checked_cmake, run_strict_test_session,
    write_unit_hookah_toml,
};

fn setup_scanner_switch_initial_project(
    label: &str,
    force_clang: bool,
) -> (Tree, std::path::PathBuf) {
    ensure_cmake_prereqs(label, false);
    let tree = Tree::new(label);
    fs::create_dir_all(tree.0.join("live/sub")).unwrap();
    fs::create_dir_all(tree.0.join("new/sub")).unwrap();
    tree.write("a.hpp", "#define ANSWER 0\n");
    tree.write("live/a.hpp", "#define ANSWER 0\n");
    let new_hdr = tree.write("new/a.hpp", "#define ANSWER 1\n");
    symlink("live/sub", tree.0.join("link")).unwrap();
    tree.write(
        "a.cpp",
        "#include \"new/a.hpp\"\nint main() { return 0; }\n",
    );
    tree.write(
        "CMakeLists.txt",
        concat!(
            "cmake_minimum_required(VERSION 3.20)\n",
            "project(r18_b2 CXX)\n",
            "enable_testing()\n",
            "add_executable(unit a.cpp)\n",
            "add_test(NAME One COMMAND unit)\n",
        ),
    );
    if force_clang {
        let clangxx = super::super::super::compilation::require_llvm_bin("clang++");
        let cxx_flag = format!("-DCMAKE_CXX_COMPILER={}", clangxx.display());
        run_checked_cmake(
            &tree.0,
            &["-S", ".", "-B", "build", "-G", "Unix Makefiles", &cxx_flag],
        );
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
    } else {
        configure_and_build(&tree.0, GeneratorSpec::UnixMakefiles, false);
    }
    (tree, new_hdr)
}

pub(in super::super) fn run_make_switch_to_scanner_with_leftover_dot_d_case(
    label: &str,
    mapping: ExeMapping,
    extra_compile_opts: Option<&str>,
) {
    let force_clang = extra_compile_opts.is_some_and(|opts| {
        opts.contains("-MF") && !opts.contains("-MD") && !opts.contains("-MMD")
    });
    let (tree, new_hdr) = setup_scanner_switch_initial_project(label, force_clang);
    let ran_marker = tree.0.join("ctest-ran.marker");
    let opts_line = extra_compile_opts
        .map(|opts| format!("target_compile_options(unit PRIVATE {opts})\n"))
        .unwrap_or_default();
    tree.write(
        "CMakeLists.txt",
        &format!(
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n",
                "project(r18_b2 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp)\n",
                "{opts_line}",
                "add_test(NAME One COMMAND unit)\n",
            ),
            opts_line = opts_line
        ),
    );
    run_checked_cmake(&tree.0, &["-S", ".", "-B", "build", "-G", "Unix Makefiles"]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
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
    run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
    run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
    let stale_dot_d = tree.0.join("build/CMakeFiles/unit.dir/a.cpp.o.d");
    let dot_d_left_on_disk = stale_dot_d.is_file();
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::remove_file(tree.0.join("link")).unwrap();
    symlink("new/sub", tree.0.join("link")).unwrap();
    write_unit_hookah_toml(
        &tree.0,
        GeneratorSpec::UnixMakefiles,
        mapping,
        &["new/a.hpp"],
    );

    let run = run_strict_test_session(&tree, vec![new_hdr], true);
    let ran_exists = ran_marker.exists();

    assert!(
        dot_d_left_on_disk,
        "{label}: precondition failed, leftover a.cpp.o.d should remain on disk"
    );
    assert_stale_freshness_error(&run, label);
    assert!(
        !ran_exists,
        "{label}: stale executable must never execute when leftover .o.d coexists with scanner Make"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b2_leftover_dot_d_after_switch_to_scanner_make_explicit() {
    run_make_switch_to_scanner_with_leftover_dot_d_case("r18-b2-exp", ExeMapping::Explicit, None);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b2_leftover_dot_d_after_switch_to_scanner_make_omitted() {
    run_make_switch_to_scanner_with_leftover_dot_d_case("r18-b2-om", ExeMapping::Omitted, None);
}

fn setup_b3_makefile2_override_fixture(
    label: &str,
    mapping: ExeMapping,
    appended_snippet: &str,
) -> (Tree, std::path::PathBuf, std::path::PathBuf) {
    ensure_cmake_prereqs(label, false);
    let tree = Tree::new(label);
    let a_src = tree.write("a.cpp", "int main() { return ANSWER; }\n");
    tree.write(
        "CMakeLists.txt",
        concat!(
            "cmake_minimum_required(VERSION 3.20)\n",
            "project(r18_b3 CXX)\n",
            "enable_testing()\n",
            "add_executable(unit a.cpp)\n",
            "target_compile_definitions(unit PRIVATE ANSWER=${ANS})\n",
            "add_custom_command(TARGET unit PRE_LINK\n",
            "  COMMAND \"${CMAKE_COMMAND}\" -E touch \"${CMAKE_BINARY_DIR}/attempt\")\n",
            "add_test(NAME One COMMAND unit)\n",
        ),
    );
    run_checked_cmake(
        &tree.0,
        &["-S", ".", "-B", "build", "-G", "Unix Makefiles", "-DANS=0"],
    );
    run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
    run_checked_cmake(
        &tree.0,
        &["-S", ".", "-B", "build", "-G", "Unix Makefiles", "-DANS=1"],
    );
    let attempt = tree.0.join("build/attempt");
    fs::remove_file(&attempt).expect("pre-link marker must exist after initial build");
    let mf2_path = tree.0.join("build/CMakeFiles/Makefile2");
    let orig = fs::read_to_string(&mf2_path).unwrap();
    fs::write(&mf2_path, format!("{orig}\n{appended_snippet}\n")).unwrap();
    write_unit_hookah_toml(&tree.0, GeneratorSpec::UnixMakefiles, mapping, &["a.cpp"]);
    (tree, a_src, attempt)
}

pub(in super::super) fn run_b3_rejected_override_case(
    label: &str,
    mapping: ExeMapping,
    appended_snippet: &str,
) {
    let (tree, a_src, attempt) =
        setup_b3_makefile2_override_fixture(label, mapping, appended_snippet);

    let run = run_strict_test_session(&tree, vec![a_src], true);
    let attempt_exists = attempt.exists();

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "{label}: overridden Makefile2 recipe must fail closed before build: {run:?}"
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
        !attempt_exists,
        "{label}: pre-link attempt marker must remain absent when Makefile2 recipe is overridden"
    );
}

fn run_b3_benign_assignment_control(label: &str, appended_snippet: &str) {
    let (tree, a_src, attempt) =
        setup_b3_makefile2_override_fixture(label, ExeMapping::Explicit, appended_snippet);
    fs::remove_file(tree.0.join("build/CMakeFiles/unit.dir/a.cpp.o"))
        .expect("compiled object must exist before benign control rebuild");
    fs::remove_file(tree.0.join("build/unit"))
        .expect("built executable must exist before benign control rebuild");

    let run = run_strict_test_session(&tree, vec![a_src], true);
    let attempt_exists = attempt.exists();

    assert!(
        attempt_exists,
        "{label}: benign assignment must allow build and create pre-link marker"
    );
    assert_ctest_one_failure(&run, label);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_inline_recipe_override_all_explicit() {
    run_b3_rejected_override_case(
        "r18-b3-inl-all-exp",
        ExeMapping::Explicit,
        "CMakeFiles/unit.dir/all: ; @echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_inline_recipe_override_all_omitted() {
    run_b3_rejected_override_case(
        "r18-b3-inl-all-om",
        ExeMapping::Omitted,
        "CMakeFiles/unit.dir/all: ; @echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_inline_recipe_override_rule_explicit() {
    run_b3_rejected_override_case(
        "r18-b3-inl-rule-exp",
        ExeMapping::Explicit,
        "CMakeFiles/unit.dir/rule: ; @echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_inline_recipe_override_rule_omitted() {
    run_b3_rejected_override_case(
        "r18-b3-inl-rule-om",
        ExeMapping::Omitted,
        "CMakeFiles/unit.dir/rule: ; @echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_tab_recipe_override_all_explicit() {
    run_b3_rejected_override_case(
        "r18-b3-tab-all-exp",
        ExeMapping::Explicit,
        "CMakeFiles/unit.dir/all:\n\t@echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_tab_recipe_override_all_omitted() {
    run_b3_rejected_override_case(
        "r18-b3-tab-all-om",
        ExeMapping::Omitted,
        "CMakeFiles/unit.dir/all:\n\t@echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_tab_recipe_override_rule_explicit() {
    run_b3_rejected_override_case(
        "r18-b3-tab-rule-exp",
        ExeMapping::Explicit,
        "CMakeFiles/unit.dir/rule:\n\t@echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_tab_recipe_override_rule_omitted() {
    run_b3_rejected_override_case(
        "r18-b3-tab-rule-om",
        ExeMapping::Omitted,
        "CMakeFiles/unit.dir/rule:\n\t@echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_benign_global_assignment_control_passes() {
    run_b3_benign_assignment_control("r18-b3-ctrl-global", "A = alpha; flag=on");
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_b3_benign_target_assignment_control_passes() {
    run_b3_benign_assignment_control("r18-b3-ctrl-target", "unused: FLAG = alpha; flag=on");
}
