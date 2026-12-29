//! C/C++ test classification, related-test selection, and ordered CMake/CTest test barrier.

pub(crate) mod cmake;
pub(crate) mod mapping;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use hookah_application::error::PortError;
use hookah_application::ports::ProcessOutput;
use hookah_domain::project::Project;
use hookah_domain::session::FileRole;
use hookah_domain::toolchain::{TestPreparation, TestSelection, Tool};

use crate::config::cpp::{CppConfig, CppTestRunner};
use crate::config::env::{self, Host};
use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::python::detect::env::{exe_names, is_executable};

use super::output::ctest::decode_show_only_json;

/// Snapshots of resolved C/C++ config captured at test selection so mid-run config loss or
/// mutation fails closed instead of bypassing the ordered build barrier.
#[derive(Default)]
pub(crate) struct TestConfigSnapshots {
    by_root: Mutex<BTreeMap<PathBuf, CppConfig>>,
}

impl TestConfigSnapshots {
    pub(crate) fn record(&self, root: &Path, cfg: CppConfig) {
        let mut guard = self
            .by_root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(canonical_key(root), cfg);
    }

    pub(crate) fn verify_unchanged(
        &self,
        root: &Path,
        current: &CppConfig,
    ) -> Result<(), PortError> {
        let guard = self
            .by_root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(previous) = guard.get(&canonical_key(root))
            && previous != current
        {
            return Err(PortError::new(
                "C/C++ test configuration changed between selection and execution; refusing unguarded ctest run",
            ));
        }
        Ok(())
    }
}

/// Classifies a C/C++ file as test or source, consulting explicit `[[cpp.test]]` `test_sources`
/// from the resolved layered config first and falling back to conservative naming heuristics.
pub(crate) fn classify_with_host(project: &Project, file: &Path, host: &Host) -> FileRole {
    let (cfg, _) = env::resolve_cpp(&project.root, host);
    let rel = project
        .relative(file)
        .unwrap_or_else(|_| file.to_path_buf());
    if mapping::is_test_file(&rel, &cfg) {
        FileRole::Test
    } else {
        FileRole::Source
    }
}

/// Selects exact CTest names mapped to `changed` via `[[cpp.test]]`, snapshotting the resolved
/// config for the subsequent preparation and finalization barrier.
pub(crate) fn select_tests_with_host(
    project: &Project,
    changed: &[PathBuf],
    host: &Host,
    snapshots: &TestConfigSnapshots,
) -> Result<TestSelection, PortError> {
    let (cfg, _) = env::resolve_cpp(&project.root, host);
    let names = mapping::select_test_names(project, changed, &cfg);
    if names.is_empty() {
        Ok(TestSelection::None)
    } else {
        snapshots.record(&project.root, cfg);
        Ok(TestSelection::Targets(names))
    }
}

/// Prepares the ordered build and filtered post-build inspection barrier for CTest runs.
/// Never falls back to `TestPreparation::Direct` for `ctest` if configuration disappears or
/// changes between selection and preparation.
pub(crate) fn prepare_tests_with_host(
    project: &Project,
    tool: &Tool,
    targets: &[String],
    host: &Host,
    snapshots: &TestConfigSnapshots,
) -> Result<TestPreparation, PortError> {
    if tool.name != "ctest" {
        return Ok(TestPreparation::Direct);
    }
    let (cfg, _) = env::resolve_cpp(&project.root, host);
    snapshots.verify_unchanged(&project.root, &cfg)?;
    if cfg.tests != Some(CppTestRunner::Ctest) {
        return Err(PortError::new(
            "ctest configuration missing or disabled; refusing unguarded ctest execution",
        ));
    }
    let build_dir = cmake::validated_build_dir(&project.root, &cfg)?;
    let abs_build = project.root.join(&build_dir);
    let mappings = mapping::mappings_for_targets(&cfg, targets)?;
    let build_targets = mapping::unique_build_targets(&mappings)?;
    for target in &build_targets {
        cmake::verify_configured_build_target(&abs_build, target)?;
    }
    let unique_names = cmake::deduplicate_targets(targets)?;
    let regex = cmake::anchored_exact_regex(&unique_names);
    let cmake_program = resolve_cmake_program(&tool.command.program, host);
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
        &regex,
    )];
    Ok(TestPreparation::Ordered { builds, inspect })
}

/// Verifies filtered post-build CTest registrations and emits the finalized JUnit-enabled `ctest`
/// command.
pub(crate) fn finalize_tests_with_host(
    project: &Project,
    tool: &Tool,
    targets: &[String],
    inspect_outputs: &[ProcessOutput],
    host: &Host,
    snapshots: &TestConfigSnapshots,
) -> Result<Vec<Tool>, PortError> {
    if tool.name != "ctest" {
        return Ok(vec![tool.clone()]);
    }
    let (cfg, _) = env::resolve_cpp(&project.root, host);
    snapshots.verify_unchanged(&project.root, &cfg)?;
    if cfg.tests != Some(CppTestRunner::Ctest) {
        return Err(PortError::new(
            "ctest configuration missing or disabled; refusing unguarded ctest execution",
        ));
    }
    let build_dir = cmake::validated_build_dir(&project.root, &cfg)?;
    let inspect = inspect_outputs
        .first()
        .ok_or_else(|| PortError::new("missing ctest --show-only=json-v1 output"))?;
    let planned = decode_show_only_json(&inspect.stdout)?;
    let verified = cmake::verify_registrations(&project.root, &cfg, targets, &planned)?;
    let regex = cmake::anchored_exact_regex(&verified);
    let junit_path = cmake::allocate_junit_path(&project.root)?;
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

fn resolve_cmake_program(ctest_program: &str, host: &Host) -> String {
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
    if let Some(path_var) = (host.var)("PATH") {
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod unit_tests {
    use std::time::Duration;

    use hookah_domain::project::Ecosystem;
    use hookah_domain::toolchain::{CheckKind, CommandSpec};

    use super::*;

    fn empty_host() -> Host {
        Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        }
    }

    #[test]
    fn non_ctest_tool_passes_through_while_unconfigured_ctest_refuses_direct_execution() {
        let dir = std::env::temp_dir().join(format!("hookah-cpp-tests-mod-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let other = Tool {
            name: "other".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new("other", vec![], &dir, Duration::from_secs(10)),
        };
        let ctest = Tool {
            name: "ctest".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new("ctest", vec![], &dir, Duration::from_secs(10)),
        };
        let snapshots = TestConfigSnapshots::default();
        let host = empty_host();

        let prep_other = prepare_tests_with_host(&proj, &other, &["T".into()], &host, &snapshots);
        let prep_unconf = prepare_tests_with_host(&proj, &ctest, &["T".into()], &host, &snapshots);
        let fin_other =
            finalize_tests_with_host(&proj, &other, &["T".into()], &[], &host, &snapshots);
        let fin_unconf =
            finalize_tests_with_host(&proj, &ctest, &["T".into()], &[], &host, &snapshots);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(prep_other.unwrap(), TestPreparation::Direct);
        assert!(prep_unconf.is_err());
        assert_eq!(fin_other.unwrap(), vec![other]);
        assert!(fin_unconf.is_err());
    }

    #[test]
    fn config_removed_or_mutated_between_selection_and_preparation_is_rejected() {
        let dir =
            std::env::temp_dir().join(format!("hookah-cpp-tests-drift-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("build")).unwrap();
        let cfg_path = dir.join(".hookah.toml");
        std::fs::write(
            &cfg_path,
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"src/a.cpp\"]\ntarget = \"a_unit\"\nnames = [\"A.Case\"]\n",
        )
        .unwrap();
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let ctest = Tool {
            name: "ctest".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new("ctest", vec![], &dir, Duration::from_secs(10)),
        };
        let snapshots = TestConfigSnapshots::default();
        let host = empty_host();

        let selected =
            select_tests_with_host(&proj, &[dir.join("src/a.cpp")], &host, &snapshots).unwrap();
        assert_eq!(selected, TestSelection::Targets(vec!["A.Case".into()]));

        // Mutate target ownership after selection.
        std::fs::write(
            &cfg_path,
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"src/a.cpp\"]\ntarget = \"other_unit\"\nnames = [\"A.Case\"]\n",
        )
        .unwrap();
        let drifted = prepare_tests_with_host(&proj, &ctest, &["A.Case".into()], &host, &snapshots);

        // Remove config file entirely.
        let _ = std::fs::remove_file(&cfg_path);
        let removed = prepare_tests_with_host(&proj, &ctest, &["A.Case".into()], &host, &snapshots);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(drifted.unwrap_err().message().contains("changed"));
        assert!(removed.is_err());
    }
}
