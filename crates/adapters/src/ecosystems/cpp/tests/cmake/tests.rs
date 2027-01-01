//! Unit tests for CMake build-dir validation, command builders, regex escaping, and target checks.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use hookah_application::error::PortError;

use crate::config::cpp::{CppConfig, CppTestMapping};
use crate::ecosystems::cpp::output::ctest::RegisteredTest;

use super::{
    RegistrationCheck, allocate_junit_path_in, anchored_exact_regex, inspect_command,
    parse_anchored_exact_regex, run_command, validated_build_dir, verify_configured_build_target,
    verify_registrations_checked,
};

pub(super) struct BuildTree(pub(super) PathBuf);

impl BuildTree {
    pub(super) fn new() -> Self {
        Self(scratch_dir("make"))
    }

    pub(super) fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for BuildTree {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

pub(super) fn scratch_dir(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hookah-cmake-test-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dunce::canonicalize(dir).unwrap()
}

#[test]
fn ctest_selection_deduplicates_nonempty_names_in_order() {
    let targets = ["Beta", "", "Alpha", "Beta"].map(str::to_owned);

    let names = super::deduplicate_targets(&targets).unwrap();
    let malformed_regex = parse_anchored_exact_regex("^(Beta||Alpha)$");

    assert_eq!(names, ["Beta", "Alpha"]);
    assert_eq!(malformed_regex, None);
}

#[test]
fn ctest_resolves_registered_artifact_paths_without_accepting_bare_commands() {
    let root = crate::ecosystems::testing::abs("/ws/project");
    let work_dir = root.join("run");
    let abs = root.join("bin/unit");

    let absolute =
        super::resolve_registered_artifact(&root, None, "Case", "unit", abs.to_str().unwrap());
    let drive =
        super::resolve_registered_artifact(&root, Some(&work_dir), "Case", "unit", "C:unit");
    let relative =
        super::resolve_registered_artifact(&root, Some(&work_dir), "Case", "unit", "../bin/unit");
    let bare = super::resolve_registered_artifact(&root, None, "Case", "unit", "unit");

    assert_eq!(absolute.unwrap(), abs);
    assert_eq!(drive.unwrap(), Path::new("C:unit"));
    assert_eq!(relative.unwrap(), abs);
    assert!(bare.unwrap_err().message().contains("non-artifact command"));
}

#[test]
fn explicit_registration_obeys_platform_executable_suffix_rules() {
    let root = scratch_dir("explicit-executable");
    let build = root.join("build");
    fs::create_dir(&build).unwrap();
    fs::write(build.join("unit.exe"), "").unwrap();
    fs::write(build.join("unrelated.exe"), "").unwrap();
    let verify = |registered, expected| {
        super::verify_executable_path(&root, &build, None, "Case", registered, Path::new(expected))
            .is_ok()
    };

    let outcomes = [
        verify("unit.exe", "build/unit.exe"),
        verify("unit.exe", "build/unit"),
        verify("unrelated.exe", "build/unit"),
        verify("unit.exe", "build/unit.bin"),
    ];
    fs::remove_dir_all(root).unwrap();

    assert_eq!(outcomes, [true, cfg!(windows), false, false]);
}

fn multi_config_build(proj: &Path) -> PathBuf {
    let build = proj.join("build");
    fs::create_dir_all(&build).unwrap();
    fs::write(
        build.join("CMakeCache.txt"),
        "CMAKE_GENERATOR:INTERNAL=Ninja Multi-Config\n",
    )
    .unwrap();
    fs::write(
        build.join("build-Debug.ninja"),
        concat!(
            "build shared.o: CXX_COMPILER__shared src.cpp\n",
            "build Debug/first: CXX_EXECUTABLE_LINKER__first_Debug shared.o\n",
            "build Debug/second: CXX_EXECUTABLE_LINKER__second_Debug shared.o\n",
            "build first$:Debug: phony Debug/first\n",
            "build second$:Debug: phony Debug/second\n",
        ),
    )
    .unwrap();
    build
}

#[test]
fn cached_verification_uses_the_active_multi_config_manifest_and_validates_targets() {
    let root = scratch_dir("active-config");
    let build = multi_config_build(&root);
    let mut cache = super::PostBuildVerificationCache::default();

    let working = super::cache::verify_configured_build_target_abs_cached(
        &build,
        "first",
        Some(&build.join("Debug/first")),
        Some("Debug"),
        &mut cache,
    );
    let artifact = super::cache::verify_configured_build_target_abs_cached(
        &build,
        "shared.o",
        None,
        Some("Debug"),
        &mut cache,
    );
    let missing = super::cache::verify_configured_build_target_abs_cached(
        &build,
        "missing",
        None,
        Some("Debug"),
        &mut cache,
    );
    fs::remove_dir_all(root).unwrap();

    assert!(working.is_ok());
    assert!(
        artifact
            .unwrap_err()
            .message()
            .contains("intermediate artifact")
    );
    assert!(missing.unwrap_err().message().contains("not defined"));
}

#[test]
fn repair_selection_expands_to_other_consumers_of_a_multi_config_object() {
    let root = scratch_dir("repair-consumers");
    let build = multi_config_build(&root);
    let req = super::RepairScan {
        project_root: &root,
        abs_build: &build,
        build_dir: Path::new("build"),
        cmake_program: "cmake",
        cfg: &CppConfig::default(),
        configuration: Some("Debug"),
        targets: &[],
        matched_inputs: &BTreeMap::new(),
        project_env: &[],
    };
    let first = super::RepairGroup {
        target: "first".into(),
        explicit_exe: None,
        rep_name: "First".into(),
        matched_inputs: vec![],
    };
    let second = super::RepairGroup {
        target: "second".into(),
        explicit_exe: None,
        rep_name: "Second".into(),
        matched_inputs: vec![],
    };
    let object = build.join("shared.o");
    let mut collected = super::RepairCollection::default();
    super::record_group_repair(
        &mut collected,
        &first,
        super::freshness::FreshnessOutcome {
            ambiguous_objects: [object.clone()].into(),
            ..Default::default()
        },
    );

    super::expand_cross_target_consumers(
        &req,
        &[first, second],
        &collected.ambiguous_objects,
        &mut collected.affected_targets,
        &mut collected.make_consumers,
        &mut super::PostBuildVerificationCache::default(),
    )
    .unwrap();
    fs::remove_dir_all(root).unwrap();

    assert_eq!(collected.sample_name, "First");
    assert_eq!(collected.ambiguous_objects, [object].into());
    assert_eq!(
        collected.affected_targets,
        ["first".into(), "second".into()].into()
    );
}

#[test]
fn repair_scan_distinguishes_a_fresh_build_from_a_missing_executable() {
    let tree = BuildTree::new();
    let input = tree.write("src.cpp", "");
    tree.write("build/CMakeCache.txt", "CMAKE_GENERATOR:INTERNAL=Ninja\n");
    tree.write(
        "build/build.ninja",
        "build unit: CXX_EXECUTABLE_LINKER__unit ../src.cpp\n",
    );
    let exe = tree.write("build/unit", "");
    fs::File::options()
        .write(true)
        .open(&exe)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
        .unwrap();
    let cfg = CppConfig {
        test: vec![CppTestMapping {
            names: vec!["Case".into()],
            target: "unit".into(),
            executable: Some("build/unit".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let req = super::RepairScan {
        project_root: &tree.0,
        abs_build: &tree.0.join("build"),
        build_dir: Path::new("build"),
        cmake_program: "cmake",
        cfg: &cfg,
        configuration: None,
        targets: &["Case".into()],
        matched_inputs: &BTreeMap::from([("Case".into(), vec![input])]),
        project_env: &[],
    };
    let groups = super::collect_repair_groups(&req, req.targets).unwrap();
    let mut cache = super::PostBuildVerificationCache::default();

    let fresh = super::scan_repair_groups(&req, &groups, &mut cache);
    fs::remove_file(exe).unwrap();
    let missing = super::scan_repair_groups(&req, &groups, &mut cache);

    assert!(fresh.unwrap().ambiguous_objects.is_empty());
    assert!(missing.is_none());
}

#[test]
fn repairs_keep_first_explicit_artifact_and_reject_unmapped_selection() {
    let root = crate::ecosystems::testing::abs("/ws/project");
    let cfg = CppConfig {
        test: vec![
            CppTestMapping {
                names: vec!["Implicit".into()],
                target: "unit".into(),
                ..CppTestMapping::default()
            },
            CppTestMapping {
                names: vec!["First".into()],
                target: "unit".into(),
                executable: Some("build/first".into()),
                ..CppTestMapping::default()
            },
            CppTestMapping {
                names: vec!["Later".into()],
                target: "unit".into(),
                executable: Some("build/later".into()),
                ..CppTestMapping::default()
            },
        ],
        ..CppConfig::default()
    };
    let targets = ["Implicit", "First", "Later"].map(str::to_owned);
    let req = super::RepairScan {
        project_root: &root,
        abs_build: &root,
        build_dir: Path::new("build"),
        cmake_program: "cmake",
        cfg: &cfg,
        configuration: None,
        targets: &targets,
        matched_inputs: &BTreeMap::new(),
        project_env: &[],
    };
    let invalid = super::RepairScan {
        targets: &["Unknown".into()],
        ..req
    };

    let groups = super::collect_repair_groups(&req, &targets).unwrap();
    let result = super::plan_post_build_repairs(&invalid);
    let (repairs, cache) = super::plan_post_build_repairs(&req).unwrap();

    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].target, "unit");
    assert_eq!(groups[0].rep_name, "Implicit");
    assert_eq!(groups[0].explicit_exe, Some(root.join("build/first")));
    assert!(matches!(result, Err(err) if err.message().contains("Unknown")));
    assert!(repairs.is_empty());
    assert!(cache.is_some());
}

#[test]
fn validated_build_dir_rejects_cmake_cache_pointing_elsewhere() {
    let proj = scratch_dir("proj");
    let other = scratch_dir("other");
    let build = proj.join("build");
    fs::create_dir_all(&build).unwrap();
    fs::write(
        build.join("CMakeCache.txt"),
        format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", other.display()),
    )
    .unwrap();
    let cfg = CppConfig {
        build_dir: Some(PathBuf::from("build")),
        ..CppConfig::default()
    };

    let err = validated_build_dir(&proj, &cfg).unwrap_err();
    let _ = fs::remove_dir_all(&proj);
    let _ = fs::remove_dir_all(&other);

    assert!(err.message().contains("CMAKE_HOME_DIRECTORY"));
}

#[test]
fn anchored_exact_regex_round_trips_all_metacharacters() {
    let names = vec![r"Foo.Case[0]+(a|b)?*\^${}".to_owned(), "Bar.Two".to_owned()];

    let regex = anchored_exact_regex(&names);
    let parsed = parse_anchored_exact_regex(&regex).unwrap();

    assert_eq!(
        regex,
        r"^(Foo\.Case\[0\]\+\(a\|b\)\?\*\\\^\$\{\}|Bar\.Two)$"
    );
    assert_eq!(parsed, names);
}

#[test]
fn verify_registrations_rejects_unmapped_fixture_dependency_in_filtered_plan() {
    let proj = scratch_dir("fixture-extra");
    let exe = proj.join("build/unit_bin");
    fs::create_dir_all(proj.join("build")).unwrap();
    fs::write(&exe, "").unwrap();
    let cfg = CppConfig {
        test: vec![CppTestMapping {
            target: "unit".into(),
            executable: Some(PathBuf::from("build/unit_bin")),
            names: vec!["CaseC".into()],
            ..CppTestMapping::default()
        }],
        ..CppConfig::default()
    };
    let planned = vec![
        RegisteredTest {
            name: "FixtureSetup".into(),
            command: vec![exe.to_string_lossy().into_owned()],
            working_directory: None,
        },
        RegisteredTest {
            name: "CaseC".into(),
            command: vec![exe.to_string_lossy().into_owned()],
            working_directory: None,
        },
        RegisteredTest {
            name: "FixtureCleanup".into(),
            command: vec![exe.to_string_lossy().into_owned()],
            working_directory: None,
        },
    ];

    let build = proj.join("build");
    let empty = BTreeMap::new();
    let targets = vec!["CaseC".into()];
    let err = verify_registrations_checked(&RegistrationCheck {
        project_root: &proj,
        abs_build: &build,
        cfg: &cfg,
        configuration: None,
        targets: &targets,
        planned: &planned,
        matched_inputs: &empty,
        project_env: &[],
    })
    .unwrap_err();
    let _ = fs::remove_dir_all(&proj);

    assert!(err.message().contains("FixtureSetup"));
    assert!(err.message().contains("FixtureCleanup"));
}

fn setup_make_target_fixture(proj: &Path) -> PathBuf {
    let make_build = proj.join("make_build");
    fs::create_dir_all(make_build.join("CMakeFiles/math_test.dir")).unwrap();
    fs::write(
        make_build.join("CMakeCache.txt"),
        "CMAKE_GENERATOR:INTERNAL=Unix Makefiles\n",
    )
    .unwrap();
    fs::write(
        make_build.join("CMakeFiles/Makefile2"),
        concat!(
            "CMakeFiles/math_test.dir/all:\n",
            "\t$(MAKE) -f CMakeFiles/math_test.dir/build.make CMakeFiles/math_test.dir/depend\n",
            "\t$(MAKE) -f CMakeFiles/math_test.dir/build.make CMakeFiles/math_test.dir/build\n",
            "CMakeFiles/math_test.dir/rule:\n",
            "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/math_test.dir/all\n",
            "math_test: CMakeFiles/math_test.dir/rule\n",
        ),
    )
    .unwrap();
    fs::write(
        make_build.join("CMakeFiles/math_test.dir/build.make"),
        concat!(
            "math_test: CMakeFiles/math_test.dir/a.cpp.o\n",
            "\t$(CMAKE_COMMAND) -E cmake_link_script CMakeFiles/math_test.dir/link.txt\n",
            "CMakeFiles/math_test.dir/build: math_test\n",
        ),
    )
    .unwrap();
    make_build
}

fn setup_ninja_target_fixture(proj: &Path) -> PathBuf {
    let ninja_build = proj.join("ninja_build");
    fs::create_dir_all(&ninja_build).unwrap();
    fs::write(
        ninja_build.join("CMakeCache.txt"),
        "CMAKE_GENERATOR:INTERNAL=Ninja\n",
    )
    .unwrap();
    fs::write(
        ninja_build.join("build.ninja"),
        concat!(
            "build bin/math_test: CXX_EXECUTABLE_LINKER__math_test_ math.o\n",
            "build math_test: phony bin/math_test\n",
            "build stale_alias: phony bin/stale_only\n",
        ),
    )
    .unwrap();
    ninja_build
}

#[test]
fn verify_configured_build_target_checks_makefile_and_rejects_helpers() {
    let proj = scratch_dir("gen-make-target");
    let make_build = setup_make_target_fixture(&proj);

    let valid = verify_configured_build_target(&proj, &make_build, "math_test", None, None);
    let helper =
        verify_configured_build_target(&proj, &make_build, "cmake_check_build_system", None, None);
    let obj = verify_configured_build_target(&proj, &make_build, "a.o", None, None);
    let missing = verify_configured_build_target(&proj, &make_build, "missing", None, None);
    let _ = fs::remove_dir_all(&proj);

    assert!(valid.is_ok());
    assert!(helper.is_err());
    assert!(obj.is_err());
    assert!(missing.is_err());
}

#[test]
fn verify_configured_build_target_checks_ninja_and_rejects_mismatched_aliases() {
    let proj = scratch_dir("gen-ninja-target");
    let ninja_build = setup_ninja_target_fixture(&proj);

    let valid = verify_configured_build_target(
        &proj,
        &ninja_build,
        "math_test",
        Some(Path::new("ninja_build/bin/math_test")),
        None,
    );
    let wrong_exe = verify_configured_build_target(
        &proj,
        &ninja_build,
        "math_test",
        Some(Path::new("ninja_build/bin/other_exe")),
        None,
    );
    let stale_alias = verify_configured_build_target(
        &proj,
        &ninja_build,
        "stale_alias",
        Some(Path::new("ninja_build/bin/stale_only")),
        None,
    );
    let missing = verify_configured_build_target(&proj, &ninja_build, "missing", None, None);
    let _ = fs::remove_dir_all(&proj);

    assert!(valid.is_ok());
    assert!(wrong_exe.is_err());
    assert!(stale_alias.is_err());
    assert!(missing.is_err());
}

#[test]
fn allocate_junit_path_fails_cleanly_when_cache_dir_is_unavailable() {
    let err = allocate_junit_path_in(Err(PortError::new("no cache dir"))).unwrap_err();

    assert!(err.message().contains("project cache"));
}

#[test]
fn command_builders_include_filtered_regex_and_optional_configuration_flags() {
    let root = Path::new("/proj");
    let build = Path::new("build");
    let junit = Path::new("/cache/j.xml");

    let inspect = inspect_command("ctest", root, build, Some("Rel"), "^(A)$")
        .command
        .expand_args(&[]);
    let run = run_command("ctest", root, build, Some("Rel"), "^(A)$", junit)
        .command
        .expand_args(&[]);

    assert_eq!(
        inspect,
        vec![
            "--test-dir",
            "build",
            "-C",
            "Rel",
            "-R",
            "^(A)$",
            "--show-only=json-v1"
        ]
    );
    assert!(run.contains(&"-R".to_owned()));
    assert!(run.contains(&"^(A)$".to_owned()));
}

#[test]
fn verify_configured_build_target_checks_ninja_direct_outputs_noop_and_escaped_spaces() {
    let proj = scratch_dir("ninja-spaces");
    let ninja_build = proj.join("build");
    fs::create_dir_all(ninja_build.join("CMakeFiles")).unwrap();
    fs::write(
        ninja_build.join("CMakeCache.txt"),
        "CMAKE_GENERATOR:INTERNAL=Ninja\n",
    )
    .unwrap();
    fs::write(
        ninja_build.join("CMakeFiles/TargetDirectories.txt"),
        format!(
            "{}\n{}\n{}\n",
            ninja_build.join("CMakeFiles/unit.dir").display(),
            ninja_build.join("CMakeFiles/other.dir").display(),
            ninja_build.join("CMakeFiles/noop.dir").display(),
        ),
    )
    .unwrap();
    fs::write(
        ninja_build.join("build.ninja"),
        concat!(
            "build my$ bin/unit: CXX_EXECUTABLE_LINKER__unit_ CMakeFiles/unit.dir/a.cpp.o\n",
            "build unit: phony my$ bin/unit\n",
            "build other: CXX_EXECUTABLE_LINKER__other_ CMakeFiles/other.dir/b.cpp.o\n",
            "build noop: phony\n",
        ),
    )
    .unwrap();

    let unit_ok = verify_configured_build_target(
        &proj,
        &ninja_build,
        "unit",
        Some(Path::new("build/my bin/unit")),
        None,
    );
    let other_err = verify_configured_build_target(
        &proj,
        &ninja_build,
        "other",
        Some(Path::new("build/my bin/unit")),
        None,
    );
    let noop_err = verify_configured_build_target(
        &proj,
        &ninja_build,
        "noop",
        Some(Path::new("build/my bin/unit")),
        None,
    );
    let _ = fs::remove_dir_all(&proj);

    assert!(unit_ok.is_ok());
    assert!(other_err.is_err());
    assert!(noop_err.is_err());
}

#[test]
fn verify_configured_build_target_checks_make_direct_outputs_noop_and_escaped_spaces() {
    let proj = scratch_dir("make-spaces");
    let make_build = proj.join("make_build");
    let unit_dir = make_build.join("CMakeFiles/unit.dir");
    let noop_dir = make_build.join("CMakeFiles/noop.dir");
    fs::create_dir_all(&unit_dir).unwrap();
    fs::create_dir_all(&noop_dir).unwrap();
    fs::write(
        make_build.join("CMakeCache.txt"),
        "CMAKE_GENERATOR:INTERNAL=Unix Makefiles\n",
    )
    .unwrap();
    fs::write(
        make_build.join("CMakeFiles/Makefile2"),
        concat!(
            "CMakeFiles/unit.dir/all:\n",
            "\t$(MAKE) -f CMakeFiles/unit.dir/build.make CMakeFiles/unit.dir/depend\n",
            "\t$(MAKE) -f CMakeFiles/unit.dir/build.make CMakeFiles/unit.dir/build\n",
            "CMakeFiles/unit.dir/rule:\n",
            "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/unit.dir/all\n",
            "unit: CMakeFiles/unit.dir/rule\n",
            "CMakeFiles/noop.dir/all:\n",
            "\t$(MAKE) -f CMakeFiles/noop.dir/build.make CMakeFiles/noop.dir/depend\n",
            "\t$(MAKE) -f CMakeFiles/noop.dir/build.make CMakeFiles/noop.dir/build\n",
            "CMakeFiles/noop.dir/rule:\n",
            "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/noop.dir/all\n",
            "noop: CMakeFiles/noop.dir/rule\n",
        ),
    )
    .unwrap();
    fs::write(
        unit_dir.join("build.make"),
        concat!(
            "my\\ bin/unit: CMakeFiles/unit.dir/a.cpp.o\n",
            "\t$(CMAKE_COMMAND) -E cmake_link_script CMakeFiles/unit.dir/link.txt\n",
            "CMakeFiles/unit.dir/build: my\\ bin/unit\n",
            ".PHONY : CMakeFiles/unit.dir/build\n",
        ),
    )
    .unwrap();
    fs::write(
        noop_dir.join("build.make"),
        concat!(
            "noop: CMakeFiles/noop\n",
            ".PHONY : noop\n",
            "CMakeFiles/noop.dir/build: noop\n",
            ".PHONY : CMakeFiles/noop.dir/build\n",
        ),
    )
    .unwrap();

    let unit_ok = verify_configured_build_target(
        &proj,
        &make_build,
        "unit",
        Some(Path::new("make_build/my bin/unit")),
        None,
    );
    let noop_self = verify_configured_build_target(
        &proj,
        &make_build,
        "noop",
        Some(Path::new("make_build/noop")),
        None,
    );
    let noop_other = verify_configured_build_target(
        &proj,
        &make_build,
        "noop",
        Some(Path::new("make_build/my bin/unit")),
        None,
    );
    let _ = fs::remove_dir_all(&proj);

    assert!(unit_ok.is_ok());
    assert!(noop_self.is_err());
    assert!(noop_other.is_err());
}
