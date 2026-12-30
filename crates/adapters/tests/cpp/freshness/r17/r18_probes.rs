//! Round 18 direct-hit probe budget regression tests (M1): clean 32-object and 33-object fresh
//! targets directly including `live/a.hpp` without symlink/parent aliases pass cleanly across all
//! four CMake generator configurations.

use hookah_domain::verdict::Verdict;

use super::super::super::Tree;
use super::super::super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, configure_and_build, ensure_cmake_prereqs, run_strict_test_session,
    write_unit_hookah_toml,
};

fn run_clean_multi_object_target_case(
    label: &str,
    generator: GeneratorSpec,
    scanner_only: bool,
    tu_count: usize,
) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let scanner = if scanner_only {
        "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n"
    } else {
        ""
    };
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
    write_unit_hookah_toml(&tree.0, generator, ExeMapping::Omitted, &["live/a.hpp"]);

    let run = run_strict_test_session(&tree, vec![live_hdr], true);

    assert_eq!(
        run.outcome.verdict,
        Verdict::Pass,
        "{label}: clean {tu_count}-object fresh target must pass without exhausting probe budget: {run:?}"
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
