//! Single-file and translation-unit specialization for C/C++ tools.
//!
//! Groups `clang-tidy` and `clang -fsyntax-only` requests by translation unit, validates sole
//! positional inputs for both semantic tools, materializes normalized compilation databases when
//! rows use relative directories, merges header filters per TU (preserving `.clang-tidy`
//! `HeaderFilterRegex` semantics), tracks exact per-command target coverage and uncovered skip
//! reasons, and mirrors native `clang-format`'s nearest-file relative-path `.clang-format-ignore`
//! rules.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hookah_application::ports::CheckRunner;
use hookah_domain::project::Project;
use hookah_domain::slop::ExternalSlopEngine;
use hookah_domain::toolchain::{
    Arg, CheckKind, CommandSpec, SkippedTargets, Specialization, SpecializedTool, Tool,
};

use crate::config::cpp::CppConfig;
use crate::config::env::{self, Host};
use crate::ecosystems::output::normalize;
use crate::process::ProcessRunner;
use crate::store::cache_dir::project_cache_dir;

use super::compilation::database::{
    CandidateEntry, CompilationDatabase, CompileEntry, LookupResult, canonical_key, join_entry_path,
};
use super::compilation::driver::{
    build_syntax_command, has_unsafe_flags, resolve_clang_driver, validate_sole_input,
};
use super::compilation::headers::{
    HeaderProbeCache, HeaderProbeContext, ProbeBudget, RequestProbeBudget, RequestProbeCache,
    TargetResolution, TidyProbeConfig, resolve_target,
};
use super::detect::{
    CLANG, CLANG_FORMAT, CLANG_TIDY, CTEST, ValidatedDb, find_on_path, path_dirs_from_host,
    resolve_valid_database,
};

const TIDY_TEMP_DIR_PREFIX: &str = "tidy-db-";
const DUMP_CONFIG_TIMEOUT: Duration = Duration::from_secs(2);

/// Controls whether parsed `clang-tidy` diagnostics are kept verbatim or post-filtered under an
/// empty effective project `HeaderFilterRegex`. When `OnlyCoveredAndTu` is active,
/// `specialize_tidy` passes the merged selected-header regex (`--header-filter=<merged>`), while
/// output parsing drops advisory warnings outside the TU and covered headers, preserves genuine
/// compiler errors, and counts excluded `-warnings-as-errors` diagnostics to explain non-zero
/// exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TidyHeaderFilterMode {
    #[default]
    Passthrough,
    OnlyCoveredAndTu,
}

/// Per-invocation alias attribution, post-parse header filtering policy, and uncertified-probe
/// header list for a specialized TU.
#[derive(Debug, Clone, Default)]
pub(crate) struct TargetRunContext {
    pub(crate) aliases: Vec<(PathBuf, PathBuf)>,
    pub(crate) filter_mode: TidyHeaderFilterMode,
    pub(crate) uncertified_targets: Vec<String>,
}

/// Maps each specialized TU invocation's canonical TU key to the canonical-path -> project-relative
/// target identities it covers, so diagnostics reported on symlink aliases (such as `alias.cpp` ->
/// `a.cpp`) or transitive header spellings are attributed back to the selected project-relative
/// path before changed-line filtering.
#[derive(Default)]
pub(crate) struct TargetAliasCache {
    by_tu: Mutex<BTreeMap<PathBuf, TargetRunContext>>,
}

impl TargetAliasCache {
    pub(crate) fn record(
        &self,
        project_root: &Path,
        tu_path: &Path,
        covered: &[String],
        filter_mode: TidyHeaderFilterMode,
        uncertified_targets: Vec<String>,
    ) {
        let mut pairs: Vec<(PathBuf, PathBuf)> = covered
            .iter()
            .map(|rel| {
                (
                    canonical_key(&project_root.join(rel)),
                    normalize(Path::new(rel)),
                )
            })
            .collect();
        let tu_key = canonical_key(tu_path);
        if !pairs.iter().any(|(key, _)| key == &tu_key) {
            let tu_rel = tu_path
                .strip_prefix(project_root)
                .map(normalize)
                .unwrap_or_else(|_| normalize(tu_path));
            pairs.push((tu_key.clone(), tu_rel));
        }
        let mut guard = self
            .by_tu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            tu_key,
            TargetRunContext {
                aliases: pairs,
                filter_mode,
                uncertified_targets,
            },
        );
    }

    pub(crate) fn lookup_for_tool(&self, tool: &Tool) -> TargetRunContext {
        let Some(tu) = tu_path_from_tool(tool) else {
            return TargetRunContext::default();
        };
        let guard = self
            .by_tu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&canonical_key(&tu)).cloned().unwrap_or_default()
    }

    pub(crate) fn clear_for_tool(&self, tool: &Tool) {
        let Some(tu) = tu_path_from_tool(tool) else {
            return;
        };
        let mut guard = self
            .by_tu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&canonical_key(&tu));
    }
}

type ConfigStamps = Vec<(PathBuf, Option<(SystemTime, u64)>)>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TidyConfigKey {
    tu_dir: PathBuf,
    program: String,
    stamps: ConfigStamps,
    effective_env: Vec<(String, String)>,
}

/// Effective `HeaderFilterRegex` computed by `clang-tidy --dump-config` for a TU directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffectiveHeaderFilter {
    All,
    Empty,
    Custom(String),
}

/// Effective `clang-tidy` configuration resolved for a TU directory via `--dump-config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EffectiveTidyConfig {
    pub(crate) header_filter: EffectiveHeaderFilter,
    pub(crate) extra_args_before: Vec<String>,
    pub(crate) extra_args: Vec<String>,
    pub(crate) raw_fingerprint: Option<String>,
}

/// Caches **verified** `clang-tidy --dump-config` successes (`HeaderFilterRegex`,
/// `ExtraArgsBefore`, `ExtraArgs`) per TU directory, program, `.clang-tidy` file stamps, and
/// effective environment. Failed or timed-out lookups are NEVER stored here so distinct edit
/// requests retry cleanly on a fresh budget.
#[derive(Default)]
pub(crate) struct TidyConfigCache {
    by_key: Mutex<BTreeMap<TidyConfigKey, EffectiveTidyConfig>>,
}

impl TidyConfigCache {
    fn get(&self, key: &TidyConfigKey) -> Option<EffectiveTidyConfig> {
        let guard = self
            .by_key
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(key).cloned()
    }

    fn insert(&self, key: TidyConfigKey, value: EffectiveTidyConfig) {
        let mut guard = self
            .by_key
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key, value);
    }
}

/// Request-local cache for failed or timed-out `clang-tidy --dump-config` queries, cleared at the
/// start of every new logical check request.
#[derive(Default)]
pub(crate) struct RequestTidyFailureCache {
    by_key: Mutex<BTreeMap<TidyConfigKey, String>>,
}

impl RequestTidyFailureCache {
    pub(crate) fn clear(&self) {
        let mut guard = self
            .by_key
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }

    fn get(&self, key: &TidyConfigKey) -> Option<String> {
        let guard = self
            .by_key
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(key).cloned()
    }

    fn insert(&self, key: TidyConfigKey, reason: String) {
        let mut guard = self
            .by_key
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key, reason);
    }
}

/// Shared and request-local C/C++ specialization caches bundled for clean plumbing.
#[derive(Default, Clone, Copy)]
pub(crate) struct CppCaches<'a> {
    pub(crate) aliases: Option<&'a TargetAliasCache>,
    pub(crate) probe_cache: Option<&'a HeaderProbeCache>,
    pub(crate) tidy_configs: Option<&'a TidyConfigCache>,
    pub(crate) request_probes: Option<&'a RequestProbeCache>,
    pub(crate) request_tidy_failures: Option<&'a RequestTidyFailureCache>,
    pub(crate) request_budget: Option<&'a RequestProbeBudget>,
}

pub(crate) fn tu_path_from_tool(tool: &Tool) -> Option<PathBuf> {
    let args = &tool.command.args;
    let last = match args.last()? {
        Arg::Literal(path) if !path.is_empty() => path.as_str(),
        _ => return None,
    };
    let preceded_by_double_dash =
        args.len() >= 2 && matches!(&args[args.len() - 2], Arg::Literal(flag) if flag == "--");
    if !preceded_by_double_dash && last.starts_with('-') {
        return None;
    }
    Some(join_entry_path(&tool.command.cwd, last))
}

/// Specializes `tool` for project-relative `targets`, carrying covered scopes and skip reasons.
/// External slop analyzers (`polyscan`) only receive explicitly supported C++ files (suppressing
/// invocation when empty). Bare `ctest` is never allowed to bypass the ordered test barrier via
/// direct specialization.
pub(crate) fn specialize_with_coverage(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    caches: CppCaches<'_>,
) -> Specialization {
    match (tool.name.as_str(), tool.kind) {
        (CLANG_FORMAT, CheckKind::Format) => specialize_format(project, tool, targets),
        (CLANG_TIDY, CheckKind::Lint) => specialize_tidy(project, host, tool, targets, caches),
        (CLANG, CheckKind::Typecheck) => specialize_clang(project, host, tool, targets, caches),
        (CTEST, CheckKind::Test) => all_skipped(
            targets,
            "ctest requires the ordered build and registration barrier".into(),
        ),
        (name, CheckKind::Slop) if name == ExternalSlopEngine::Polyscan.name() => {
            specialize_polyscan(project, host, tool, targets)
        }
        _ => Specialization {
            commands: vec![SpecializedTool {
                tool: tool.clone(),
                covered: targets.to_vec(),
            }],
            skipped: Vec::new(),
        },
    }
}

/// Removes any temporary normalized `compile_commands.json` directory created for `clang-tidy`
/// inside Hookah's project cache directory.
pub(crate) fn cleanup_tidy_db(project_root: &Path, tool: &Tool) {
    let Some(db_dir) = tidy_db_dir_from_args(&tool.command.args) else {
        return;
    };
    let Some(name) = db_dir.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if !name.starts_with(TIDY_TEMP_DIR_PREFIX) {
        return;
    }
    if let Ok(cache_dir) = project_cache_dir(project_root) {
        let cache_key = canonical_key(&cache_dir);
        let dir_key = canonical_key(&db_dir);
        if dir_key.starts_with(&cache_key) && dir_key != cache_key {
            let _ = fs::remove_dir_all(&db_dir);
        }
    }
}

fn tidy_db_dir_from_args(args: &[Arg]) -> Option<PathBuf> {
    for pair in args.windows(2) {
        if let [Arg::Literal(flag), Arg::Literal(dir)] = pair
            && flag == "-p"
        {
            return Some(PathBuf::from(dir));
        }
    }
    None
}

fn specialize_polyscan(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
) -> Specialization {
    let (cfg, _) = env::resolve_cpp(&project.root, host);
    let excluded = super::excluded_build_key(&project.root, &cfg);
    let mut nested_exclusions: BTreeMap<PathBuf, Option<PathBuf>> = BTreeMap::new();
    let supported: Vec<String> = targets
        .iter()
        .filter(|rel| {
            let path = Path::new(rel.as_str());
            if *rel == "." || !super::is_polyscan_cpp_file(path) {
                return false;
            }
            let abs = project.root.join(path);
            let key = canonical_key(&abs);
            if excluded.as_deref().is_some_and(|ex| key.starts_with(ex)) {
                return false;
            }
            !is_excluded_by_nested_cpp_project(
                &project.root,
                &abs,
                &key,
                host,
                &mut nested_exclusions,
            )
        })
        .cloned()
        .collect();
    if supported.is_empty() {
        return Specialization::default();
    }
    let mut args = Vec::new();
    for arg in &tool.command.args {
        match arg {
            Arg::Targets | Arg::EditTargets => {
                args.extend(supported.iter().cloned().map(Arg::Literal));
            }
            other => args.push(other.clone()),
        }
    }
    Specialization {
        commands: vec![SpecializedTool {
            tool: literal_tool(tool, &project.root, args),
            covered: supported,
        }],
        skipped: Vec::new(),
    }
}

fn is_excluded_by_nested_cpp_project(
    project_root: &Path,
    abs_file: &Path,
    file_key: &Path,
    host: &Host,
    cache: &mut BTreeMap<PathBuf, Option<PathBuf>>,
) -> bool {
    let root_key = canonical_key(project_root);
    let Some(parent) = abs_file.parent() else {
        return false;
    };
    for ancestor in parent.ancestors() {
        let anc_key = canonical_key(ancestor);
        if anc_key == root_key || !anc_key.starts_with(&root_key) {
            break;
        }
        if !super::is_nested_project_dir(ancestor) {
            continue;
        }
        let child_ex = cache.entry(anc_key).or_insert_with(|| {
            let (child_cfg, _) = env::resolve_cpp(ancestor, host);
            super::excluded_build_key(ancestor, &child_cfg)
        });
        return child_ex
            .as_deref()
            .is_some_and(|ex| file_key.starts_with(ex));
    }
    false
}

fn specialize_format(project: &Project, tool: &Tool, targets: &[String]) -> Specialization {
    let mut commands = Vec::new();
    let mut seen = BTreeSet::new();
    for target in targets {
        let rel = normalize(Path::new(target))
            .to_string_lossy()
            .replace('\\', "/");
        if rel.is_empty() || !seen.insert(rel.clone()) {
            continue;
        }
        if is_format_ignored(&project.root, &rel) {
            continue;
        }
        let abs = project.root.join(target);
        let args = vec![
            Arg::Literal("-i".into()),
            Arg::Literal("--style=file".into()),
            Arg::Literal("--fallback-style=none".into()),
            Arg::Literal(abs.to_string_lossy().into_owned()),
        ];
        commands.push(SpecializedTool {
            tool: literal_tool(tool, &project.root, args),
            covered: vec![target.clone()],
        });
    }
    Specialization {
        commands,
        skipped: Vec::new(),
    }
}

fn literal_tool(tool: &Tool, cwd: &Path, args: Vec<Arg>) -> Tool {
    let mut specialized = tool.clone();
    specialized.command = CommandSpec::new(
        tool.command.program.clone(),
        args,
        cwd,
        tool.command.timeout,
    )
    .with_env(tool.command.env.clone());
    specialized
}

struct TidyGroup {
    tu_path: PathBuf,
    entry_dir: PathBuf,
    entry: CompileEntry,
    spellings: Vec<PathBuf>,
    covered: Vec<String>,
    header_filters: BTreeSet<String>,
    uncertified_targets: Vec<String>,
}

struct TidyServices<'a> {
    caches: CppCaches<'a>,
    probe_runner: Option<&'a dyn CheckRunner>,
}

fn specialize_tidy(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    caches: CppCaches<'_>,
) -> Specialization {
    let services = TidyServices {
        caches,
        probe_runner: None,
    };
    specialize_tidy_with_services(project, host, tool, targets, &services)
}

fn specialize_tidy_with_services(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    services: &TidyServices<'_>,
) -> Specialization {
    if targets.is_empty() {
        return Specialization::default();
    }
    let (cfg, db) = match load_cfg_and_db(&project.root, host) {
        Ok(pair) => pair,
        Err(reason) => return all_skipped(targets, reason),
    };
    let path_dirs = path_dirs_from_host(host);
    let local_tidy_failures = RequestTidyFailureCache::default();
    let request_tidy_failures = services
        .caches
        .request_tidy_failures
        .unwrap_or(&local_tidy_failures);
    let mut probe = HeaderProbeContext::new(
        &project.root,
        host,
        &path_dirs,
        &tool.command.env,
        tool.command.timeout,
        services.caches.probe_cache,
    )
    .with_request_cache(services.caches.request_probes)
    .with_request_budget(services.caches.request_budget)
    .with_tidy_config(TidyProbeConfig {
        tool,
        cache: services.caches.tidy_configs,
        request_failures: Some(request_tidy_failures),
    });
    if let Some(runner) = services.probe_runner {
        probe = probe.with_runner(runner);
    }
    let mut groups: Vec<TidyGroup> = Vec::new();
    let mut index_by_tu: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut skipped = Vec::new();

    for target in targets {
        let resolved = match resolve_target(&project.root, target, &cfg, &db, &probe) {
            TargetResolution::Resolved(res) => res,
            TargetResolution::Uncovered(reason) | TargetResolution::Inconclusive(reason) => {
                push_skipped(&mut skipped, target.clone(), reason);
                continue;
            }
        };
        let Some(CandidateEntry::Unique { entry, spellings }) =
            db.lookup_with_spellings(&resolved.tu_path)
        else {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} has no unique entry in compile_commands.json"),
            );
            continue;
        };
        if has_unsafe_flags(&entry.arguments) {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} uses disallowed compiler flags in compile_commands.json"),
            );
            continue;
        }
        if !validate_sole_input(&entry.directory, &entry.arguments, &resolved.tu_path) {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} compile_commands.json command does not match a sole valid input"),
            );
            continue;
        }
        let tu_key = canonical_key(&resolved.tu_path);
        let group_idx = match index_by_tu.get(&tu_key).copied() {
            Some(idx) => idx,
            None => {
                let idx = groups.len();
                index_by_tu.insert(tu_key, idx);
                groups.push(TidyGroup {
                    tu_path: resolved.tu_path,
                    entry_dir: entry.directory.clone(),
                    entry: entry.clone(),
                    spellings: spellings.to_vec(),
                    covered: Vec::new(),
                    header_filters: BTreeSet::new(),
                    uncertified_targets: Vec::new(),
                });
                idx
            }
        };
        let group = &mut groups[group_idx];
        if !group.covered.contains(target) {
            group.covered.push(target.clone());
        }
        if let Some(filter) = resolved.header_filter {
            group.header_filters.insert(filter);
        }
        if resolved.uncertified_probe && !group.uncertified_targets.contains(target) {
            group.uncertified_targets.push(target.clone());
        }
    }

    let budget = probe.budget();
    let config_ctx = TidyConfigLookup {
        project_root: &project.root,
        tool,
        host,
        path_dirs: &path_dirs,
        tidy_configs: services.caches.tidy_configs,
        request_failures: Some(request_tidy_failures),
        budget: Some(&budget),
    };
    let mut commands = Vec::with_capacity(groups.len());
    for group in groups {
        let header_plan = match resolve_tidy_header_plan(&group, &config_ctx) {
            Ok(plan) => plan,
            Err(reason) => {
                for covered_target in group.covered {
                    push_skipped(&mut skipped, covered_target, reason.clone());
                }
                continue;
            }
        };
        let (db_dir_arg, tu_arg, cwd) =
            match prepare_tidy_db(&project.root, &db.location.build_dir, &group) {
                Ok(triple) => triple,
                Err(reason) => {
                    for covered_target in group.covered {
                        push_skipped(&mut skipped, covered_target, reason.clone());
                    }
                    continue;
                }
            };
        if let Some(cache) = services.caches.aliases {
            cache.record(
                &project.root,
                Path::new(&tu_arg),
                &group.covered,
                header_plan.filter_mode,
                group.uncertified_targets,
            );
        }
        let mut args = vec![Arg::Literal("-p".into()), Arg::Literal(db_dir_arg)];
        if let Some(filter_arg) = header_plan.header_filter_arg {
            args.push(Arg::Literal(format!("--header-filter={filter_arg}")));
        }
        args.push(Arg::Literal(tu_arg));
        commands.push(SpecializedTool {
            tool: literal_tool(tool, &cwd, args),
            covered: group.covered,
        });
    }

    Specialization { commands, skipped }
}

struct TidyHeaderPlan {
    header_filter_arg: Option<String>,
    filter_mode: TidyHeaderFilterMode,
}

/// Context for bounded, cached `clang-tidy --dump-config` resolution.
pub(crate) struct TidyConfigLookup<'a> {
    pub(crate) project_root: &'a Path,
    pub(crate) tool: &'a Tool,
    pub(crate) host: &'a Host,
    pub(crate) path_dirs: &'a [PathBuf],
    pub(crate) tidy_configs: Option<&'a TidyConfigCache>,
    pub(crate) request_failures: Option<&'a RequestTidyFailureCache>,
    pub(crate) budget: Option<&'a ProbeBudget<'a>>,
}

fn resolve_tidy_header_plan(
    group: &TidyGroup,
    ctx: &TidyConfigLookup<'_>,
) -> Result<TidyHeaderPlan, String> {
    if group.header_filters.is_empty() {
        if distinct_spelling_directories(&group.entry, &group.spellings, ctx.project_root).len() > 1
        {
            let _ = resolve_unique_effective_tidy_config(&group.entry, &group.spellings, ctx)?;
        }
        return Ok(TidyHeaderPlan {
            header_filter_arg: None,
            filter_mode: TidyHeaderFilterMode::Passthrough,
        });
    }
    let effective = resolve_unique_effective_tidy_config(&group.entry, &group.spellings, ctx)?;
    match effective.header_filter {
        EffectiveHeaderFilter::All => Ok(TidyHeaderPlan {
            header_filter_arg: Some(".*".into()),
            filter_mode: TidyHeaderFilterMode::Passthrough,
        }),
        EffectiveHeaderFilter::Empty => Ok(TidyHeaderPlan {
            header_filter_arg: merge_header_filters(&group.header_filters),
            filter_mode: TidyHeaderFilterMode::OnlyCoveredAndTu,
        }),
        EffectiveHeaderFilter::Custom(user_regex) => {
            let mut filters = group.header_filters.clone();
            filters.insert(user_regex);
            Ok(TidyHeaderPlan {
                header_filter_arg: merge_header_filters(&filters),
                filter_mode: TidyHeaderFilterMode::Passthrough,
            })
        }
    }
}

fn distinct_spelling_directories<'a>(
    entry: &'a CompileEntry,
    spellings: &'a [PathBuf],
    project_root: &Path,
) -> Vec<&'a Path> {
    let mut seen_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut reps: Vec<&'a Path> = Vec::new();
    let iter_paths: &[PathBuf] = if spellings.is_empty() {
        std::slice::from_ref(&entry.file)
    } else {
        spellings
    };
    for path in iter_paths {
        let dir = normalize(path.parent().unwrap_or(project_root));
        if seen_dirs.insert(dir) {
            reps.push(path.as_path());
        }
    }
    reps
}

/// Resolves the effective `clang-tidy` configuration across every distinct lexical directory
/// represented by `spellings` (for example `view/a.cpp` and `real/a.cpp`). Returns an error when
/// aliases disagree on their effective configuration so conflicting `.clang-tidy` files never
/// collapse silently by row insertion order.
pub(crate) fn resolve_unique_effective_tidy_config(
    entry: &CompileEntry,
    spellings: &[PathBuf],
    ctx: &TidyConfigLookup<'_>,
) -> Result<EffectiveTidyConfig, String> {
    let reps = distinct_spelling_directories(entry, spellings, ctx.project_root);
    let mut first: Option<EffectiveTidyConfig> = None;
    for path in reps {
        let cfg = resolve_effective_tidy_config(path, ctx)?;
        if let Some(ref baseline) = first {
            if baseline != &cfg {
                return Err(format!(
                    "aliased compilation database entries for {} have conflicting effective .clang-tidy configurations",
                    entry.file.display()
                ));
            }
        } else {
            first = Some(cfg);
        }
    }
    first.ok_or_else(|| "cannot resolve effective .clang-tidy configuration".into())
}

fn prepare_tidy_db(
    project_root: &Path,
    original_build_dir: &Path,
    group: &TidyGroup,
) -> Result<(String, String, PathBuf), String> {
    if !group.entry.directory_was_relative {
        let cwd = if group.entry_dir.is_dir() {
            group.entry_dir.clone()
        } else {
            project_root.to_path_buf()
        };
        return Ok((
            original_build_dir.to_string_lossy().into_owned(),
            group.tu_path.to_string_lossy().into_owned(),
            cwd,
        ));
    }
    let canon_dir =
        dunce::canonicalize(&group.entry_dir).unwrap_or_else(|_| normalize(&group.entry_dir));
    // Preserve the chosen absolute lexical TU path instead of canonicalizing symlinks so
    // `clang-tidy` discovers `.clang-tidy` from the exact alias directory verified above.
    let lexical_file = normalize(&group.tu_path);
    let temp_dir = allocate_tidy_db_dir(project_root)?;
    let entry_json = serde_json::json!([{
        "directory": canon_dir.to_string_lossy(),
        "file": lexical_file.to_string_lossy(),
        "arguments": group.entry.arguments,
    }]);
    if let Err(err) = fs::write(
        temp_dir.join("compile_commands.json"),
        entry_json.to_string(),
    ) {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(format!(
            "cannot write normalized compile_commands.json: {err}"
        ));
    }
    let cwd = if canon_dir.is_dir() {
        canon_dir
    } else {
        project_root.to_path_buf()
    };
    Ok((
        temp_dir.to_string_lossy().into_owned(),
        lexical_file.to_string_lossy().into_owned(),
        cwd,
    ))
}

fn allocate_tidy_db_dir(project_root: &Path) -> Result<PathBuf, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let cache = project_cache_dir(project_root).map_err(|err| {
        format!("cannot normalize relative compile_commands.json in cache: {err}")
    })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = cache.join(format!(
        "{TIDY_TEMP_DIR_PREFIX}{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).map_err(|err| {
        format!(
            "cannot create tidy cache directory {}: {err}",
            dir.display()
        )
    })?;
    Ok(dir)
}

fn collect_clang_tidy_configs(project_root: &Path, tu_path: &Path) -> Vec<PathBuf> {
    let mut current = tu_path.parent().unwrap_or(project_root).to_path_buf();
    let mut found = Vec::new();
    loop {
        for name in [".clang-tidy", "_clang-tidy"] {
            let cfg_path = current.join(name);
            if cfg_path.is_file() {
                found.push(cfg_path);
            }
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    found
}

pub(crate) fn resolve_effective_tidy_config(
    tu_path: &Path,
    ctx: &TidyConfigLookup<'_>,
) -> Result<EffectiveTidyConfig, String> {
    let config_files = collect_clang_tidy_configs(ctx.project_root, tu_path);
    let tu_dir = tu_path.parent().unwrap_or(ctx.project_root);
    let stamps: ConfigStamps = config_files
        .iter()
        .map(|p| {
            let stamp = fs::metadata(p)
                .ok()
                .and_then(|m| m.modified().ok().map(|t| (t, m.len())));
            (canonical_key(p), stamp)
        })
        .collect();
    let mut env_map: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in &ctx.tool.command.env {
        env_map.insert(k.clone(), v.clone());
    }
    for (k, v) in env::resolve(tu_dir, ctx.host).pairs() {
        env_map.insert(k, v);
    }
    let effective_env: Vec<(String, String)> = env_map.into_iter().collect();
    let key = TidyConfigKey {
        tu_dir: normalize(tu_dir),
        program: ctx.tool.command.program.clone(),
        stamps,
        effective_env: effective_env.clone(),
    };
    if let Some(cached) = ctx.tidy_configs.and_then(|cache| cache.get(&key)) {
        return Ok(cached);
    }
    if let Some(reason) = ctx.request_failures.and_then(|cache| cache.get(&key)) {
        return Err(reason);
    }
    let result = if let Some(real_program) =
        resolve_nonempty_tidy_program(&ctx.tool.command.program, ctx.path_dirs)
    {
        let (timeout, deadline) = match ctx.budget {
            Some(b) => {
                let remaining = b.remaining();
                if remaining.is_zero() {
                    let msg =
                        "header discovery budget exhausted before clang-tidy --dump-config".into();
                    if let Some(fail_cache) = ctx.request_failures {
                        fail_cache.insert(key, String::clone(&msg));
                    }
                    return Err(msg);
                }
                let timeout = remaining
                    .min(b.per_probe_timeout())
                    .min(DUMP_CONFIG_TIMEOUT);
                (timeout, Some(b.deadline()))
            }
            None => (DUMP_CONFIG_TIMEOUT, None),
        };
        query_clang_tidy_dump_config(
            &real_program,
            tu_path,
            tu_dir,
            effective_env,
            timeout,
            deadline,
        )
    } else {
        read_project_tidy_config_fallback(ctx.project_root, tu_path)
    };
    match result {
        Ok(cfg) => {
            if let Some(cache) = ctx.tidy_configs {
                cache.insert(key, cfg.clone());
            }
            Ok(cfg)
        }
        Err(reason) => {
            if let Some(fail_cache) = ctx.request_failures {
                fail_cache.insert(key, reason.clone());
            }
            Err(reason)
        }
    }
}

fn resolve_nonempty_tidy_program(program: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    let path = Path::new(program);
    let resolved = if program.contains(['/', '\\']) || path.is_absolute() {
        path.is_file().then(|| path.to_path_buf())
    } else {
        find_on_path(path_dirs, program)
    }?;
    let meta = fs::metadata(&resolved).ok()?;
    (meta.len() > 0).then_some(resolved)
}

fn query_clang_tidy_dump_config(
    program: &Path,
    tu_path: &Path,
    tu_dir: &Path,
    effective_env: Vec<(String, String)>,
    timeout: Duration,
    deadline: Option<Instant>,
) -> Result<EffectiveTidyConfig, String> {
    let cwd = if tu_dir.is_dir() {
        tu_dir
    } else {
        tu_path.parent().unwrap_or_else(|| Path::new("."))
    };
    let spec = CommandSpec::new(
        program.to_string_lossy(),
        vec![
            Arg::Literal("--dump-config".into()),
            Arg::Literal(tu_path.to_string_lossy().into_owned()),
            Arg::Literal("--".into()),
        ],
        cwd,
        timeout,
    )
    .with_env(effective_env);
    let output = match deadline {
        Some(hard_deadline) => ProcessRunner.run_until(&spec, &[], hard_deadline),
        None => ProcessRunner.run(&spec, &[]),
    }
    .map_err(|err| format!("clang-tidy --dump-config failed: {err}"))?;
    if output.timed_out || output.output_incomplete {
        return Err("clang-tidy --dump-config timed out or returned incomplete output".into());
    }
    if output.exit_code != Some(0) {
        return Err(format!(
            "clang-tidy --dump-config failed with exit code {:?}",
            output.exit_code
        ));
    }
    if output
        .stderr
        .lines()
        .any(|line| line.contains("Error parsing ") || line.contains(": error:"))
    {
        return Err("clang-tidy reported invalid .clang-tidy configuration".into());
    }
    parse_dumped_tidy_config(&output.stdout).ok_or_else(|| {
        "clang-tidy --dump-config did not report a parseable effective configuration".into()
    })
}

#[derive(Clone, Copy)]
enum TidyListField {
    ExtraArgsBefore,
    ExtraArgs,
}

fn parse_dumped_tidy_config(stdout: &str) -> Option<EffectiveTidyConfig> {
    let mut header_filter: Option<EffectiveHeaderFilter> = None;
    let mut extra_args_before: Vec<String> = Vec::new();
    let mut extra_args: Vec<String> = Vec::new();
    let mut active_list: Option<TidyListField> = None;

    for raw_line in stdout.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || matches!(trimmed, "---" | "...") {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            active_list = None;
            if let Some(rest) = trimmed.strip_prefix("HeaderFilterRegex:") {
                let value = parse_yaml_scalar_allow_empty(rest)?;
                header_filter = Some(classify_header_filter(value));
            } else if let Some(rest) = trimmed.strip_prefix("ExtraArgsBefore:") {
                if !parse_yaml_list_header(rest, &mut extra_args_before)? {
                    active_list = Some(TidyListField::ExtraArgsBefore);
                }
            } else if let Some(rest) = trimmed.strip_prefix("ExtraArgs:")
                && !parse_yaml_list_header(rest, &mut extra_args)?
            {
                active_list = Some(TidyListField::ExtraArgs);
            }
            continue;
        }
        if let Some(field) = active_list {
            let item_rest = trimmed.strip_prefix('-')?;
            if !item_rest.is_empty() && !item_rest.starts_with(char::is_whitespace) {
                return None;
            }
            let val = parse_yaml_scalar_allow_empty(item_rest)?;
            match field {
                TidyListField::ExtraArgsBefore => extra_args_before.push(val),
                TidyListField::ExtraArgs => extra_args.push(val),
            }
        }
    }

    Some(EffectiveTidyConfig {
        header_filter: header_filter?,
        extra_args_before,
        extra_args,
        raw_fingerprint: Some(stdout.trim().to_owned()),
    })
}

fn parse_yaml_list_header(rest: &str, out: &mut Vec<String>) -> Option<bool> {
    let trimmed = rest.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Some(false);
    }
    if matches!(trimmed, "null" | "~") {
        return Some(true);
    }
    let inner = strip_yaml_flow_sequence(trimmed)?;
    if inner.trim().is_empty() {
        return Some(true);
    }
    for entry in split_yaml_flow_entries(inner) {
        let item = parse_yaml_scalar_allow_empty(&entry)?;
        out.push(item);
    }
    Some(true)
}

fn strip_yaml_flow_sequence(trimmed: &str) -> Option<&str> {
    let body = trimmed.strip_prefix('[')?;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in body.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quote == Some('"') && ch == '\\' {
            escaped = true;
            continue;
        }
        if Some(ch) == quote {
            quote = None;
            continue;
        }
        if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
            continue;
        }
        if quote.is_none() && ch == ']' {
            let tail = body[idx + 1..].trim_start();
            if tail.is_empty() || tail.starts_with('#') {
                return Some(&body[..idx]);
            }
            return None;
        }
    }
    None
}

fn classify_header_filter(value: String) -> EffectiveHeaderFilter {
    if value.is_empty() {
        EffectiveHeaderFilter::Empty
    } else if value == ".*" {
        EffectiveHeaderFilter::All
    } else {
        EffectiveHeaderFilter::Custom(value)
    }
}

fn read_project_tidy_config_fallback(
    project_root: &Path,
    tu_path: &Path,
) -> Result<EffectiveTidyConfig, String> {
    let mut chain = Vec::new();
    let mut current = tu_path.parent().unwrap_or(project_root).to_path_buf();
    loop {
        let mut stop = false;
        for name in [".clang-tidy", "_clang-tidy"] {
            let cfg_path = current.join(name);
            if cfg_path.is_file()
                && let Ok(text) = fs::read_to_string(&cfg_path)
            {
                let meta = parse_clang_tidy_meta(&text);
                let inherit = meta.inherit_parent;
                chain.push(meta);
                if !inherit {
                    stop = true;
                }
                break;
            }
        }
        if stop {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    let mut header_filter = EffectiveHeaderFilter::Empty;
    let mut extra_args_before = Vec::new();
    let mut extra_args = Vec::new();
    for meta in chain.into_iter().rev() {
        if let Some(value) = meta.header_filter {
            header_filter = classify_header_filter(value);
        }
        extra_args_before.extend(meta.extra_args_before);
        extra_args.extend(meta.extra_args);
    }
    Ok(EffectiveTidyConfig {
        header_filter,
        extra_args_before,
        extra_args,
        raw_fingerprint: None,
    })
}

struct ClangTidyMeta {
    header_filter: Option<String>,
    extra_args_before: Vec<String>,
    extra_args: Vec<String>,
    inherit_parent: bool,
}

#[cfg(test)]
fn read_project_header_filter(project_root: &Path, tu_path: &Path) -> Option<String> {
    match read_project_tidy_config_fallback(project_root, tu_path)
        .ok()?
        .header_filter
    {
        EffectiveHeaderFilter::Empty => None,
        EffectiveHeaderFilter::All => Some(".*".into()),
        EffectiveHeaderFilter::Custom(value) => Some(value),
    }
}

fn parse_clang_tidy_meta(yaml: &str) -> ClangTidyMeta {
    let mut meta = ClangTidyMeta {
        header_filter: None,
        extra_args_before: Vec::new(),
        extra_args: Vec::new(),
        inherit_parent: false,
    };
    let trimmed_doc = yaml.trim();
    if let Some(flow) = trimmed_doc
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
    {
        parse_flow_mapping_meta(flow, &mut meta);
        return meta;
    }
    let min_indent = yaml
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || matches!(trimmed, "---" | "...") {
                return None;
            }
            Some(line.len() - line.trim_start_matches(' ').len())
        })
        .min()
        .unwrap_or(0);
    let mut active_list: Option<TidyListField> = None;
    for raw_line in yaml.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || matches!(trimmed, "---" | "...") {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();
        if indent == min_indent {
            active_list = apply_tidy_key_value(trimmed, &mut meta);
        } else if indent > min_indent
            && let Some(field) = active_list
            && let Some(item_rest) = trimmed.strip_prefix('-')
            && (item_rest.is_empty() || item_rest.starts_with(char::is_whitespace))
            && let Some(val) = parse_yaml_scalar_allow_empty(item_rest)
        {
            match field {
                TidyListField::ExtraArgsBefore => meta.extra_args_before.push(val),
                TidyListField::ExtraArgs => meta.extra_args.push(val),
            }
        }
    }
    meta
}

fn parse_flow_mapping_meta(flow: &str, meta: &mut ClangTidyMeta) {
    for entry in split_yaml_flow_entries(flow) {
        let _ = apply_tidy_key_value(entry.trim(), meta);
    }
}

fn split_yaml_flow_entries(flow: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut bracket_depth = 0usize;
    for ch in flow.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if quote == Some('"') && ch == '\\' {
            cur.push(ch);
            escaped = true;
            continue;
        }
        if Some(ch) == quote {
            quote = None;
            cur.push(ch);
            continue;
        }
        if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
            cur.push(ch);
            continue;
        }
        if quote.is_none() {
            match ch {
                '[' | '{' => bracket_depth += 1,
                ']' | '}' => bracket_depth = bracket_depth.saturating_sub(1),
                ',' if bracket_depth == 0 => {
                    out.push(std::mem::take(&mut cur));
                    continue;
                }
                _ => {}
            }
        }
        cur.push(ch);
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn apply_tidy_key_value(entry: &str, meta: &mut ClangTidyMeta) -> Option<TidyListField> {
    if let Some(rest) = entry.strip_prefix("HeaderFilterRegex:") {
        meta.header_filter = parse_yaml_scalar(rest);
    } else if let Some(rest) = entry.strip_prefix("InheritParentConfig:") {
        meta.inherit_parent =
            parse_yaml_scalar(rest).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    } else if let Some(rest) = entry.strip_prefix("ExtraArgsBefore:") {
        if parse_yaml_list_header(rest, &mut meta.extra_args_before) == Some(false) {
            return Some(TidyListField::ExtraArgsBefore);
        }
    } else if let Some(rest) = entry.strip_prefix("ExtraArgs:")
        && parse_yaml_list_header(rest, &mut meta.extra_args) == Some(false)
    {
        return Some(TidyListField::ExtraArgs);
    }
    None
}

fn parse_yaml_scalar(raw: &str) -> Option<String> {
    let decoded = parse_yaml_scalar_allow_empty(raw)?;
    if decoded.is_empty() || matches!(decoded.as_str(), "null" | "~") {
        None
    } else {
        Some(decoded)
    }
}

fn parse_yaml_scalar_allow_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Some(String::new());
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        parse_yaml_single_quoted(rest)
    } else if let Some(rest) = trimmed.strip_prefix('"') {
        parse_yaml_double_quoted(rest)
    } else {
        Some(strip_yaml_plain_comment(trimmed).to_owned())
    }
}

fn parse_yaml_single_quoted(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                let tail: String = chars.collect();
                let tail_trimmed = tail.trim_start();
                if tail_trimmed.is_empty() || tail_trimmed.starts_with('#') {
                    return Some(out);
                }
                return None;
            }
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_yaml_double_quoted(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let escaped = chars.next()?;
            match escaped {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'x' => out.push(read_hex_char(&mut chars, 2)?),
                'u' => out.push(read_hex_char(&mut chars, 4)?),
                'U' => out.push(read_hex_char(&mut chars, 8)?),
                other => out.push(other),
            }
        } else if ch == '"' {
            let tail: String = chars.collect();
            let tail_trimmed = tail.trim_start();
            if tail_trimmed.is_empty() || tail_trimmed.starts_with('#') {
                return Some(out);
            }
            return None;
        } else {
            out.push(ch);
        }
    }
    None
}

fn read_hex_char(chars: &mut std::str::Chars<'_>, digits: usize) -> Option<char> {
    let mut hex = String::with_capacity(digits);
    for _ in 0..digits {
        hex.push(chars.next()?);
    }
    let code = u32::from_str_radix(&hex, 16).ok()?;
    char::from_u32(code)
}

fn strip_yaml_plain_comment(trimmed: &str) -> &str {
    let bytes = trimmed.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'#' && (idx == 0 || bytes[idx - 1].is_ascii_whitespace()) {
            return trimmed[..idx].trim_end();
        }
    }
    trimmed.trim_end()
}

fn merge_header_filters(filters: &BTreeSet<String>) -> Option<String> {
    let items: Vec<&str> = filters.iter().map(String::as_str).collect();
    match items.as_slice() {
        [] => None,
        [single] => Some((*single).to_owned()),
        many => Some(format!("({})", many.join("|"))),
    }
}

struct ClangGroup {
    tu_path: PathBuf,
    cmd: CommandSpec,
    covered: Vec<String>,
    uncertified_targets: Vec<String>,
}

fn specialize_clang(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    caches: CppCaches<'_>,
) -> Specialization {
    if targets.is_empty() {
        return Specialization::default();
    }
    let (cfg, db) = match load_cfg_and_db(&project.root, host) {
        Ok(pair) => pair,
        Err(reason) => return all_skipped(targets, reason),
    };
    let path_dirs = path_dirs_from_host(host);
    let probe = HeaderProbeContext::new(
        &project.root,
        host,
        &path_dirs,
        &tool.command.env,
        tool.command.timeout,
        caches.probe_cache,
    )
    .with_request_cache(caches.request_probes)
    .with_request_budget(caches.request_budget);
    let mut groups: Vec<ClangGroup> = Vec::new();
    let mut index_by_tu: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut skipped = Vec::new();

    for target in targets {
        let resolved = match resolve_target(&project.root, target, &cfg, &db, &probe) {
            TargetResolution::Resolved(res) => res,
            TargetResolution::Uncovered(reason) | TargetResolution::Inconclusive(reason) => {
                push_skipped(&mut skipped, target.clone(), reason);
                continue;
            }
        };
        let tu_key = canonical_key(&resolved.tu_path);
        if let Some(&idx) = index_by_tu.get(&tu_key) {
            if !groups[idx].covered.contains(target) {
                groups[idx].covered.push(target.clone());
            }
            if resolved.uncertified_probe && !groups[idx].uncertified_targets.contains(target) {
                groups[idx].uncertified_targets.push(target.clone());
            }
            continue;
        }
        let LookupResult::Unique(entry) = db.lookup(&resolved.tu_path) else {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} has no unique entry in compile_commands.json"),
            );
            continue;
        };
        let Some(program) = entry
            .arguments
            .first()
            .and_then(|prog| resolve_clang_driver(prog, &entry.directory, &path_dirs))
        else {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} has no available Clang driver for compile_commands.json entry"),
            );
            continue;
        };
        let Some(cmd) =
            build_syntax_command(entry, &resolved.tu_path, &program, tool.command.timeout)
        else {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!(
                    "{target} compile_commands.json command cannot be safely replayed with clang"
                ),
            );
            continue;
        };
        let idx = groups.len();
        index_by_tu.insert(tu_key, idx);
        groups.push(ClangGroup {
            tu_path: resolved.tu_path,
            cmd: cmd.with_env(tool.command.env.clone()),
            covered: vec![target.clone()],
            uncertified_targets: if resolved.uncertified_probe {
                vec![target.clone()]
            } else {
                Vec::new()
            },
        });
    }

    let commands = groups
        .into_iter()
        .map(|group| {
            if let Some(cache) = caches.aliases {
                cache.record(
                    &project.root,
                    &group.tu_path,
                    &group.covered,
                    TidyHeaderFilterMode::Passthrough,
                    group.uncertified_targets,
                );
            }
            SpecializedTool {
                tool: Tool {
                    name: tool.name.clone(),
                    kind: tool.kind,
                    command: group.cmd,
                },
                covered: group.covered,
            }
        })
        .collect();

    Specialization { commands, skipped }
}

fn load_cfg_and_db(root: &Path, host: &Host) -> Result<(CppConfig, CompilationDatabase), String> {
    let (cfg, _) = env::resolve_cpp(root, host);
    match resolve_valid_database(root, &cfg) {
        ValidatedDb::Ready(ready) => Ok((cfg, ready.1)),
        ValidatedDb::Unavailable(reason) => Err(reason),
    }
}

fn all_skipped(targets: &[String], reason: String) -> Specialization {
    Specialization {
        commands: Vec::new(),
        skipped: vec![SkippedTargets {
            targets: targets.to_vec(),
            reason,
        }],
    }
}

fn push_skipped(skipped: &mut Vec<SkippedTargets>, target: String, reason: String) {
    if let Some(existing) = skipped.iter_mut().find(|item| item.reason == reason) {
        if !existing.targets.contains(&target) {
            existing.targets.push(target);
        }
    } else {
        skipped.push(SkippedTargets {
            targets: vec![target],
            reason,
        });
    }
}

/// Mirrors native `clang-format` `.clang-format-ignore` semantics:
/// locates the nearest `.clang-format-ignore` walking up from the file's directory to `root`
/// (without inheriting exclusions across nested ignore files), and matches patterns directly
/// against the path relative to that ignore file's directory.
fn is_format_ignored(root: &Path, rel: &str) -> bool {
    let rel_path = Path::new(rel);
    let mut dirs: Vec<PathBuf> = vec![PathBuf::new()];
    if let Some(parent) = rel_path.parent() {
        let mut accum = PathBuf::new();
        for comp in parent.components() {
            accum.push(comp);
            if !accum.as_os_str().is_empty() {
                dirs.push(accum.clone());
            }
        }
    }
    let Some((nearest_dir, text)) = dirs.into_iter().rev().find_map(|dir| {
        let ignore_file = root.join(&dir).join(".clang-format-ignore");
        fs::read_to_string(&ignore_file)
            .ok()
            .map(|content| (dir, content))
    }) else {
        return false;
    };
    let Ok(stripped) = rel_path.strip_prefix(&nearest_dir) else {
        return false;
    };
    let sub_rel = format_ignore_candidate_path(stripped, cfg!(windows));
    let abs_norm = format_ignore_candidate_path(&normalize(&root.join(rel_path)), cfg!(windows));
    let abs_canon =
        format_ignore_candidate_path(&canonical_key(&root.join(rel_path)), cfg!(windows));
    let mut ignored = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, raw_pattern) = match trimmed.strip_prefix('!') {
            Some(rest) if !rest.is_empty() => (true, rest),
            _ => (false, trimmed),
        };
        let (is_abs, normalized_pat) = normalize_ignore_pattern_for(raw_pattern, cfg!(windows));
        let matched = if normalized_pat.is_empty() {
            false
        } else if is_abs {
            glob_match_path(&normalized_pat, &abs_norm)
                || (abs_canon != abs_norm && glob_match_path(&normalized_pat, &abs_canon))
        } else {
            glob_match_path(&normalized_pat, &sub_rel)
        };
        if matched {
            ignored = !negated;
        }
    }
    ignored
}

fn format_ignore_candidate_path(path: &Path, windows: bool) -> String {
    let raw = path.to_string_lossy();
    if windows {
        raw.replace('\\', "/")
    } else {
        raw.into_owned()
    }
}

fn normalize_ignore_pattern_for(raw: &str, windows: bool) -> (bool, String) {
    let normalized = if windows {
        raw.replace('\\', "/")
    } else {
        raw.to_owned()
    };
    let is_win_drive = windows
        && normalized.len() >= 3
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':'
        && normalized.as_bytes()[2] == b'/';
    if normalized.starts_with('/') || is_win_drive {
        return (true, normalized);
    }
    let mut rel = normalized;
    while let Some(rest) = rel.strip_prefix("./") {
        rel = rest.to_owned();
    }
    let segs: Vec<&str> = rel
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    (false, segs.join("/"))
}

fn glob_match_path(pattern: &str, path: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    let path_segs: Vec<&str> = path.split('/').collect();
    match_segments(&pat_segs, &path_segs)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            match_segments(&pat[1..], path) || (!path.is_empty() && match_segments(pat, &path[1..]))
        }
        (Some(&p), Some(&t)) => glob_match_segment(p, t) && match_segments(&pat[1..], &path[1..]),
        _ => false,
    }
}

enum GlobToken {
    Literal(char),
    AnyChar,
    Star,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

fn parse_glob_tokens(pattern: &str) -> Vec<GlobToken> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::with_capacity(chars.len());
    let mut idx = 0usize;
    while idx < chars.len() {
        match chars[idx] {
            '*' => {
                tokens.push(GlobToken::Star);
                idx += 1;
            }
            '?' => {
                tokens.push(GlobToken::AnyChar);
                idx += 1;
            }
            '[' => {
                if let Some((token, next_idx)) = parse_char_class(&chars, idx + 1) {
                    tokens.push(token);
                    idx = next_idx;
                } else {
                    tokens.push(GlobToken::Literal('['));
                    idx += 1;
                }
            }
            ch => {
                tokens.push(GlobToken::Literal(ch));
                idx += 1;
            }
        }
    }
    tokens
}

fn parse_char_class(chars: &[char], start: usize) -> Option<(GlobToken, usize)> {
    let mut idx = start;
    if idx >= chars.len() {
        return None;
    }
    let negated = chars[idx] == '!';
    if negated {
        idx += 1;
    }
    let mut ranges = Vec::new();
    let content_start = idx;
    while idx < chars.len() {
        if chars[idx] == ']' && idx > content_start {
            return Some((GlobToken::Class { negated, ranges }, idx + 1));
        }
        let lo = chars[idx];
        if idx + 2 < chars.len() && chars[idx + 1] == '-' && chars[idx + 2] != ']' {
            ranges.push((lo, chars[idx + 2]));
            idx += 3;
        } else {
            ranges.push((lo, lo));
            idx += 1;
        }
    }
    None
}

fn token_matches(token: &GlobToken, ch: char) -> bool {
    match token {
        GlobToken::Literal(expected) => *expected == ch,
        GlobToken::AnyChar => true,
        GlobToken::Star => false,
        GlobToken::Class { negated, ranges } => {
            let in_class = ranges.iter().any(|&(lo, hi)| lo <= ch && ch <= hi);
            if *negated { !in_class } else { in_class }
        }
    }
}

fn glob_match_segment(pattern: &str, text: &str) -> bool {
    let tokens = parse_glob_tokens(pattern);
    let chars: Vec<char> = text.chars().collect();
    let m = chars.len();
    let mut dp = vec![false; m + 1];
    dp[0] = true;
    for token in &tokens {
        let mut next = vec![false; m + 1];
        if matches!(token, GlobToken::Star) {
            let mut matched = false;
            for j in 0..=m {
                matched |= dp[j];
                next[j] = matched;
            }
        } else {
            for j in 0..m {
                if dp[j] && token_matches(token, chars[j]) {
                    next[j + 1] = true;
                }
            }
        }
        dp = next;
    }
    dp[m]
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use hookah_domain::project::Ecosystem;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-cpp-spec-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(dunce::canonicalize(path).unwrap())
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn bin(&self, name: &str) -> PathBuf {
            let exe = if cfg!(windows) {
                format!("{name}.exe")
            } else {
                name.to_owned()
            };
            let path = self.write(&format!("bin/{exe}"), "");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }

        fn project(&self) -> Project {
            Project {
                root: self.0.clone(),
                ecosystem: Ecosystem::Cpp,
                manifests: vec![],
            }
        }

        fn host_with_bin(&self) -> Host {
            let bin = self.0.join("bin").to_string_lossy().into_owned();
            Host {
                var: Box::new(move |key| (key == "PATH").then(|| bin.clone())),
                windows: cfg!(windows),
            }
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn specialize_clang_format_matches_native_nearest_file_and_relative_path_rules() {
        let dir = Dir::new("fmt-native");
        dir.write(".clang-format-ignore", "*.cpp\n!test.cpp\nsrc/*.cpp\n");
        dir.write("src/.clang-format-ignore", "other.cpp\n");
        let tool = Tool {
            name: CLANG_FORMAT.into(),
            kind: CheckKind::Format,
            command: CommandSpec::new(
                "clang-format",
                vec![Arg::Targets],
                &dir.0,
                Duration::from_secs(30),
            ),
        };

        let spec = specialize_with_coverage(
            &dir.project(),
            &dir.host_with_bin(),
            &tool,
            &[
                "test.cpp".into(),
                "root_drop.cpp".into(),
                "sub/s.cpp".into(),
                "src/test.cpp".into(),
                "src/other.cpp".into(),
            ],
            CppCaches::default(),
        );

        let covered: Vec<String> = spec
            .commands
            .iter()
            .flat_map(|c| c.covered.clone())
            .collect();
        assert_eq!(covered, vec!["test.cpp", "sub/s.cpp", "src/test.cpp"]);
    }

    #[test]
    fn specialize_tidy_rejects_mismatched_input_and_preserves_entry_cwd() {
        let dir = Dir::new("tidy-validate");
        let a = dir.write("src/a.cpp", "int a() { return 1; }\n");
        let bad = dir.write("src/bad.cpp", "int b = undeclared;\n");
        let build = dir.0.join("build");
        dir.write(
            "build/compile_commands.json",
            &serde_json::json!([
                {"directory": build.to_string_lossy(), "file": "../src/a.cpp", "arguments": ["clang++", "-c", "../src/a.cpp"]},
                {"directory": build.to_string_lossy(), "file": bad.to_string_lossy(), "arguments": ["clang++", "-c", "bogus.cpp"]},
            ])
            .to_string(),
        );
        let tidy = Tool {
            name: CLANG_TIDY.into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(
                "clang-tidy",
                vec![Arg::Targets],
                &dir.0,
                Duration::from_secs(30),
            ),
        };

        let spec = specialize_with_coverage(
            &dir.project(),
            &dir.host_with_bin(),
            &tidy,
            &["src/a.cpp".into(), "src/bad.cpp".into()],
            CppCaches::default(),
        );

        assert_eq!(spec.commands.len(), 1);
        assert_eq!(spec.commands[0].covered, vec!["src/a.cpp"]);
        assert_eq!(spec.commands[0].tool.command.cwd, build);
        assert_eq!(spec.skipped.len(), 1);
        assert_eq!(spec.skipped[0].targets, vec!["src/bad.cpp"]);
        assert!(a.is_file());
    }

    struct FixedDepRunner(String, PathBuf);
    impl CheckRunner for FixedDepRunner {
        fn run(
            &self,
            spec: &CommandSpec,
            targets: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, hookah_application::error::PortError>
        {
            let args = spec.expand_args(targets);
            let hdr_str = self.1.to_string_lossy().replace('\\', "/");
            if let Some(mf_idx) = args.iter().position(|a| a == "-MF")
                && let Some(mf_path) = args.get(mf_idx + 1)
            {
                let _ = fs::write(mf_path, format!("probe: {hdr_str}\n"));
            }
            let tu = args.last().cloned().unwrap_or_default().replace('\\', "/");
            Ok(hookah_application::ports::ProcessOutput {
                exit_code: Some(0),
                stdout: format!(
                    "#include \"{hdr_str}\" /* clang -E -dI */\n# 1 \"{tu}\"\n# 1 \"{hdr_str}\" 1\n"
                ),
                stderr: self.0.replace('\\', "/"),
                timed_out: false,
                output_incomplete: false,
            })
        }
    }

    #[test]
    fn specialize_tidy_groups_source_and_header_into_one_tu_run_and_records_skipped() {
        let dir = Dir::new("tidy-group");
        let hdr = dir.write("include/a.hpp", "int a();\n");
        let a = dir.write("src/a.cpp", "#include \"a.hpp\"\nint a() { return 1; }\n");
        let bad = dir.write("src/bad.cpp", "int b() { return 2; }\n");
        dir.bin("clang++");
        let inc = dir.0.join("include");
        dir.write(
            "build/compile_commands.json",
            &serde_json::json!([
                {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), "-std=c++20", a.to_string_lossy()]},
                {"directory": dir.0.join("build").to_string_lossy(), "file": bad.to_string_lossy(), "arguments": ["clang++", "-fplugin=x.so", bad.to_string_lossy()]},
            ])
            .to_string(),
        );
        let tidy = Tool {
            name: CLANG_TIDY.into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(
                "clang-tidy",
                vec![Arg::Targets],
                &dir.0,
                Duration::from_secs(30),
            ),
        };
        let runner = FixedDepRunner(format!(". {}\n", hdr.display()), hdr);

        let services = TidyServices {
            caches: CppCaches::default(),
            probe_runner: Some(&runner),
        };
        let spec = specialize_tidy_with_services(
            &dir.project(),
            &dir.host_with_bin(),
            &tidy,
            &[
                "src/a.cpp".into(),
                "include/a.hpp".into(),
                "src/bad.cpp".into(),
                "src/missing.cpp".into(),
            ],
            &services,
        );

        assert_eq!(spec.commands.len(), 1);
        assert_eq!(spec.commands[0].covered, vec!["src/a.cpp", "include/a.hpp"]);
        assert!(spec.commands[0].tool.command.expand_args(&[])[2].starts_with("--header-filter="));
        assert_eq!(spec.skipped.len(), 2);
        assert_eq!(spec.skipped[0].targets, vec!["src/bad.cpp"]);
        assert_eq!(spec.skipped[1].targets, vec!["src/missing.cpp"]);
    }

    #[test]
    fn specialize_clang_resolves_per_tu_driver_and_tracks_uncovered_targets() {
        let dir = Dir::new("clang-partial");
        let c_file = dir.write("src/c_unit.c", "int c_fn(void) { return 0; }\n");
        let cpp_file = dir.write("src/cpp_unit.cpp", "int cpp_fn() { return 0; }\n");
        dir.bin("clang");
        dir.bin("clang++");
        dir.write(
            "build/compile_commands.json",
            &serde_json::json!([
                {"directory": dir.0.join("build").to_string_lossy(), "file": c_file.to_string_lossy(), "arguments": ["/obsolete/clang", c_file.to_string_lossy()]},
                {"directory": dir.0.join("build").to_string_lossy(), "file": cpp_file.to_string_lossy(), "arguments": ["/obsolete/clang++", cpp_file.to_string_lossy()]}
            ])
            .to_string(),
        );
        let clang = Tool {
            name: CLANG.into(),
            kind: CheckKind::Typecheck,
            command: CommandSpec::new(
                "clang++",
                vec![Arg::Targets],
                &dir.0,
                Duration::from_secs(30),
            ),
        };

        let spec = specialize_with_coverage(
            &dir.project(),
            &dir.host_with_bin(),
            &clang,
            &[
                "src/c_unit.c".into(),
                "src/cpp_unit.cpp".into(),
                "src/uncovered.cpp".into(),
            ],
            CppCaches::default(),
        );

        assert_eq!(spec.commands.len(), 2);
        assert_eq!(spec.commands[0].covered, vec!["src/c_unit.c"]);
        assert_eq!(spec.commands[1].covered, vec!["src/cpp_unit.cpp"]);
        assert_eq!(
            Path::new(&spec.commands[0].tool.command.program).file_stem(),
            Some(std::ffi::OsStr::new("clang"))
        );
        assert_eq!(
            Path::new(&spec.commands[1].tool.command.program).file_stem(),
            Some(std::ffi::OsStr::new("clang++"))
        );
        assert_eq!(spec.skipped.len(), 1);
        assert_eq!(spec.skipped[0].targets, vec!["src/uncovered.cpp"]);
    }

    #[test]
    fn read_project_header_filter_reads_root_yaml_with_comment() {
        let dir = Dir::new("tidy-yaml-root");
        dir.write(
            ".clang-tidy",
            "Checks: 'modernize-*'\nHeaderFilterRegex: '.*' # include project headers\n",
        );
        let root_tu = dir.write("a.cpp", "int a();\n");

        let filter = read_project_header_filter(&dir.0, &root_tu);

        assert_eq!(filter.as_deref(), Some(".*"));
    }

    #[test]
    fn read_project_header_filter_inherits_parent_config_when_enabled() {
        let dir = Dir::new("tidy-yaml-inherit");
        dir.write(
            ".clang-tidy",
            "Checks: 'modernize-*'\nHeaderFilterRegex: '.*' # include project headers\n",
        );
        dir.write(
            "sub_inherit/.clang-tidy",
            "InheritParentConfig: true # yes\n",
        );
        let inherited_tu = dir.write("sub_inherit/b.cpp", "int b();\n");

        let filter = read_project_header_filter(&dir.0, &inherited_tu);

        assert_eq!(filter.as_deref(), Some(".*"));
    }

    #[test]
    fn read_project_header_filter_isolates_child_without_inherit_parent() {
        let dir = Dir::new("tidy-yaml-isolated");
        dir.write(
            ".clang-tidy",
            "Checks: 'modernize-*'\nHeaderFilterRegex: '.*' # include project headers\n",
        );
        dir.write("sub_isolated/.clang-tidy", "Checks: '-*'\n");
        let isolated_tu = dir.write("sub_isolated/c.cpp", "int c();\n");

        let filter = read_project_header_filter(&dir.0, &isolated_tu);

        assert_eq!(filter, None);
    }

    #[test]
    fn parse_clang_tidy_meta_unescapes_double_single_and_plain_yaml_values() {
        let double_quoted =
            parse_clang_tidy_meta("HeaderFilterRegex: \"include/.*\\\\.hpp\" # double quoted\n");
        let single_escaped =
            parse_clang_tidy_meta("HeaderFilterRegex: 'a''b/.*' # single escaped\n");
        let plain_comment = parse_clang_tidy_meta("HeaderFilterRegex: src/.* # plain\n");

        assert_eq!(
            double_quoted.header_filter.as_deref(),
            Some(r"include/.*\.hpp")
        );
        assert_eq!(single_escaped.header_filter.as_deref(), Some("a'b/.*"));
        assert_eq!(plain_comment.header_filter.as_deref(), Some("src/.*"));
    }

    #[test]
    fn clang_format_ignore_supports_character_classes_and_leading_dotslash() {
        let dir = Dir::new("fmt-glob-ext");
        dir.write(
            ".clang-format-ignore",
            "*.cpp\n!f[o]o.cpp\n!./bar.cpp\n![!z]az.cpp\n",
        );

        let foo = is_format_ignored(&dir.0, "foo.cpp");
        let bar = is_format_ignored(&dir.0, "bar.cpp");
        let baz = is_format_ignored(&dir.0, "baz.cpp");
        let zaz = is_format_ignored(&dir.0, "zaz.cpp");
        let other = is_format_ignored(&dir.0, "other.cpp");
        let bx = glob_match_segment("[a-c][!0-9].cpp", "bx.cpp");
        let b5 = glob_match_segment("[a-c][!0-9].cpp", "b5.cpp");

        assert!(!foo);
        assert!(!bar);
        assert!(!baz);
        assert!(zaz);
        assert!(other);
        assert!(bx);
        assert!(!b5);
    }
}
