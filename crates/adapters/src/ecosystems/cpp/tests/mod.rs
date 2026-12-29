//! C/C++ test classification, related-test selection, and ordered CMake/CTest test barrier.

pub(crate) mod cmake;
pub(crate) mod mapping;

use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::ProcessOutput;
use hookah_domain::project::Project;
use hookah_domain::session::FileRole;
use hookah_domain::toolchain::{TestPreparation, TestSelection, Tool};

use crate::config::cpp::{CppTestRunner, load_project};
use crate::ecosystems::python::detect::env::{exe_names, is_executable};

use super::output::ctest::decode_show_only_json;

/// Classifies a C/C++ file as test or source, consulting explicit `[[cpp.test]]` `test_sources`
/// first and falling back to conservative naming heuristics.
pub(crate) fn classify(project: &Project, file: &Path) -> FileRole {
    let (cfg, _) = load_project(&project.root);
    let rel = project
        .relative(file)
        .unwrap_or_else(|_| file.to_path_buf());
    if mapping::is_test_file(&rel, &cfg) {
        FileRole::Test
    } else {
        FileRole::Source
    }
}

/// Selects exact CTest names mapped to `changed` via `[[cpp.test]]`.
pub(crate) fn select_tests(
    project: &Project,
    changed: &[PathBuf],
) -> Result<TestSelection, PortError> {
    let (cfg, _) = load_project(&project.root);
    let names = mapping::select_test_names(project, changed, &cfg);
    if names.is_empty() {
        Ok(TestSelection::None)
    } else {
        Ok(TestSelection::Targets(names))
    }
}

/// Prepares the ordered build and post-build inspection barrier for CTest runs.
pub(crate) fn prepare_tests(
    project: &Project,
    tool: &Tool,
    targets: &[String],
) -> Result<TestPreparation, PortError> {
    if tool.name != "ctest" {
        return Ok(TestPreparation::Direct);
    }
    let (cfg, _) = load_project(&project.root);
    if cfg.tests != Some(CppTestRunner::Ctest) {
        return Ok(TestPreparation::Direct);
    }
    let build_dir = cmake::validated_build_dir(&project.root, &cfg)?;
    let mappings = mapping::mappings_for_targets(&cfg, targets)?;
    let build_targets = mapping::unique_build_targets(&mappings)?;
    let cmake_program = resolve_cmake_program(&tool.command.program);
    let config = cfg.configuration.as_deref();
    let builds = build_targets
        .iter()
        .map(|target| {
            cmake::build_command(&cmake_program, &project.root, &build_dir, config, target)
        })
        .collect();
    let inspect = vec![cmake::inspect_command(
        &tool.command.program,
        &project.root,
        &build_dir,
        config,
    )];
    Ok(TestPreparation::Ordered { builds, inspect })
}

/// Verifies post-build CTest registrations and emits the finalized JUnit-enabled `ctest` command.
pub(crate) fn finalize_tests(
    project: &Project,
    tool: &Tool,
    targets: &[String],
    inspect_outputs: &[ProcessOutput],
) -> Result<Vec<Tool>, PortError> {
    if tool.name != "ctest" {
        return Ok(vec![tool.clone()]);
    }
    let (cfg, _) = load_project(&project.root);
    if cfg.tests != Some(CppTestRunner::Ctest) && inspect_outputs.is_empty() {
        return Ok(vec![tool.clone()]);
    }
    let build_dir = cmake::validated_build_dir(&project.root, &cfg)?;
    let inspect = inspect_outputs
        .first()
        .ok_or_else(|| PortError::new("missing ctest --show-only=json-v1 output"))?;
    let registered = decode_show_only_json(&inspect.stdout)?;
    let verified = cmake::verify_registrations(&project.root, &cfg, targets, &registered)?;
    let regex = cmake::anchored_exact_regex(&verified);
    let junit_path = cmake::allocate_junit_path(&project.root);
    let finalized = cmake::run_command(
        &tool.command.program,
        &project.root,
        &build_dir,
        cfg.configuration.as_deref(),
        &regex,
        &junit_path,
    );
    Ok(vec![finalized])
}

fn resolve_cmake_program(ctest_program: &str) -> String {
    let ctest_path = Path::new(ctest_program);
    if let Some(parent) = ctest_path.parent()
        && !parent.as_os_str().is_empty()
        && let Some(found) = exe_names("cmake", cfg!(windows))
            .into_iter()
            .map(|name| parent.join(name))
            .find(|path| is_executable(path))
    {
        return found.to_string_lossy().into_owned();
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if let Some(found) = exe_names("cmake", cfg!(windows))
                .into_iter()
                .map(|name| dir.join(name))
                .find(|path| is_executable(path))
            {
                return found.to_string_lossy().into_owned();
            }
        }
    }
    "cmake".into()
}
