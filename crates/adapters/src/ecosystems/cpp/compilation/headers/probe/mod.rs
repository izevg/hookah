use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use hookah_application::ports::CheckRunner;
use hookah_domain::toolchain::Tool;

use crate::config::env::{self, Host};
use crate::ecosystems::cpp::cache::LookupCache;
use crate::ecosystems::cpp::specialize::{
    RequestTidyFailureCache, TidyConfigCache, TidyConfigLookup,
    resolve_unique_effective_tidy_config,
};

use super::super::driver::{resolve_clang_driver, sanitize_dep_args_with_extra};
use super::{CompileEntry, canonical_key};

pub(super) mod run;
use run::run_compiler_dep_probe;

const MAX_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);
const MAX_TOTAL_PROBE_BUDGET: Duration = Duration::from_millis(2_500);
const BASELINE_PROBE_TIMEOUT: Duration = Duration::from_millis(5_000);
const BASELINE_TOTAL_PROBE_BUDGET: Duration = Duration::from_millis(15_000);

type FileStamp = Option<(SystemTime, u64)>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct HeaderProbeKey {
    tu: PathBuf,
    cwd: PathBuf,
    driver: PathBuf,
    sanitized_args: Vec<String>,
    effective_env: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct CachedVerifiedProbe {
    deps: BTreeMap<PathBuf, Vec<String>>,
    inconclusive: BTreeSet<PathBuf>,
    tu_stamp: FileStamp,
    dep_stamps: Vec<(PathBuf, FileStamp)>,
}

/// Shared, thread-safe cache for **verified** compiler `-E -H -dI` include-trace probes across
/// baseline discovery and semantic tool specializations in a single process. Inconclusive and
/// timed-out probes are never stored here so distinct edit requests retry on their own budget.
#[derive(Default)]
pub(crate) struct HeaderProbeCache {
    entries: Mutex<BTreeMap<HeaderProbeKey, CachedVerifiedProbe>>,
}

impl HeaderProbeCache {
    fn get_fresh(&self, key: &HeaderProbeKey, tu_path: &Path) -> Option<CompilerDepProbe> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.get(key)?;
        if is_cached_probe_fresh(entry, tu_path) {
            return Some(CompilerDepProbe::Complete {
                deps: entry.deps.clone(),
                inconclusive: entry.inconclusive.clone(),
            });
        }
        guard.remove(key);
        None
    }

    fn insert_verified(&self, key: HeaderProbeKey, entry: CachedVerifiedProbe) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key, entry);
    }
}

fn file_stamp(path: &Path) -> FileStamp {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

fn is_cached_probe_fresh(entry: &CachedVerifiedProbe, tu_path: &Path) -> bool {
    if file_stamp(tu_path) != entry.tu_stamp {
        return false;
    }
    entry
        .dep_stamps
        .iter()
        .all(|(path, stamp)| file_stamp(path) == *stamp)
}

/// Request-local cache for compiler include-trace probes shared across tools (`clang-tidy` and
/// `clang`) within one logical check request (`CheckEdit`, `CheckSession`, or `ComputeBaseline`)
/// and cleared at the start of every new request so failed or timed-out probes never leak across
/// distinct edit requests.
pub(crate) type RequestProbeCache = LookupCache<HeaderProbeKey, CompilerDepProbe>;

/// Optional `clang-tidy` configuration source applied to `-E -H` probes so effective
/// `ExtraArgsBefore` and `ExtraArgs` affect header entry identically to `clang-tidy`.
#[derive(Clone, Copy)]
pub(crate) struct TidyProbeConfig<'a> {
    pub(crate) tool: &'a Tool,
    pub(crate) cache: Option<&'a TidyConfigCache>,
    pub(crate) request_failures: Option<&'a RequestTidyFailureCache>,
}

/// Request-local shared lazy deadline across all semantic specializations (`clang-tidy` and
/// `clang`) within one logical check request (`CheckEdit` or `CheckSession`), reset at the start
/// of each new request via `begin_request`.
#[derive(Default)]
pub(crate) struct RequestProbeBudget {
    deadline: Mutex<Option<Instant>>,
}

impl RequestProbeBudget {
    pub(crate) fn clear(&self) {
        let mut guard = self
            .deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    pub(crate) fn deadline(&self, total_budget: Duration) -> Instant {
        let now = Instant::now();
        let mut guard = self
            .deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard.get_or_insert_with(|| now + total_budget)
    }

    pub(crate) fn remaining(&self, total_budget: Duration) -> Duration {
        let now = Instant::now();
        let deadline = self.deadline(total_budget);
        deadline.saturating_duration_since(now).min(total_budget)
    }

    pub(crate) fn is_exhausted(&self) -> bool {
        let guard = self
            .deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.is_some_and(|deadline| deadline.saturating_duration_since(Instant::now()).is_zero())
    }
}

/// Lazy bounded deadline shared across `clang-tidy --dump-config` queries and compiler `-E -H -dI`
/// probes within a single discovery context or logical request.
#[derive(Clone, Copy)]
pub(crate) struct ProbeBudget<'a> {
    budget: &'a RequestProbeBudget,
    per_probe_timeout: Duration,
    total_budget: Duration,
}

impl ProbeBudget<'_> {
    pub(crate) fn deadline(&self) -> Instant {
        self.budget.deadline(self.total_budget)
    }

    pub(crate) fn remaining(&self) -> Duration {
        self.budget.remaining(self.total_budget)
    }

    pub(crate) fn per_probe_timeout(&self) -> Duration {
        self.per_probe_timeout
    }

    pub(crate) fn is_exhausted(&self) -> bool {
        self.budget.is_exhausted()
    }
}

/// Per-request bounded context and cache for compiler `-E -H -dI -MD` include-trace probes.
/// The request deadline starts lazily only when the first actual subprocess executes (whether
/// `clang-tidy --dump-config` or `clang -E -H -dI`) so source-only checks never consume a later
/// header's probe budget.
pub(crate) struct HeaderProbeContext<'a> {
    project_root: PathBuf,
    host: &'a Host,
    path_dirs: &'a [PathBuf],
    base_env: &'a [(String, String)],
    per_probe_timeout: Duration,
    total_budget: Duration,
    shared_budget: Option<&'a RequestProbeBudget>,
    local_budget: RequestProbeBudget,
    shared: Option<&'a HeaderProbeCache>,
    request_cache: Option<&'a RequestProbeCache>,
    local_cache: RefCell<BTreeMap<HeaderProbeKey, CompilerDepProbe>>,
    tidy: Option<TidyProbeConfig<'a>>,
    runner: Option<&'a dyn CheckRunner>,
}

#[derive(Debug, Clone)]
pub(crate) enum CompilerDepProbe {
    /// Exit 0 with complete capture, verified `-dI` include events, and validated `probe:` `-MD`
    /// depfile: `inconclusive` => Inconclusive, `deps` => Included, Absent => Excluded.
    Complete {
        deps: BTreeMap<PathBuf, Vec<String>>,
        inconclusive: BTreeSet<PathBuf>,
    },
    /// Non-zero exit (not timed out, complete capture): partial include trace. Present =>
    /// DiagnosticOnly (may surface real compiler errors such as `#error`, but NEVER certifies
    /// passing coverage, uniqueness, or complete baseline coverage), Absent => Inconclusive.
    Partial(BTreeMap<PathBuf, Vec<String>>),
    Inconclusive,
}

impl<'a> HeaderProbeContext<'a> {
    /// Creates a bounded edit-phase probe context honoring `host` `[env]`, `base_env`,
    /// `tool_timeout`, and an optional shared cross-tool [`HeaderProbeCache`].
    pub(crate) fn new(
        project_root: &Path,
        host: &'a Host,
        path_dirs: &'a [PathBuf],
        base_env: &'a [(String, String)],
        tool_timeout: Duration,
        shared: Option<&'a HeaderProbeCache>,
    ) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            host,
            path_dirs,
            base_env,
            per_probe_timeout: tool_timeout.min(MAX_PROBE_TIMEOUT),
            total_budget: tool_timeout.min(MAX_TOTAL_PROBE_BUDGET),
            shared_budget: None,
            local_budget: RequestProbeBudget::default(),
            shared,
            request_cache: None,
            local_cache: RefCell::new(BTreeMap::new()),
            tidy: None,
            runner: None,
        }
    }

    /// Creates a bounded baseline-discovery probe context with an independent baseline budget.
    pub(crate) fn for_baseline(
        project_root: &Path,
        host: &'a Host,
        path_dirs: &'a [PathBuf],
        base_env: &'a [(String, String)],
        tool_timeout: Duration,
        shared: Option<&'a HeaderProbeCache>,
    ) -> Self {
        let mut ctx = Self::new(
            project_root,
            host,
            path_dirs,
            base_env,
            tool_timeout,
            shared,
        );
        ctx.per_probe_timeout = tool_timeout.min(BASELINE_PROBE_TIMEOUT);
        ctx.total_budget = tool_timeout.min(BASELINE_TOTAL_PROBE_BUDGET);
        ctx
    }

    pub(crate) fn with_request_cache(
        mut self,
        request_cache: Option<&'a RequestProbeCache>,
    ) -> Self {
        self.request_cache = request_cache;
        self
    }

    pub(crate) fn with_request_budget(
        mut self,
        request_budget: Option<&'a RequestProbeBudget>,
    ) -> Self {
        self.shared_budget = request_budget;
        self
    }

    pub(crate) fn with_tidy_config(mut self, tidy: TidyProbeConfig<'a>) -> Self {
        self.tidy = Some(tidy);
        self
    }

    pub(crate) fn with_runner(mut self, runner: &'a dyn CheckRunner) -> Self {
        self.runner = Some(runner);
        self
    }

    pub(crate) fn budget(&self) -> ProbeBudget<'_> {
        ProbeBudget {
            budget: self.shared_budget.unwrap_or(&self.local_budget),
            per_probe_timeout: self.per_probe_timeout,
            total_budget: self.total_budget,
        }
    }

    pub(crate) fn is_budget_exhausted(&self) -> bool {
        self.budget().is_exhausted()
    }

    fn get_request_cached(&self, key: &HeaderProbeKey) -> Option<CompilerDepProbe> {
        if let Some(req) = self.request_cache {
            req.get(key)
        } else {
            self.local_cache.borrow().get(key).cloned()
        }
    }

    fn put_request_cached(&self, key: HeaderProbeKey, value: CompilerDepProbe) {
        if let Some(req) = self.request_cache {
            req.insert(key, value);
        } else {
            self.local_cache.borrow_mut().insert(key, value);
        }
    }
}

pub(super) fn effective_env_for_entry(
    entry: &CompileEntry,
    probe: &HeaderProbeContext<'_>,
) -> Vec<(String, String)> {
    let mut merged: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in probe.base_env {
        merged.insert(k.clone(), v.clone());
    }
    for (k, v) in env::resolve(&entry.directory, probe.host).pairs() {
        merged.insert(k, v);
    }
    merged.into_iter().collect()
}

pub(super) fn probe_compiler_deps(
    entry: &CompileEntry,
    spellings: &[PathBuf],
    probe: &HeaderProbeContext<'_>,
) -> CompilerDepProbe {
    let Some(prog) = entry.arguments.first() else {
        return CompilerDepProbe::Inconclusive;
    };
    let Some(driver) = resolve_clang_driver(prog, &entry.directory, probe.path_dirs) else {
        return CompilerDepProbe::Inconclusive;
    };
    let (extra_before, extra_after) = if let Some(tidy) = probe.tidy {
        let budget = probe.budget();
        let lookup = TidyConfigLookup {
            project_root: &probe.project_root,
            tool: tidy.tool,
            host: probe.host,
            path_dirs: probe.path_dirs,
            tidy_configs: tidy.cache,
            request_failures: tidy.request_failures,
            budget: Some(&budget),
        };
        match resolve_unique_effective_tidy_config(entry, spellings, &lookup) {
            Ok(effective) => (effective.extra_args_before, effective.extra_args),
            Err(_) => return CompilerDepProbe::Inconclusive,
        }
    } else {
        (Vec::new(), Vec::new())
    };
    let Some((_, dep_args)) = sanitize_dep_args_with_extra(
        &entry.directory,
        &entry.arguments,
        &entry.file,
        &extra_before,
        &extra_after,
    ) else {
        return CompilerDepProbe::Inconclusive;
    };
    let tu_key = canonical_key(&entry.file);
    let effective_env = effective_env_for_entry(entry, probe);
    let key = HeaderProbeKey {
        tu: tu_key,
        cwd: canonical_key(&entry.directory),
        driver: canonical_key(&driver),
        sanitized_args: dep_args.clone(),
        effective_env: effective_env.clone(),
    };
    if let Some(cached) = probe.get_request_cached(&key) {
        return cached;
    }
    if let Some(shared) = probe.shared
        && let Some(cached) = shared.get_fresh(&key, &entry.file)
    {
        probe.put_request_cached(key, cached.clone());
        return cached;
    }
    let result = run_compiler_dep_probe(entry, &driver, dep_args, effective_env, probe);
    probe.put_request_cached(key.clone(), result.clone());
    if let Some(shared) = probe.shared
        && let CompilerDepProbe::Complete {
            ref deps,
            ref inconclusive,
        } = result
    {
        let dep_stamps = collect_dep_stamps(deps, &probe.project_root);
        shared.insert_verified(
            key,
            CachedVerifiedProbe {
                deps: deps.clone(),
                inconclusive: inconclusive.clone(),
                tu_stamp: file_stamp(&entry.file),
                dep_stamps,
            },
        );
    }
    result
}

fn collect_dep_stamps(
    deps: &BTreeMap<PathBuf, Vec<String>>,
    project_root: &Path,
) -> Vec<(PathBuf, FileStamp)> {
    let root_key = canonical_key(project_root);
    deps.keys()
        .filter(|path| path.starts_with(&root_key))
        .map(|path| (path.clone(), file_stamp(path)))
        .collect()
}
