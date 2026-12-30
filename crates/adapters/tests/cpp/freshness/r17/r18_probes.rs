//! Round 18–19 direct-hit probe budget regression tests (M1): clean 32/33-object fresh targets,
//! 33-object same-basename direct-hit targets (proving direct-hit probes do not consume the 32
//! unmatched-object budget), and 1 direct-hit + 32/33 unrelated-object boundary checks on Ninja.

use hookah_domain::verdict::{CheckStatus, Verdict};

use super::super::super::Tree;
use super::super::super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, configure_and_build, ensure_cmake_prereqs, run_checked_cmake,
    run_strict_test_session, write_unit_hookah_toml,
};

fn build_multi_object_cmake(
    tree: &Tree,
    generator: GeneratorSpec,
    scanner_only: bool,
    sources: &[String],
) {
    let scanner = if scanner_only {
        "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n"
    } else {
        ""
    };
    tree.write(
        "CMakeLists.txt",
        &format!(
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "{scanner}project(r18_m1 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit {srcs})\n",
                "add_test(NAME One COMMAND unit)\n",
            ),
            scanner = scanner,
            srcs = sources.join(" "),
        ),
    );
    configure_and_build(&tree.0, generator, false);
}

fn run_clean_multi_object_target_case(
    label: &str,
    generator: GeneratorSpec,
    scanner_only: bool,
    tu_count: usize,
) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let live_hdr = tree.write("live/a.hpp", "#define ANSWER 0\n");
    let mut sources = Vec::with_capacity(tu_count);
    for i in 0..tu_count {
        let name = format!("tu_{i:02}.cpp");
        let body = if i == 0 {
            "#include \"live/a.hpp\"\nint main() { return ANSWER; }\n".to_owned()
        } else {
            format!("#include \"live/a.hpp\"\nint unused_fn_{i}() {{ return ANSWER; }}\n")
        };
        tree.write(&name, &body);
        sources.push(name);
    }
    build_multi_object_cmake(&tree, generator, scanner_only, &sources);
    write_unit_hookah_toml(&tree.0, generator, ExeMapping::Omitted, &["live/a.hpp"]);

    let run = run_strict_test_session(&tree, vec![live_hdr], true);

    assert_eq!(
        run.outcome.verdict,
        Verdict::Pass,
        "{label}: clean {tu_count}-object fresh target must pass without exhausting probe budget: {run:?}"
    );
}

fn run_same_basename_33_object_target_case(
    label: &str,
    generator: GeneratorSpec,
    scanner_only: bool,
) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let root_hdr = tree.write("a.hpp", "#define ANSWER 1\n");
    tree.write("x/a.hpp", "// shadow basename only\n");
    let mut sources = Vec::with_capacity(33);
    for i in 0..33 {
        let name = format!("tu_{i:02}.cpp");
        let header_lines =
            "#include \"a.hpp\"\n#undef ANSWER\n#include \"x/a.hpp\"\n#define ANSWER 0\n";
        let body = if i == 0 {
            format!("{header_lines}int main() {{ return ANSWER; }}\n")
        } else {
            format!("{header_lines}int unused_fn_{i}() {{ return ANSWER; }}\n")
        };
        tree.write(&name, &body);
        sources.push(name);
    }
    build_multi_object_cmake(&tree, generator, scanner_only, &sources);
    write_unit_hookah_toml(&tree.0, generator, ExeMapping::Omitted, &["a.hpp"]);

    let run = run_strict_test_session(&tree, vec![root_hdr], true);

    assert_eq!(
        run.outcome.verdict,
        Verdict::Pass,
        "{label}: 33-object same-basename direct-hit target must pass without exhausting unmatched probe budget: {run:?}"
    );
}

fn run_ninja_direct_plus_unrelated_boundary_case(
    label: &str,
    unrelated_count: usize,
    expect_pass: bool,
) {
    ensure_cmake_prereqs(label, true);
    let tree = Tree::new(label);
    let root_hdr = tree.write("a.hpp", "#define ANSWER 1\n");
    tree.write("x/a.hpp", "// shadow basename only\n");
    tree.write(
        "tu_00.cpp",
        "#include \"a.hpp\"\n#undef ANSWER\n#include \"x/a.hpp\"\n#define ANSWER 0\nint main() { return ANSWER; }\n",
    );
    let mut sources = Vec::with_capacity(unrelated_count + 1);
    sources.push("tu_00.cpp".to_owned());
    for i in 0..unrelated_count {
        let name = format!("u_{i:02}.cpp");
        tree.write(&name, &format!("int unrelated_fn_{i}() {{ return 0; }}\n"));
        sources.push(name);
    }
    build_multi_object_cmake(&tree, GeneratorSpec::Ninja, false, &sources);
    std::thread::sleep(std::time::Duration::from_millis(
        GeneratorSpec::Ninja.edit_delay_ms(),
    ));
    tree.write("a.hpp", "#define ANSWER 1\n// refreshed\n");
    run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
    write_unit_hookah_toml(
        &tree.0,
        GeneratorSpec::Ninja,
        ExeMapping::Omitted,
        &["a.hpp"],
    );

    let run = run_strict_test_session(&tree, vec![root_hdr], true);
    let hit_budget_err = run.checks.iter().any(|c| {
        c.status == CheckStatus::Error
            && c.reason
                .as_deref()
                .is_some_and(|r| r.contains("older object dependency probe budget (32) exhausted"))
    });

    assert_eq!(
        run.outcome.verdict == Verdict::Pass,
        expect_pass,
        "{label}: unexpected verdict for 1 direct-hit + {unrelated_count} unrelated objects: {run:?}"
    );
    assert_eq!(
        hit_budget_err, !expect_pass,
        "{label}: expected budget exhaustion={} for {unrelated_count} unrelated objects: {:?}",
        !expect_pass, run.checks
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_m1_clean_32_object_target_passes_ninja() {
    run_clean_multi_object_target_case("r18-m1-32-ninja", GeneratorSpec::Ninja, false, 32);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_m1_clean_33_object_target_passes_ninja() {
    run_clean_multi_object_target_case("r18-m1-33-ninja", GeneratorSpec::Ninja, false, 33);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_m1_clean_32_object_target_passes_multiconfig() {
    run_clean_multi_object_target_case(
        "r18-m1-32-mc",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
        32,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_m1_clean_33_object_target_passes_multiconfig() {
    run_clean_multi_object_target_case(
        "r18-m1-33-mc",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
        33,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_m1_clean_32_object_target_passes_scanner_make() {
    run_clean_multi_object_target_case("r18-m1-32-scan", GeneratorSpec::UnixMakefiles, true, 32);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_m1_clean_33_object_target_passes_scanner_make() {
    run_clean_multi_object_target_case("r18-m1-33-scan", GeneratorSpec::UnixMakefiles, true, 33);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_m1_clean_32_object_target_passes_default_make() {
    run_clean_multi_object_target_case("r18-m1-32-make", GeneratorSpec::UnixMakefiles, false, 32);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r18_m1_clean_33_object_target_passes_default_make() {
    run_clean_multi_object_target_case("r18-m1-33-make", GeneratorSpec::UnixMakefiles, false, 33);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_m1_same_basename_33_object_target_passes_ninja() {
    run_same_basename_33_object_target_case("r19-m1-33sb-ninja", GeneratorSpec::Ninja, false);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_m1_same_basename_33_object_target_passes_multiconfig() {
    run_same_basename_33_object_target_case(
        "r19-m1-33sb-mc",
        GeneratorSpec::NinjaMultiConfigDebug,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_m1_same_basename_33_object_target_passes_scanner_make() {
    run_same_basename_33_object_target_case("r19-m1-33sb-scan", GeneratorSpec::UnixMakefiles, true);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_m1_same_basename_33_object_target_passes_default_make() {
    run_same_basename_33_object_target_case(
        "r19-m1-33sb-make",
        GeneratorSpec::UnixMakefiles,
        false,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_m1_direct_hit_plus_32_unrelated_passes_ninja() {
    run_ninja_direct_plus_unrelated_boundary_case("r19-m1-1d-32u", 32, true);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_m1_direct_hit_plus_33_unrelated_exhausts_budget_ninja() {
    run_ninja_direct_plus_unrelated_boundary_case("r19-m1-1d-33u", 33, false);
}
