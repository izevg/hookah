//! Bounded, cached clang-tidy configuration lookup across translation unit aliases.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use hookah_application::ports::CheckRunner;
use hookah_domain::toolchain::{Arg, CommandSpec, Tool};

use crate::config::env::{self, Host};
use crate::ecosystems::cpp::cache::LookupCache;
use crate::ecosystems::cpp::compilation::database::{CompileEntry, canonical_key};
use crate::ecosystems::cpp::compilation::headers::ProbeBudget;
use crate::ecosystems::cpp::detect::find_on_path;
use crate::ecosystems::output::normalize;
use crate::process::ProcessRunner;

pub(super) mod metadata;
mod yaml;

use metadata::{parse_dumped_tidy_config, read_project_tidy_config_fallback};

pub(super) const DUMP_CONFIG_TIMEOUT: Duration = Duration::from_secs(2);

type ConfigStamps = Vec<(PathBuf, Option<(SystemTime, u64)>)>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TidyConfigKey {
    pub(super) tu_dir: PathBuf,
    pub(super) program: String,
    pub(super) stamps: ConfigStamps,
    pub(super) effective_env: Vec<(String, String)>,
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
pub(crate) type TidyConfigCache = LookupCache<TidyConfigKey, EffectiveTidyConfig>;

/// Request-local cache for failed or timed-out `clang-tidy --dump-config` queries, cleared at the
/// start of every new logical check request.
pub(crate) type RequestTidyFailureCache = LookupCache<TidyConfigKey, String>;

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

pub(super) fn distinct_spelling_directories<'a>(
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

pub(super) fn collect_clang_tidy_configs(project_root: &Path, tu_path: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for current in tu_path.parent().unwrap_or(project_root).ancestors() {
        for name in [".clang-tidy", "_clang-tidy"] {
            let cfg_path = current.join(name);
            if cfg_path.is_file() {
                found.push(cfg_path);
            }
        }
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
    let result = load_tidy_config(tu_path, tu_dir, effective_env, ctx);
    match &result {
        Ok(cfg) => {
            if let Some(cache) = ctx.tidy_configs {
                cache.insert(key, cfg.clone());
            }
        }
        Err(reason) => {
            if let Some(cache) = ctx.request_failures {
                cache.insert(key, reason.clone());
            }
        }
    }
    result
}

fn load_tidy_config(
    tu_path: &Path,
    tu_dir: &Path,
    effective_env: Vec<(String, String)>,
    ctx: &TidyConfigLookup<'_>,
) -> Result<EffectiveTidyConfig, String> {
    let Some(real_program) =
        resolve_nonempty_tidy_program(&ctx.tool.command.program, ctx.path_dirs)
    else {
        return read_project_tidy_config_fallback(ctx.project_root, tu_path);
    };
    let (timeout, deadline) = match ctx.budget {
        Some(b) => {
            let remaining = b.remaining();
            if remaining.is_zero() {
                return Err(
                    "header discovery budget exhausted before clang-tidy --dump-config".into(),
                );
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
}

pub(super) fn resolve_nonempty_tidy_program(
    program: &str,
    path_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let path = Path::new(program);
    let resolved = if program.contains(['/', '\\']) || path.is_absolute() {
        path.is_file().then(|| path.to_path_buf())
    } else {
        find_on_path(path_dirs, program)
    }?;
    let meta = fs::metadata(&resolved).ok()?;
    (meta.len() > 0).then_some(resolved)
}

pub(super) fn query_clang_tidy_dump_config(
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
