//! Round 19 Unix Makefiles regression tests: ineffective or overridden `-MF` flags (B2), mixed
//! special/ordinary target lists in `CMakeFiles/Makefile2` (B3), and deterministic sub-second
//! `flags.make` freshness verification without deleting user build artifacts (B4).

use std::fs::{self, File, FileTimes};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use hookah_domain::verdict::{CheckStatus, Verdict};

use super::super::super::Tree;
use super::super::super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, ensure_cmake_prereqs, run_checked_cmake, run_strict_test_session,
    write_unit_hookah_toml,
};
use super::super::r17::r18_make::{
    run_b3_rejected_override_case, run_make_switch_to_scanner_with_leftover_dot_d_case,
};

fn set_mtime_ms(path: &Path, base_secs: u64, millis: u64) {
    let time = UNIX_EPOCH + Duration::from_secs(base_secs) + Duration::from_millis(millis);
    let file = File::options().write(true).open(path).unwrap();
    file.set_times(FileTimes::new().set_modified(time)).unwrap();
}

fn run_r19_b4_subsecond_flags_make_case(label: &str, mapping: ExeMapping) {
    ensure_cmake_prereqs(label, false);
    let tree = Tree::new(label);
    let ran_marker = tree.0.join("ctest-ran.marker");
    let a_src = tree.write(
        "a.cpp",
        &format!(
            "#include <fstream>\nint main() {{ std::ofstream(\"{}\") << 1; return ANSWER; }}\n",
            ran_marker.display()
        ),
    );
    tree.write(
        "CMakeLists.txt",
        concat!(
            "cmake_minimum_required(VERSION 3.20)\n",
            "project(r19_b4 CXX)\n",
            "enable_testing()\n",
            "add_executable(unit a.cpp)\n",
            "target_compile_definitions(unit PRIVATE ANSWER=${ANS})\n",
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
    let obj_path = tree.0.join("build/CMakeFiles/unit.dir/a.cpp.o");
    let flags_path = tree.0.join("build/CMakeFiles/unit.dir/flags.make");
    let exe_path = tree.0.join("build/unit");
    let base_secs = fs::metadata(&flags_path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 1;
    set_mtime_ms(&obj_path, base_secs, 100);
    set_mtime_ms(&exe_path, base_secs, 150);
    set_mtime_ms(&flags_path, base_secs, 300);
    write_unit_hookah_toml(&tree.0, GeneratorSpec::UnixMakefiles, mapping, &["a.cpp"]);

    let run = run_strict_test_session(&tree, vec![a_src], true);
    let ran_exists = ran_marker.exists();
    let obj_preserved = obj_path.is_file();
    let has_prereq_error = run.checks.iter().any(|c| {
        c.status == CheckStatus::Error
            && c.reason.as_deref().is_some_and(|r| {
                r.contains("predates build prerequisite") && r.contains("flags.make")
            })
    });

    assert!(
        matches!(run.outcome.verdict, Verdict::Fail(_)),
        "{label}: object predating flags.make in same second must fail closed: {run:?}"
    );
    assert!(
        has_prereq_error,
        "{label}: expected build prerequisite staleness error, got: {:?}",
        run.checks
    );
    assert!(
        !ran_exists,
        "{label}: stale executable must never run when flags.make is newer than object"
    );
    assert!(
        obj_preserved,
        "{label}: Hookah must never delete user build artifact {}",
        obj_path.display()
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b2_mf_without_md_explicit() {
    run_make_switch_to_scanner_with_leftover_dot_d_case(
        "r19-b2-nomd-exp",
        ExeMapping::Explicit,
        Some("-MF CMakeFiles/unit.dir/a.cpp.o.d"),
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b2_mf_without_md_omitted() {
    run_make_switch_to_scanner_with_leftover_dot_d_case(
        "r19-b2-nomd-om",
        ExeMapping::Omitted,
        Some("-MF CMakeFiles/unit.dir/a.cpp.o.d"),
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b2_mf_overridden_with_md_explicit() {
    run_make_switch_to_scanner_with_leftover_dot_d_case(
        "r19-b2-md-ovr-exp",
        ExeMapping::Explicit,
        Some("-MF CMakeFiles/unit.dir/a.cpp.o.d -MD -MFother.d"),
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b2_mf_overridden_with_md_omitted() {
    run_make_switch_to_scanner_with_leftover_dot_d_case(
        "r19-b2-md-ovr-om",
        ExeMapping::Omitted,
        Some("-MF CMakeFiles/unit.dir/a.cpp.o.d -MD -MFother.d"),
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b2_mf_overridden_with_mmd_explicit() {
    run_make_switch_to_scanner_with_leftover_dot_d_case(
        "r19-b2-mmd-ovr-exp",
        ExeMapping::Explicit,
        Some("-MF CMakeFiles/unit.dir/a.cpp.o.d -MMD -MFother.d"),
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b2_mf_overridden_with_mmd_omitted() {
    run_make_switch_to_scanner_with_leftover_dot_d_case(
        "r19-b2-mmd-ovr-om",
        ExeMapping::Omitted,
        Some("-MF CMakeFiles/unit.dir/a.cpp.o.d -MMD -MFother.d"),
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b3_mixed_phony_all_inline_explicit() {
    run_b3_rejected_override_case(
        "r19-b3-ph-all-exp",
        ExeMapping::Explicit,
        ".PHONY CMakeFiles/unit.dir/all: ; @echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b3_mixed_phony_all_inline_omitted() {
    run_b3_rejected_override_case(
        "r19-b3-ph-all-om",
        ExeMapping::Omitted,
        ".PHONY CMakeFiles/unit.dir/all: ; @echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b3_mixed_phony_rule_inline_explicit() {
    run_b3_rejected_override_case(
        "r19-b3-ph-rule-exp",
        ExeMapping::Explicit,
        ".PHONY CMakeFiles/unit.dir/rule: ; @echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b3_mixed_silent_all_inline_omitted() {
    run_b3_rejected_override_case(
        "r19-b3-sil-all-om",
        ExeMapping::Omitted,
        ".SILENT CMakeFiles/unit.dir/all: ; @echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b3_mixed_all_phony_tab_recipe_explicit() {
    run_b3_rejected_override_case(
        "r19-b3-tab-all-exp",
        ExeMapping::Explicit,
        "CMakeFiles/unit.dir/all .PHONY:\n\t@echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b3_mixed_all_phony_tab_recipe_omitted() {
    run_b3_rejected_override_case(
        "r19-b3-tab-all-om",
        ExeMapping::Omitted,
        "CMakeFiles/unit.dir/all .PHONY:\n\t@echo flag=on",
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b4_subsecond_flags_make_explicit() {
    run_r19_b4_subsecond_flags_make_case("r19-b4-exp", ExeMapping::Explicit);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b4_subsecond_flags_make_omitted() {
    run_r19_b4_subsecond_flags_make_case("r19-b4-om", ExeMapping::Omitted);
}
