//! Baseline target discovery for C/C++ semantic tools (`clang-tidy`, `clang`) and Polyscan.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use hookah_application::ports::BaselineTargets;
use hookah_domain::project::Project;
use hookah_domain::slop::ExternalSlopEngine;
use hookah_domain::toolchain::Tool;

use crate::config::cpp::CppConfig;
use crate::config::env::{self, Host};

use super::compilation::database::{
    BaselineTuSelection, CompilationDatabase, DatabaseDiscovery, canonical_key, locate_database,
};
use super::compilation::headers::{
    HeaderProbeContext, TargetResolution, TidyProbeConfig, is_header, resolve_target,
};
use super::detect::{CLANG, CLANG_TIDY, path_dirs_from_host};
use super::specialize;

const BASELINE_TU_LIMIT: usize = 32;

pub(super) fn baseline_targets_inner(
    project: &Project,
    tool: &Tool,
    host: &Host,
    caches: specialize::CppCaches<'_>,
) -> BaselineTargets {
    let empty = BaselineTargets {
        targets: Vec::new(),
        incomplete: false,
    };
    let (cfg, _) = env::resolve_cpp(&project.root, host);
    if tool.name == ExternalSlopEngine::Polyscan.name() {
        return BaselineTargets {
            targets: discover_polyscan_cpp_files(&project.root, &cfg),
            incomplete: false,
        };
    }
    if !matches!(tool.name.as_str(), CLANG_TIDY | CLANG) {
        return empty;
    }
    let DatabaseDiscovery::Found(loc) = locate_database(&project.root, &cfg) else {
        return empty;
    };
    let Ok(db) = CompilationDatabase::load(&loc) else {
        return empty;
    };
    let BaselineTuSelection::Complete(mut tus) =
        db.select_project_tus(&project.root, BASELINE_TU_LIMIT)
    else {
        return empty;
    };
    let incomplete = if tool.name == CLANG_TIDY && !tus.is_empty() {
        let path_dirs = path_dirs_from_host(host);
        let local_failures = specialize::RequestTidyFailureCache::default();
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
            request_failures: Some(caches.request_tidy_failures.unwrap_or(&local_failures)),
        });
        append_resolvable_project_headers(&project.root, &cfg, &db, &probe, &mut tus)
    } else {
        false
    };
    BaselineTargets {
        targets: tus,
        incomplete,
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
    for rel in discover_project_files(root, excluded.as_deref(), false) {
        if !is_header(Path::new(&rel)) || targets.contains(&rel) {
            continue;
        }
        if probe.is_budget_exhausted() {
            return true;
        }
        if !resolve_baseline_header(root, &rel, cfg, db, probe, (&tu_keys, targets)) {
            return true;
        }
    }
    false
}

fn resolve_baseline_header(
    root: &Path,
    rel: &str,
    cfg: &CppConfig,
    db: &CompilationDatabase,
    probe: &HeaderProbeContext<'_>,
    state: (&BTreeSet<PathBuf>, &mut Vec<String>),
) -> bool {
    let (tu_keys, targets) = state;
    match resolve_target(root, rel, cfg, db, probe) {
        TargetResolution::Inconclusive(_) => false,
        TargetResolution::Resolved(res) if res.uncertified_probe => false,
        TargetResolution::Resolved(res) => {
            if tu_keys.contains(&canonical_key(&res.tu_path)) {
                targets.push(rel.to_owned());
            }
            true
        }
        TargetResolution::Uncovered(_) => true,
    }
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
                if !should_skip_project_dir(
                    &name_str,
                    &entry.path(),
                    excluded_build,
                    respect_nested_projects,
                ) {
                    stack.push(child_rel);
                }
            } else if ft.is_file() {
                files.push(child_rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    files.sort();
    files
}

fn should_skip_project_dir(
    name: &str,
    path: &Path,
    excluded_build: Option<&Path>,
    respect_nested_projects: bool,
) -> bool {
    is_skipped_dir(name)
        || excluded_build.is_some_and(|ex| canonical_key(path) == ex)
        || (respect_nested_projects && is_nested_project_dir(path))
}

fn is_skipped_dir(name: &str) -> bool {
    name.starts_with('.')
        || name.starts_with("cmake-build-")
        || matches!(
            name,
            "build" | "CMakeFiles" | "_deps" | "node_modules" | "target" | "vendor" | "dist"
        )
}
