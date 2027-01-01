//! C/C++ test classification, related-test selection, and ordered CMake/CTest test barrier.

pub(crate) mod cmake;
pub(crate) mod mapping;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use hookah_application::error::PortError;
use hookah_application::ports::{ProcessOutput, TestSelectionOutcome};
use hookah_domain::project::Project;
use hookah_domain::session::FileRole;
use hookah_domain::toolchain::{TestPreparation, TestSelection, Tool};

use crate::config::cpp::{CppConfig, CppTestRunner};
use crate::config::env::{self, Host};
use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::python::detect::env::{exe_names, is_executable};

use super::output::ctest::decode_show_only_json;

#[derive(Debug, Clone)]
struct RootSnapshot {
    config: CppConfig,
    selected_sources: BTreeMap<String, Option<PathBuf>>,
    matched_inputs: BTreeMap<String, Vec<PathBuf>>,
}

/// Snapshots of resolved C/C++ config, selected mapping attribution, and matched changed inputs
/// captured at test selection so mid-run config loss or mutation fails closed, failure reporting
/// attributes findings to the selected mapping's test source (or neutral `.` when ambiguous),
/// and post-build freshness checks reject stale executables predating changed inputs.
#[derive(Default)]
pub(crate) struct TestConfigSnapshots {
    by_root: Mutex<BTreeMap<PathBuf, RootSnapshot>>,
    verification_cache: Mutex<BTreeMap<PathBuf, (PathBuf, cmake::PostBuildVerificationCache)>>,
}

impl TestConfigSnapshots {
    pub(crate) fn record(
        &self,
        root: &Path,
        cfg: CppConfig,
        selected_sources: BTreeMap<String, Option<PathBuf>>,
        matched_inputs: BTreeMap<String, Vec<PathBuf>>,
    ) {
        let key = canonical_key(root);
        let mut guard = self
            .by_root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            key.clone(),
            RootSnapshot {
                config: cfg,
                selected_sources,
                matched_inputs,
            },
        );
        self.verification_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
    }

    pub(crate) fn store_verification_cache(
        &self,
        root: &Path,
        abs_build: &Path,
        cache: Option<cmake::PostBuildVerificationCache>,
    ) {
        let root_key = canonical_key(root);
        let mut guard = self
            .verification_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(c) = cache {
            guard.insert(root_key, (canonical_key(abs_build), c));
        } else {
            guard.remove(&root_key);
        }
    }

    pub(crate) fn take_verification_cache(
        &self,
        root: &Path,
        abs_build: &Path,
    ) -> Option<cmake::PostBuildVerificationCache> {
        let root_key = canonical_key(root);
        let build_key = canonical_key(abs_build);
        let mut guard = self
            .verification_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (stored_build, cache) = guard.remove(&root_key)?;
        (stored_build == build_key).then_some(cache)
    }

    pub(crate) fn clear_verification_caches(&self) {
        self.verification_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(crate) fn matched_inputs_snapshot(&self, root: &Path) -> BTreeMap<String, Vec<PathBuf>> {
        let guard = self
            .by_root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&canonical_key(root))
            .map(|snap| snap.matched_inputs.clone())
            .unwrap_or_default()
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
            && &previous.config != current
        {
            return Err(PortError::new(
                "C/C++ test configuration changed between selection and execution; refusing unguarded ctest run",
            ));
        }
        Ok(())
    }

    /// Returns `Some(attributed_source)` when `test_name` was recorded during test selection for
    /// `root` (`None` inner value means explicitly neutral/ambiguous). Returns `None` outer value
    /// when no selection snapshot exists for `root` / `test_name`.
    pub(crate) fn selected_test_source(
        &self,
        root: &Path,
        test_name: &str,
    ) -> Option<Option<PathBuf>> {
        let guard = self
            .by_root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&canonical_key(root))
            .and_then(|snap| snap.selected_sources.get(test_name).cloned())
    }
}

type ConfigStamp = [Option<(SystemTime, u64)>; 3];

/// Caches the prebuilt explicit `test_sources` set per canonical project root (invalidated only
/// when `.hookah.toml`, `.hookah.local.toml`, or user config metadata changes) so auditing or
/// classifying hundreds of files resolves C++ config once per project.
#[derive(Default)]
pub(crate) struct TestRoleCache {
    by_root: Mutex<BTreeMap<PathBuf, (ConfigStamp, HashSet<String>)>>,
    resolutions: AtomicUsize,
}

impl TestRoleCache {
    pub(crate) fn classify(&self, project: &Project, file: &Path, host: &Host) -> FileRole {
        let rel = project
            .relative(file)
            .unwrap_or_else(|_| file.to_path_buf());
        let root_key = canonical_key(&project.root);
        let stamp = config_stamp(&project.root, host);
        let is_test = {
            let mut guard = self
                .by_root
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = guard.entry(root_key);
            let explicit = match entry {
                std::collections::btree_map::Entry::Occupied(occ) if occ.get().0 == stamp => {
                    &occ.into_mut().1
                }
                std::collections::btree_map::Entry::Occupied(mut occ) => {
                    self.resolutions.fetch_add(1, Ordering::Relaxed);
                    let (cfg, _) = env::resolve_cpp(&project.root, host);
                    let set = mapping::explicit_test_source_set(&cfg);
                    occ.insert((stamp, set));
                    &occ.into_mut().1
                }
                std::collections::btree_map::Entry::Vacant(vac) => {
                    self.resolutions.fetch_add(1, Ordering::Relaxed);
                    let (cfg, _) = env::resolve_cpp(&project.root, host);
                    let set = mapping::explicit_test_source_set(&cfg);
                    &vac.insert((stamp, set)).1
                }
            };
            mapping::is_test_file_with_set(&rel, explicit)
        };
        if is_test {
            FileRole::Test
        } else {
            FileRole::Source
        }
    }

    #[cfg(test)]
    pub(crate) fn resolution_count(&self) -> usize {
        self.resolutions.load(Ordering::Relaxed)
    }
}

fn config_stamp(root: &Path, host: &Host) -> ConfigStamp {
    let user = host.user_config();
    [
        file_stamp(&root.join(env::PROJECT_FILE)),
        file_stamp(&root.join(env::LOCAL_FILE)),
        user.as_deref().and_then(file_stamp),
    ]
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

/// Classifies a C/C++ file as test or source using `cache` so layered config is resolved once
/// per project instead of once per file.
pub(crate) fn classify_with_cache(
    project: &Project,
    file: &Path,
    host: &Host,
    cache: &TestRoleCache,
) -> FileRole {
    cache.classify(project, file, host)
}

/// Selects exact CTest names mapped to `changed` via `[[cpp.test]]`, snapshotting the resolved
/// config for the subsequent preparation and finalization barrier.
pub(crate) fn select_tests_with_host(
    project: &Project,
    changed: &[PathBuf],
    host: &Host,
    snapshots: &TestConfigSnapshots,
) -> Result<TestSelection, PortError> {
    select_tests_with_coverage_and_host(project, changed, host, snapshots)
        .map(|outcome| outcome.selection)
}

/// Selects exact CTest names mapped to `changed` while also surfacing skipped test records for
/// changed files covered by source-scoped invalid `[[cpp.test]]` mappings.
pub(crate) fn select_tests_with_coverage_and_host(
    project: &Project,
    changed: &[PathBuf],
    host: &Host,
    snapshots: &TestConfigSnapshots,
) -> Result<TestSelectionOutcome, PortError> {
    let (cfg, _) = env::resolve_cpp(&project.root, host);
    let skipped = mapping::invalid_mapping_skips(project, changed, &cfg);
    let selected = mapping::select_tests_with_sources(project, changed, &cfg);
    let selection = if selected.names.is_empty() {
        TestSelection::None
    } else {
        snapshots.record(
            &project.root,
            cfg,
            selected.sources_by_name,
            selected.matched_inputs_by_name,
        );
        TestSelection::Targets(selected.names)
    };
    Ok(TestSelectionOutcome { selection, skipped })
}

struct ValidatedCtestContext {
    cfg: CppConfig,
    build_dir: PathBuf,
    abs_build: PathBuf,
}

fn validate_ctest_context(
    project: &Project,
    targets: &[String],
    host: &Host,
    snapshots: &TestConfigSnapshots,
) -> Result<ValidatedCtestContext, PortError> {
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
    verify_mapping_targets(
        &project.root,
        &abs_build,
        &mappings,
        cfg.configuration.as_deref(),
    )?;
    Ok(ValidatedCtestContext {
        cfg,
        build_dir,
        abs_build,
    })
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
    let ctx = validate_ctest_context(project, targets, host, snapshots)?;
    let mappings = mapping::mappings_for_targets(&ctx.cfg, targets)?;
    let config = ctx.cfg.configuration.as_deref();
    let build_targets = mapping::unique_build_targets(&mappings)?;
    let unique_names = cmake::deduplicate_targets(targets)?;
    let regex = cmake::anchored_exact_regex(&unique_names);
    let cmake_program = resolve_cmake_program(&tool.command.program, host);
    let builds = build_targets
        .iter()
        .map(|target| {
            cmake::build_command(
                &cmake_program,
                &project.root,
                &ctx.build_dir,
                config,
                target,
            )
        })
        .collect();
    let inspect = vec![cmake::inspect_command(
        &tool.command.program,
        &project.root,
        &ctx.build_dir,
        config,
        &regex,
    )];
    Ok(TestPreparation::Ordered { builds, inspect })
}

/// Scans built artifacts across all selected targets after the initial CMake build pass and
/// returns a single coordinated targeted rebuild command (run through the application runner with
/// full project `[env]`) when ambiguous ancestor directory mutations are detected.
pub(crate) fn post_build_repairs_with_host(
    project: &Project,
    tool: &Tool,
    targets: &[String],
    host: &Host,
    snapshots: &TestConfigSnapshots,
) -> Result<Vec<Tool>, PortError> {
    if tool.name != "ctest" {
        return Ok(Vec::new());
    }
    let ctx = validate_ctest_context(project, targets, host, snapshots)?;
    let matched_inputs = snapshots.matched_inputs_snapshot(&project.root);
    let cmake_program = resolve_cmake_program(&tool.command.program, host);
    let project_env = env::resolve(&project.root, host).pairs();
    let (repairs, cached) = cmake::plan_post_build_repairs(&cmake::RepairScan {
        project_root: &project.root,
        abs_build: &ctx.abs_build,
        build_dir: &ctx.build_dir,
        cmake_program: &cmake_program,
        cfg: &ctx.cfg,
        configuration: ctx.cfg.configuration.as_deref(),
        targets,
        matched_inputs: &matched_inputs,
        project_env: &project_env,
    })?;
    snapshots.store_verification_cache(&project.root, &ctx.abs_build, cached);
    Ok(repairs)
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
    let ctx = validate_ctest_context(project, targets, host, snapshots)?;
    let inspect = inspect_outputs
        .first()
        .ok_or_else(|| PortError::new("missing ctest --show-only=json-v1 output"))?;
    let planned = decode_show_only_json(&inspect.stdout)?;
    let matched_inputs = snapshots.matched_inputs_snapshot(&project.root);
    let project_env = env::resolve(&project.root, host).pairs();
    let config = ctx.cfg.configuration.as_deref();
    let cached = snapshots.take_verification_cache(&project.root, &ctx.abs_build);
    let verified = cmake::verify_registrations_checked_with_cache(
        &cmake::RegistrationCheck {
            project_root: &project.root,
            abs_build: &ctx.abs_build,
            cfg: &ctx.cfg,
            configuration: config,
            targets,
            planned: &planned,
            matched_inputs: &matched_inputs,
            project_env: &project_env,
        },
        cached,
    )?;
    let regex = cmake::anchored_exact_regex(&verified);
    let junit_path = cmake::allocate_junit_path(&project.root)?;
    let finalized = cmake::run_command(
        &tool.command.program,
        &project.root,
        &ctx.build_dir,
        config,
        &regex,
        &junit_path,
    );
    Ok(vec![finalized])
}

fn verify_mapping_targets(
    project_root: &Path,
    abs_build: &Path,
    mappings: &[&crate::config::cpp::CppTestMapping],
    config: Option<&str>,
) -> Result<(), PortError> {
    let mut verified_pairs = std::collections::BTreeSet::new();
    for entry in mappings {
        let pair = (entry.target.as_str(), entry.executable.as_deref());
        if verified_pairs.insert(pair) {
            cmake::verify_configured_build_target(project_root, abs_build, pair.0, pair.1, config)?;
        }
    }
    Ok(())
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
    fn verification_cache_only_reuses_a_matching_build_once() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let build = root.join("build");
        let other = root.join("other");
        let snapshots = TestConfigSnapshots::default();
        let store = || {
            snapshots.store_verification_cache(
                root,
                &build,
                Some(cmake::PostBuildVerificationCache::default()),
            )
        };

        store();
        let matching = snapshots.take_verification_cache(root, &build);
        let consumed = snapshots.take_verification_cache(root, &build);
        store();
        let unrelated = snapshots.take_verification_cache(root, &other);
        store();
        snapshots.clear_verification_caches();
        let cleared = snapshots.take_verification_cache(root, &build);

        assert!(matching.is_some());
        assert!(consumed.is_none());
        assert!(unrelated.is_none());
        assert!(cleared.is_none());
    }

    #[test]
    fn test_role_cache_reloads_when_project_mapping_changes() {
        let (dir, project, _, _, host) = setup_selected_config_drift_dir("roles");
        let cache = TestRoleCache::default();
        let file = dir.join("src/check.cpp");
        let path = dir.join(".hookah.toml");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(&file, "").unwrap();
        let first = classify_with_cache(&project, &file, &host, &cache);
        std::fs::write(
            path,
            "[cpp]\ntests = 'ctest'\n[[cpp.test]]\ntest_sources = ['src/check.cpp']\ntarget = 'unit'\nnames = ['Check']\n",
        ).unwrap();

        let changed = classify_with_cache(&project, &file, &host, &cache);
        std::fs::remove_dir_all(dir).unwrap();

        assert_eq!((first, changed), (FileRole::Source, FileRole::Test));
    }

    #[test]
    fn cmake_resolution_uses_fallback_when_no_ctest_sibling_is_available() {
        let program = resolve_cmake_program("ctest", &empty_host());

        assert_eq!(program, "cmake");
    }

    #[test]
    fn cmake_resolution_prefers_the_executable_next_to_ctest() {
        let (dir, _, _, _, host) = setup_selected_config_drift_dir("cmake");
        let executable = dir.join(if cfg!(windows) { "cmake.exe" } else { "cmake" });
        std::fs::write(&executable, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        let found = resolve_cmake_program(&dir.join("ctest").to_string_lossy(), &host);
        std::fs::remove_dir_all(dir).unwrap();

        assert_eq!(Path::new(&found), executable);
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

    fn setup_selected_config_drift_dir(
        label: &str,
    ) -> (PathBuf, Project, Tool, TestConfigSnapshots, Host) {
        let dir = std::env::temp_dir().join(format!(
            "hookah-cpp-tests-drift-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("build")).unwrap();
        std::fs::write(
            dir.join(".hookah.toml"),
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
        (dir, proj, ctest, snapshots, host)
    }

    #[test]
    fn preparation_rejects_a_mapped_target_missing_from_the_build() {
        let (dir, proj, ctest, snapshots, host) = setup_selected_config_drift_dir("missing-target");
        std::fs::write(
            dir.join("build/CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Ninja\n",
        )
        .unwrap();
        std::fs::write(dir.join("build/build.ninja"), "build other: phony\n").unwrap();

        let result = prepare_tests_with_host(&proj, &ctest, &["A.Case".into()], &host, &snapshots);
        std::fs::remove_dir_all(dir).unwrap();

        assert!(
            matches!(result, Err(err) if err.message().contains("a_unit")
            && err.message().contains("not defined"))
        );
    }

    #[test]
    fn config_mutated_between_selection_and_preparation_is_rejected() {
        let (dir, proj, ctest, snapshots, host) = setup_selected_config_drift_dir("mutated");
        std::fs::write(
            dir.join(".hookah.toml"),
            "[cpp]\nbuild_dir = \"build\"\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"src/a.cpp\"]\ntarget = \"other_unit\"\nnames = [\"A.Case\"]\n",
        )
        .unwrap();

        let drifted = prepare_tests_with_host(&proj, &ctest, &["A.Case".into()], &host, &snapshots);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(drifted.unwrap_err().message().contains("changed"));
    }

    #[test]
    fn config_removed_between_selection_and_preparation_is_rejected() {
        let (dir, proj, ctest, snapshots, host) = setup_selected_config_drift_dir("removed");
        let _ = std::fs::remove_file(dir.join(".hookah.toml"));

        let removed = prepare_tests_with_host(&proj, &ctest, &["A.Case".into()], &host, &snapshots);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(removed.is_err());
    }

    fn build_many_test_mappings_toml(count: usize) -> String {
        let mut toml = String::from("[cpp]\ntests = \"ctest\"\n");
        for i in 0..count {
            toml.push_str(&format!(
                "[[cpp.test]]\nsources = [\"src/s{i}.cpp\"]\ntest_sources = [\"src/t{i}.cpp\"]\ntarget = \"u{i}\"\nnames = [\"N{i}\"]\n"
            ));
        }
        toml
    }

    #[test]
    fn test_role_cache_resolves_project_config_once_across_many_files() {
        let dir =
            std::env::temp_dir().join(format!("hookah-cpp-role-cache-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join(".hookah.toml"), build_many_test_mappings_toml(50)).unwrap();
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let cache = TestRoleCache::default();
        let host = empty_host();

        let roles: Vec<(FileRole, FileRole)> = (0..50)
            .map(|i| {
                (
                    classify_with_cache(&proj, &dir.join(format!("src/s{i}.cpp")), &host, &cache),
                    classify_with_cache(&proj, &dir.join(format!("src/t{i}.cpp")), &host, &cache),
                )
            })
            .collect();
        let count = cache.resolution_count();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            roles
                .iter()
                .all(|&(src, test)| src == FileRole::Source && test == FileRole::Test)
        );
        assert_eq!(count, 1);
    }
}
