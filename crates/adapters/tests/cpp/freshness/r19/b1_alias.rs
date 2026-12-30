//! Round 19 B1 regression tests: spliced (`#inc\\\nlude`), commented (`#/**/include`), and
//! digraph (`%:include`) directives with collapsed `link/../a.hpp` paths retargeted both before
//! check and during `ctest --show-only=json-v1` across Ninja, Ninja Multi-Config Debug, and
//! scanner-only Make.

use std::fs;
use std::os::unix::fs::symlink;

use super::super::super::Tree;
use super::super::super::cmake_barrier::real_cmake::{
    ExeMapping, GeneratorSpec, assert_stale_freshness_error, configure_and_build,
    ensure_cmake_prereqs, run_checked_cmake, run_strict_test_session, write_unit_hookah_toml,
};

#[derive(Clone, Copy)]
enum DirectiveSpelling {
    Spliced,
    Commented,
    Digraph,
}

impl DirectiveSpelling {
    fn include_line(self) -> &'static str {
        match self {
            Self::Spliced => "#inc\\\nlude \"link/../a.hpp\"",
            Self::Commented => "#/**/include \"link/../a.hpp\"",
            Self::Digraph => "%:include \"link/../a.hpp\"",
        }
    }
}

#[derive(Clone, Copy)]
enum RetargetTiming {
    BeforeCheck,
    DuringInspect,
}

fn unit_exe_abs(root_str: &str, generator: GeneratorSpec) -> String {
    match generator.config() {
        Some(cfg) => format!("{root_str}/build/{cfg}/unit"),
        None => format!("{root_str}/build/unit"),
    }
}

fn write_b1_alias_project(
    tree: &Tree,
    generator: GeneratorSpec,
    scanner_only: bool,
    spelling: DirectiveSpelling,
    timing: RetargetTiming,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let root_str = tree.0.to_string_lossy().replace('\\', "/");
    let unit_exe = unit_exe_abs(&root_str, generator);
    let ran_marker = tree.0.join("ctest-ran.marker");
    let scanner = if scanner_only {
        "set(CMAKE_DEPENDS_USE_COMPILER FALSE)\n"
    } else {
        ""
    };
    fs::create_dir_all(tree.0.join("live/sub")).unwrap();
    fs::create_dir_all(tree.0.join("sub")).unwrap();
    tree.write("live/a.hpp", "#define ANSWER 0\n");
    let root_hdr = tree.write("a.hpp", "#define ANSWER 1\n");
    symlink("live/sub", tree.0.join("link")).unwrap();
    tree.write(
        "a.cpp",
        &format!(
            concat!(
                "#include <fstream>\n",
                "#include \"a.hpp\"\n",
                "#undef ANSWER\n",
                "{include_line}\n",
                "int main() {{ std::ofstream(\"{marker}\") << 1; return ANSWER; }}\n",
            ),
            include_line = spelling.include_line(),
            marker = ran_marker.display(),
        ),
    );
    let inspect_prop = match timing {
        RetargetTiming::BeforeCheck => String::new(),
        RetargetTiming::DuringInspect => {
            tree.write(
                "cases.cmake",
                &format!(
                    concat!(
                        "if(EXISTS \"{root}/go\")\n",
                        "  file(REMOVE \"{root}/go\")\n",
                        "  file(REMOVE \"{root}/link\")\n",
                        "  file(CREATE_LINK \"sub\" \"{root}/link\" SYMBOLIC)\n",
                        "endif()\n",
                    ),
                    root = root_str
                ),
            );
            format!(
                "set_property(DIRECTORY APPEND PROPERTY TEST_INCLUDE_FILES \"{root_str}/cases.cmake\")\n"
            )
        }
    };
    tree.write(
        "CMakeLists.txt",
        &format!(
            concat!(
                "cmake_minimum_required(VERSION 3.20)\n",
                "{scanner}project(r19_b1 CXX)\n",
                "enable_testing()\n",
                "add_executable(unit a.cpp)\n",
                "{inspect_prop}",
                "add_test(NAME One COMMAND \"{exe}\")\n",
            ),
            scanner = scanner,
            inspect_prop = inspect_prop,
            exe = unit_exe,
        ),
    );
    (root_hdr, ran_marker)
}

fn run_r19_b1_alias_case(
    label: &str,
    generator: GeneratorSpec,
    mapping: ExeMapping,
    scanner_only: bool,
    spelling: DirectiveSpelling,
    timing: RetargetTiming,
) {
    ensure_cmake_prereqs(label, generator.needs_ninja());
    let tree = Tree::new(label);
    let (root_hdr, ran_marker) =
        write_b1_alias_project(&tree, generator, scanner_only, spelling, timing);
    configure_and_build(&tree.0, generator, false);
    if scanner_only {
        run_checked_cmake(&tree.0, &["--build", "build", "--target", "unit"]);
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    match timing {
        RetargetTiming::BeforeCheck => {
            fs::remove_file(tree.0.join("link")).unwrap();
            symlink("sub", tree.0.join("link")).unwrap();
        }
        RetargetTiming::DuringInspect => {
            tree.write("go", "trigger\n");
        }
    }
    write_unit_hookah_toml(&tree.0, generator, mapping, &["a.hpp"]);

    let run = run_strict_test_session(&tree, vec![root_hdr], true);
    let ran_exists = ran_marker.exists();

    assert_stale_freshness_error(&run, label);
    assert!(
        !ran_exists,
        "{label}: stale executable must never run when alias include uses non-trivial spelling"
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_spliced_before_check_ninja_omitted() {
    run_r19_b1_alias_case(
        "r19-b1-spl-pre-nj-om",
        GeneratorSpec::Ninja,
        ExeMapping::Omitted,
        false,
        DirectiveSpelling::Spliced,
        RetargetTiming::BeforeCheck,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_spliced_before_check_multiconfig_explicit() {
    run_r19_b1_alias_case(
        "r19-b1-spl-pre-mc-exp",
        GeneratorSpec::NinjaMultiConfigDebug,
        ExeMapping::Explicit,
        false,
        DirectiveSpelling::Spliced,
        RetargetTiming::BeforeCheck,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_spliced_before_check_scanner_make_explicit() {
    run_r19_b1_alias_case(
        "r19-b1-spl-pre-mk-exp",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Explicit,
        true,
        DirectiveSpelling::Spliced,
        RetargetTiming::BeforeCheck,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_spliced_before_check_scanner_make_omitted() {
    run_r19_b1_alias_case(
        "r19-b1-spl-pre-mk-om",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Omitted,
        true,
        DirectiveSpelling::Spliced,
        RetargetTiming::BeforeCheck,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_spliced_during_inspect_ninja_explicit() {
    run_r19_b1_alias_case(
        "r19-b1-spl-ins-nj-exp",
        GeneratorSpec::Ninja,
        ExeMapping::Explicit,
        false,
        DirectiveSpelling::Spliced,
        RetargetTiming::DuringInspect,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_spliced_during_inspect_multiconfig_omitted() {
    run_r19_b1_alias_case(
        "r19-b1-spl-ins-mc-om",
        GeneratorSpec::NinjaMultiConfigDebug,
        ExeMapping::Omitted,
        false,
        DirectiveSpelling::Spliced,
        RetargetTiming::DuringInspect,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_spliced_during_inspect_scanner_make_explicit() {
    run_r19_b1_alias_case(
        "r19-b1-spl-ins-mk-exp",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Explicit,
        true,
        DirectiveSpelling::Spliced,
        RetargetTiming::DuringInspect,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_spliced_during_inspect_scanner_make_omitted() {
    run_r19_b1_alias_case(
        "r19-b1-spl-ins-mk-om",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Omitted,
        true,
        DirectiveSpelling::Spliced,
        RetargetTiming::DuringInspect,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_commented_before_check_ninja_explicit() {
    run_r19_b1_alias_case(
        "r19-b1-cmt-pre-nj-exp",
        GeneratorSpec::Ninja,
        ExeMapping::Explicit,
        false,
        DirectiveSpelling::Commented,
        RetargetTiming::BeforeCheck,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_commented_during_inspect_multiconfig_omitted() {
    run_r19_b1_alias_case(
        "r19-b1-cmt-ins-mc-om",
        GeneratorSpec::NinjaMultiConfigDebug,
        ExeMapping::Omitted,
        false,
        DirectiveSpelling::Commented,
        RetargetTiming::DuringInspect,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_commented_before_check_scanner_make_omitted() {
    run_r19_b1_alias_case(
        "r19-b1-cmt-pre-mk-om",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Omitted,
        true,
        DirectiveSpelling::Commented,
        RetargetTiming::BeforeCheck,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_digraph_before_check_ninja_explicit() {
    run_r19_b1_alias_case(
        "r19-b1-dig-pre-nj-exp",
        GeneratorSpec::Ninja,
        ExeMapping::Explicit,
        false,
        DirectiveSpelling::Digraph,
        RetargetTiming::BeforeCheck,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_digraph_during_inspect_multiconfig_explicit() {
    run_r19_b1_alias_case(
        "r19-b1-dig-ins-mc-exp",
        GeneratorSpec::NinjaMultiConfigDebug,
        ExeMapping::Explicit,
        false,
        DirectiveSpelling::Digraph,
        RetargetTiming::DuringInspect,
    );
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_r19_b1_digraph_during_inspect_scanner_make_explicit() {
    run_r19_b1_alias_case(
        "r19-b1-dig-ins-mk-exp",
        GeneratorSpec::UnixMakefiles,
        ExeMapping::Explicit,
        true,
        DirectiveSpelling::Digraph,
        RetargetTiming::DuringInspect,
    );
}
