//! C and C++ ecosystem adapter.
//!
//! Supports configured `clang-format`, `clang-tidy`, opt-in `clang -fsyntax-only` via a
//! validated `compile_commands.json`, and CMake/CTest execution behind an ordered build and
//! post-build registration barrier.

pub(crate) mod compilation;
mod detect;
pub(crate) mod output;
mod specialize;
pub(crate) mod tests;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hookah_application::error::PortError;
use hookah_application::ports::{
    BaselineTargets, ParseOutcome, ProcessOutput, TestSelectionOutcome, ToolchainDetector,
};
use hookah_domain::finding::Finding;
use hookah_domain::project::Project;
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::slop::ExternalSlopEngine;
use hookah_domain::toolchain::{
    MutationSelection, Specialization, TestPreparation, TestSelection, Tool, Toolchain,
};

use crate::config::cpp::CppConfig;
use crate::config::env::{self, Host};

use compilation::database::{
    BaselineTuSelection, CompilationDatabase, DatabaseDiscovery, canonical_key, locate_database,
};
use compilation::headers::{
    HeaderProbeCache, HeaderProbeContext, RequestProbeBudget, RequestProbeCache, TargetResolution,
    TidyProbeConfig, is_header, resolve_target,
};
use detect::{CLANG, CLANG_TIDY, path_dirs_from_host};

const BASELINE_TU_LIMIT: usize = 32;

/// C and C++ toolchain detector and output parser.
pub struct CppEcosystem {
    host: Arc<Host>,
    snapshots: tests::TestConfigSnapshots,
    role_cache: tests::TestRoleCache,
    aliases: specialize::TargetAliasCache,
    probe_cache: HeaderProbeCache,
    tidy_configs: specialize::TidyConfigCache,
    request_probes: RequestProbeCache,
    request_tidy_failures: specialize::RequestTidyFailureCache,
    request_budget: RequestProbeBudget,
}

impl std::fmt::Debug for CppEcosystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CppEcosystem").finish_non_exhaustive()
    }
}

impl Default for CppEcosystem {
    fn default() -> Self {
        Self::new()
    }
}

impl CppEcosystem {
    /// Creates a new C/C++ ecosystem adapter using the current process environment.
    pub fn new() -> Self {
        Self::with_host(Arc::new(Host::from_process()))
    }

    /// Creates a new C/C++ ecosystem adapter sharing `host` for layered config and `PATH`.
    pub fn with_host(host: Arc<Host>) -> Self {
        Self {
            host,
            snapshots: tests::TestConfigSnapshots::default(),
            role_cache: tests::TestRoleCache::default(),
            aliases: specialize::TargetAliasCache::default(),
            probe_cache: HeaderProbeCache::default(),
            tidy_configs: specialize::TidyConfigCache::default(),
            request_probes: RequestProbeCache::default(),
            request_tidy_failures: specialize::RequestTidyFailureCache::default(),
            request_budget: RequestProbeBudget::default(),
        }
    }

    /// Clears request-local compiler probe, `clang-tidy --dump-config` failure, and shared lazy
    /// deadline caches while retaining verified cross-request caches.
    pub(crate) fn clear_request_caches(&self) {
        self.request_probes.clear();
        self.request_tidy_failures.clear();
        self.request_budget.clear();
    }

    /// Returns bounded baseline targets while sharing this adapter's include-trace probe cache so
    /// subsequent baseline specialization reuses verified `-E -H` evidence.
    pub(crate) fn baseline_targets(&self, project: &Project, tool: &Tool) -> Vec<String> {
        self.baseline_targets_with_coverage(project, tool).targets
    }

    /// Returns bounded baseline targets alongside whether header discovery completed without
    /// inconclusive probes (timeouts, non-zero exit, or unreplayable configuration).
    pub(crate) fn baseline_targets_with_coverage(
        &self,
        project: &Project,
        tool: &Tool,
    ) -> BaselineTargets {
        Self::baseline_targets_inner(
            project,
            tool,
            &self.host,
            specialize::CppCaches {
                aliases: Some(&self.aliases),
                probe_cache: Some(&self.probe_cache),
                tidy_configs: Some(&self.tidy_configs),
                request_probes: Some(&self.request_probes),
                request_tidy_failures: Some(&self.request_tidy_failures),
                request_budget: None,
            },
        )
    }

    /// Returns bounded project-relative TUs (plus uniquely resolvable project headers for
    /// `clang-tidy`) from a validated `compile_commands.json` for baseline checks, or filtered
    /// supported files for `polyscan`. Never returns `.`; returns empty when no valid DB exists
    /// or TU count exceeds the limit (which marks the check kind uncovered in baseline).
    pub(crate) fn baseline_targets_with_host(
        project: &Project,
        tool: &Tool,
        host: &Host,
    ) -> Vec<String> {
        Self::baseline_targets_inner(project, tool, host, specialize::CppCaches::default()).targets
    }

    fn baseline_targets_inner(
        project: &Project,
        tool: &Tool,
        host: &Host,
        caches: specialize::CppCaches<'_>,
    ) -> BaselineTargets {
        if tool.name == ExternalSlopEngine::Polyscan.name() {
            let (cfg, _) = env::resolve_cpp(&project.root, host);
            return BaselineTargets {
                targets: discover_polyscan_cpp_files(&project.root, &cfg),
                incomplete: false,
            };
        }
        if !matches!(tool.name.as_str(), CLANG_TIDY | CLANG) {
            return BaselineTargets {
                targets: Vec::new(),
                incomplete: false,
            };
        }
        let (cfg, _) = env::resolve_cpp(&project.root, host);
        let DatabaseDiscovery::Found(loc) = locate_database(&project.root, &cfg) else {
            return BaselineTargets {
                targets: Vec::new(),
                incomplete: false,
            };
        };
        let Ok(db) = CompilationDatabase::load(&loc) else {
            return BaselineTargets {
                targets: Vec::new(),
                incomplete: false,
            };
        };
        let BaselineTuSelection::Complete(mut tus) =
            db.select_project_tus(&project.root, BASELINE_TU_LIMIT)
        else {
            return BaselineTargets {
                targets: Vec::new(),
                incomplete: false,
            };
        };
        let mut incomplete = false;
        if tool.name == CLANG_TIDY && !tus.is_empty() {
            let path_dirs = path_dirs_from_host(host);
            let local_tidy_failures = specialize::RequestTidyFailureCache::default();
            let request_tidy_failures =
                caches.request_tidy_failures.unwrap_or(&local_tidy_failures);
            let probe = HeaderProbeContext::for_baseline(
                &project.root,
                host,
                &path_dirs,
                &tool.command.env,
                tool.command.timeout,
                caches.probe_cache,
            )
            .with_request_cache(caches.request_probes)
            .with_tidy_config(TidyProbeConfig {
                tool,
                cache: caches.tidy_configs,
                request_failures: Some(request_tidy_failures),
            });
            incomplete =
                append_resolvable_project_headers(&project.root, &cfg, &db, &probe, &mut tus);
        }
        BaselineTargets {
            targets: tus,
            incomplete,
        }
    }
}

fn append_resolvable_project_headers(
    root: &Path,
    cfg: &CppConfig,
    db: &CompilationDatabase,
    probe: &HeaderProbeContext<'_>,
    targets: &mut Vec<String>,
) -> bool {
    let tu_keys: BTreeSet<PathBuf> = targets
        .iter()
        .map(|rel| canonical_key(&root.join(rel)))
        .collect();
    let excluded = excluded_build_key(root, cfg);
    let mut incomplete = false;
    for rel in discover_project_files(root, excluded.as_deref(), false) {
        if !is_header(Path::new(&rel)) || targets.contains(&rel) {
            continue;
        }
        if probe.is_budget_exhausted() {
            incomplete = true;
            break;
        }
        match resolve_target(root, &rel, cfg, db, probe) {
            TargetResolution::Resolved(resolved) if resolved.uncertified_probe => {
                incomplete = true;
                break;
            }
            TargetResolution::Resolved(resolved)
                if tu_keys.contains(&canonical_key(&resolved.tu_path)) =>
            {
                targets.push(rel);
            }
            TargetResolution::Inconclusive(_) => {
                incomplete = true;
                break;
            }
            TargetResolution::Resolved(_) | TargetResolution::Uncovered(_) => {}
        }
    }
    incomplete
}

/// Returns `true` when `path` belongs to the C/C++ ecosystem AND is supported by Polyscan.
pub(crate) fn is_polyscan_cpp_file(path: &Path) -> bool {
    hookah_domain::project::Ecosystem::Cpp.can_check(path)
        && ExternalSlopEngine::Polyscan.supports_file(path)
}

fn discover_polyscan_cpp_files(root: &Path, cfg: &CppConfig) -> Vec<String> {
    let excluded = excluded_build_key(root, cfg);
    discover_project_files(root, excluded.as_deref(), true)
        .into_iter()
        .filter(|rel| is_polyscan_cpp_file(Path::new(rel)))
        .collect()
}

pub(crate) fn excluded_build_key(root: &Path, cfg: &CppConfig) -> Option<PathBuf> {
    let build = cfg.build_dir.as_deref()?;
    let root_key = canonical_key(root);
    let build_key = canonical_key(&root.join(build));
    (build_key != root_key && build_key.starts_with(&root_key)).then_some(build_key)
}

/// Returns `true` when `dir` directly contains any validated project manifest recognized by
/// [`crate::fs::FsLocator`] (including `CMakeLists.txt` / `meson.build` with `project(...)` and
/// standalone `.hookah.toml` with a `[cpp]` section).
pub(crate) fn is_nested_project_dir(dir: &Path) -> bool {
    !crate::fs::manifest::manifests_in(dir).is_empty()
}

fn discover_project_files(
    root: &Path,
    excluded_build: Option<&Path>,
    respect_nested_projects: bool,
) -> Vec<String> {
    let mut files = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel_dir) = stack.pop() {
        let abs_dir = root.join(&rel_dir);
        let Ok(entries) = fs::read_dir(&abs_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let child_rel = rel_dir.join(&name);
            if ft.is_dir() {
                if is_skipped_dir(&name_str) {
                    continue;
                }
                if excluded_build.is_some_and(|ex| canonical_key(&entry.path()) == ex) {
                    continue;
                }
                if respect_nested_projects && is_nested_project_dir(&entry.path()) {
                    continue;
                }
                stack.push(child_rel);
            } else if ft.is_file() {
                files.push(child_rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    files.sort();
    files
}

fn is_skipped_dir(name: &str) -> bool {
    name.starts_with('.')
        || name.starts_with("cmake-build-")
        || matches!(
            name,
            "build" | "CMakeFiles" | "_deps" | "node_modules" | "target" | "vendor" | "dist"
        )
}

impl ToolchainDetector for CppEcosystem {
    fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
        Ok(detect::detect_with_host(project, &self.host))
    }

    fn classify(&self, project: &Project, file: &Path, _changed: &ChangedLines) -> FileRole {
        tests::classify_with_cache(project, file, &self.host, &self.role_cache)
    }

    fn select_tests(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelection, PortError> {
        tests::select_tests_with_host(project, changed, &self.host, &self.snapshots)
    }

    fn select_tests_with_coverage(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelectionOutcome, PortError> {
        tests::select_tests_with_coverage_and_host(project, changed, &self.host, &self.snapshots)
    }

    fn baseline_targets(&self, project: &Project, tool: &Tool) -> Vec<String> {
        self.baseline_targets(project, tool)
    }

    fn baseline_targets_with_coverage(&self, project: &Project, tool: &Tool) -> BaselineTargets {
        self.baseline_targets_with_coverage(project, tool)
    }

    fn select_mutants(
        &self,
        _project: &Project,
        _changed_tests: &[PathBuf],
        _changed_sources: &[PathBuf],
    ) -> MutationSelection {
        MutationSelection::None
    }

    fn specialize(&self, project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
        self.specialize_with_coverage(project, tool, targets)
            .commands
            .into_iter()
            .map(|item| item.tool)
            .collect()
    }

    fn specialize_with_coverage(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Specialization {
        specialize::specialize_with_coverage(
            project,
            &self.host,
            tool,
            targets,
            specialize::CppCaches {
                aliases: Some(&self.aliases),
                probe_cache: Some(&self.probe_cache),
                tidy_configs: Some(&self.tidy_configs),
                request_probes: Some(&self.request_probes),
                request_tidy_failures: Some(&self.request_tidy_failures),
                request_budget: Some(&self.request_budget),
            },
        )
    }

    fn begin_request(&self) {
        self.clear_request_caches();
    }

    fn prepare_tests(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Result<TestPreparation, PortError> {
        tests::prepare_tests_with_host(project, tool, targets, &self.host, &self.snapshots)
    }

    fn finalize_tests(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
        inspect_outputs: &[ProcessOutput],
    ) -> Result<Vec<Tool>, PortError> {
        tests::finalize_tests_with_host(
            project,
            tool,
            targets,
            inspect_outputs,
            &self.host,
            &self.snapshots,
        )
    }

    fn parse(
        &self,
        project: &Project,
        tool: &Tool,
        output: &ProcessOutput,
    ) -> Result<Vec<Finding>, PortError> {
        output::parse_with_host(
            project,
            tool,
            output,
            &self.host,
            Some(&self.snapshots),
            Some(&self.aliases),
        )
    }

    fn parse_with_coverage(
        &self,
        project: &Project,
        tool: &Tool,
        output: &ProcessOutput,
    ) -> Result<ParseOutcome, PortError> {
        output::parse_with_coverage_and_host(
            project,
            tool,
            output,
            &self.host,
            Some(&self.snapshots),
            Some(&self.aliases),
        )
    }

    fn cleanup_tool(&self, project: &Project, tool: &Tool) {
        if tool.name == detect::CTEST {
            output::ctest::cleanup_junit_file(&project.root, tool);
        } else if tool.name == detect::CLANG_TIDY {
            specialize::cleanup_tidy_db(&project.root, tool);
            self.aliases.clear_for_tool(tool);
        } else if tool.name == detect::CLANG {
            self.aliases.clear_for_tool(tool);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod unit_tests {
    use hookah_domain::project::Ecosystem;

    use crate::ecosystems::testing::abs;

    use super::*;

    #[test]
    fn select_mutants_always_returns_none() {
        let eco = CppEcosystem::new();
        let proj = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };

        let mutants = eco.select_mutants(
            &proj,
            &[abs("/ws/proj/tests/foo_test.cpp")],
            &[abs("/ws/proj/src/foo.cpp")],
        );

        assert_eq!(mutants, MutationSelection::None);
    }

    #[test]
    fn classify_recognizes_conservative_cpp_test_names_and_directories() {
        let eco = CppEcosystem::new();
        let proj = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let changed = ChangedLines::All;

        let test_roles = (
            eco.classify(&proj, &abs("/ws/proj/tests/foo.cpp"), &changed),
            eco.classify(&proj, &abs("/ws/proj/test/bar.c"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/foo_test.cpp"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/foo_tests.cc"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/test_foo.c"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/FooTest.cxx"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/FooTests.hpp"), &changed),
        );
        let source_roles = (
            eco.classify(&proj, &abs("/ws/proj/src/foo.cpp"), &changed),
            eco.classify(&proj, &abs("/ws/proj/include/foo.hpp"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/contest.cpp"), &changed),
        );

        assert_eq!(
            test_roles,
            (
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
            )
        );
        assert_eq!(
            source_roles,
            (FileRole::Source, FileRole::Source, FileRole::Source)
        );
    }

    #[test]
    fn baseline_targets_returns_tus_only_for_semantic_cpp_tools_and_filters_polyscan_files() {
        let dir = std::env::temp_dir().join(format!("hookah-cpp-mod-{}", std::process::id()));
        let build = dir.join("build");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(&build).unwrap();
        let src = dir.join("src/a.cpp");
        std::fs::write(&src, "int a() { return 0; }\n").unwrap();
        std::fs::write(dir.join("src/c_file.c"), "int c(void) { return 0; }\n").unwrap();
        std::fs::write(
            dir.join("src/tpl.tpp"),
            "template<class T> T id(T x) { return x; }\n",
        )
        .unwrap();
        std::fs::write(
            build.join("compile_commands.json"),
            serde_json::json!([{
                "directory": build.to_string_lossy(),
                "file": src.to_string_lossy(),
                "arguments": ["clang++", src.to_string_lossy()],
            }])
            .to_string(),
        )
        .unwrap();
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let host = Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        };
        let fmt = Tool {
            name: "clang-format".into(),
            kind: hookah_domain::toolchain::CheckKind::Format,
            command: hookah_domain::toolchain::CommandSpec::new(
                "clang-format",
                vec![],
                &dir,
                std::time::Duration::from_secs(10),
            ),
        };
        let tidy = Tool {
            name: CLANG_TIDY.into(),
            kind: hookah_domain::toolchain::CheckKind::Lint,
            command: hookah_domain::toolchain::CommandSpec::new(
                "clang-tidy",
                vec![],
                &dir,
                std::time::Duration::from_secs(10),
            ),
        };
        let poly = Tool {
            name: "polyscan".into(),
            kind: hookah_domain::toolchain::CheckKind::Slop,
            command: hookah_domain::toolchain::CommandSpec::new(
                "polyscan",
                vec![],
                &dir,
                std::time::Duration::from_secs(10),
            ),
        };

        let fmt_targets = CppEcosystem::baseline_targets_with_host(&proj, &fmt, &host);
        let tidy_targets = CppEcosystem::baseline_targets_with_host(&proj, &tidy, &host);
        let poly_targets = CppEcosystem::baseline_targets_with_host(&proj, &poly, &host);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(fmt_targets.is_empty());
        assert_eq!(tidy_targets, vec!["src/a.cpp"]);
        assert_eq!(poly_targets, vec!["src/a.cpp"]);
    }
}
