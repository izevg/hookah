//! Header-to-TU resolution for semantic checks (`clang-tidy`, `clang -fsyntax-only`).
//!
//! Headers are never compiled standalone. Semantic tools certify header entry via bounded,
//! effective-environment Clang `-E -H -dI -MD -MF <depfile> -Wgnu-line-marker
//! -Wno-error=gnu-line-marker` probes using each row's sanitized flags, optional effective
//! `.clang-tidy` extra arguments, and original validated input spelling, preferring explicit
//! `[[cpp.test]]` mappings (including `test_sources` for header-only libraries) before a unique
//! same-stem TU.
//!
//! Evidence model and limitations:
//! - Executed include events are extracted from top-level lexical state of `-E -dI` stdout
//!   (ignoring string literals, raw string literals, character literals, and comments), matching
//!   full normalized directive target paths against C-unescaped (`\OOO`, `\xHH`, etc.) linemarker
//!   paths while tracking the active file stack and directive-resolution consistency.
//! - Every credited header must also be present in the validated `probe:` `-MD -MF` depfile (and,
//!   for non-`<built-in>` / non-`-include` includes, in Clang's `-H` trace on stderr). Note that
//!   `-MD -MF` can include lookup-only `__has_include` paths, so depfile presence alone never
//!   certifies entry without a matching executed `-dI` enter sequence.
//! - Source-supplied GNU line markers (`# <line> "<file>" <flags>`) trigger `-Wgnu-line-marker`
//!   (unless suppressed in source via `#pragma clang diagnostic ignored` or `-w`) and mark the
//!   probe inconclusive. Any `-H` trace entry not reconciled with a verified `-dI` + `-MD` entry
//!   is marked inconclusive for that header key regardless of depfile presence.
//! - Whenever a probe exits non-zero, times out, hits incomplete pipe capture, cannot resolve a
//!   header with filesystem semantics, or encounters conflicting database entries, it never
//!   certifies passing coverage, uniqueness, or complete baseline coverage.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hookah_application::ports::CheckRunner;
use hookah_domain::toolchain::{Arg, CommandSpec, Tool};

use crate::config::cpp::CppConfig;
use crate::config::env::{self, Host};
use crate::ecosystems::cpp::specialize::{
    RequestTidyFailureCache, TidyConfigCache, TidyConfigLookup,
    resolve_unique_effective_tidy_config,
};
use crate::ecosystems::cpp::tests::cmake::{is_make_ascii_whitespace, split_make_dep_words};
use crate::ecosystems::output::normalize;
use crate::process::ProcessRunner;
use crate::store::cache_dir::project_cache_dir;

use super::database::{
    CandidateEntry, CompilationDatabase, CompileEntry, LookupResult, canonical_key,
    canonical_key_from_canonical, join_entry_path,
};
use super::driver::{resolve_clang_driver, sanitize_dep_args_with_extra};

const HEADER_EXTS: &[&str] = &["h", "hh", "hpp", "hxx", "ipp", "tpp", "inl"];
const SOURCE_EXTS: &[&str] = &["c", "cc", "cpp", "cxx"];
const MAX_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);
const MAX_TOTAL_PROBE_BUDGET: Duration = Duration::from_millis(2_500);
const BASELINE_PROBE_TIMEOUT: Duration = Duration::from_millis(5_000);
const BASELINE_TOTAL_PROBE_BUDGET: Duration = Duration::from_millis(15_000);

type FileStamp = Option<(SystemTime, u64)>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HeaderProbeKey {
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
#[derive(Default)]
pub(crate) struct RequestProbeCache {
    entries: Mutex<BTreeMap<HeaderProbeKey, CompilerDepProbe>>,
}

impl RequestProbeCache {
    pub(crate) fn clear(&self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }

    fn get(&self, key: &HeaderProbeKey) -> Option<CompilerDepProbe> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(key).cloned()
    }

    fn insert(&self, key: HeaderProbeKey, value: CompilerDepProbe) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key, value);
    }
}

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
        guard.is_some_and(|deadline| Instant::now() >= deadline)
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
enum CompilerDepProbe {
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum IncludeStatus {
    Included(Vec<String>),
    DiagnosticOnly(Vec<String>),
    Excluded,
    Inconclusive,
}

enum HeaderCandidate<'a> {
    Unique {
        entry: &'a CompileEntry,
        spellings: &'a [PathBuf],
    },
    Ambiguous,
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

/// Resolved translation unit for a project-relative edit target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedTarget {
    /// Absolute path of the compiled translation unit present in `compile_commands.json`.
    pub(crate) tu_path: PathBuf,
    /// Optional regex matching both canonical absolute and relative header spellings for
    /// `clang-tidy --header-filter=...`.
    pub(crate) header_filter: Option<String>,
    /// True when header entry was observed only from a non-zero include-trace probe.
    /// Semantic tools may run to surface genuine compiler errors (such as `#error`), but an
    /// error-free run MUST report incomplete coverage instead of certifying a pass.
    pub(crate) uncertified_probe: bool,
}

/// Outcome of resolving a project-relative target to a compiled TU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TargetResolution {
    Resolved(ResolvedTarget),
    /// Deterministically uncovered (not in database, zero verified including TUs, or ambiguous
    /// across multiple verified including TUs).
    Uncovered(String),
    /// Coverage could not be determined (probe timeout, non-zero exit, conflicting database rows,
    /// unreplayable flags, or invalid `.clang-tidy` configuration).
    Inconclusive(String),
}

/// Returns `true` when `path` has a C/C++ header or include-fragment extension.
pub(crate) fn is_header(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| HEADER_EXTS.contains(&ext))
}

/// Returns `true` when `path` has a compiled C/C++ translation unit extension.
pub(crate) fn is_compiled_source(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| SOURCE_EXTS.contains(&ext))
}

/// Resolves a project-relative `target_rel` to a compiled TU in `db`, returning a human-readable
/// skip reason when the target cannot be checked safely.
pub(crate) fn resolve_target(
    root: &Path,
    target_rel: &str,
    cfg: &CppConfig,
    db: &CompilationDatabase,
    probe: &HeaderProbeContext<'_>,
) -> TargetResolution {
    let abs_target = normalize(&root.join(target_rel));
    if !is_header(&abs_target) {
        return match db.lookup(&abs_target) {
            LookupResult::Unique(entry) => TargetResolution::Resolved(ResolvedTarget {
                tu_path: entry.file.clone(),
                header_filter: None,
                uncertified_probe: false,
            }),
            LookupResult::Ambiguous => TargetResolution::Uncovered(format!(
                "{target_rel} has conflicting entries in compile_commands.json"
            )),
            LookupResult::NotFound => {
                TargetResolution::Uncovered(format!("{target_rel} is not in compile_commands.json"))
            }
        };
    }

    match resolve_header_tu(root, target_rel, &abs_target, cfg, db, probe) {
        HeaderResolution::Resolved(entry, raw_spellings, uncertified_probe) => {
            TargetResolution::Resolved(ResolvedTarget {
                tu_path: entry.file.clone(),
                header_filter: Some(build_header_filter(&abs_target, entry, &raw_spellings)),
                uncertified_probe,
            })
        }
        HeaderResolution::Uncovered(reason) => TargetResolution::Uncovered(reason),
        HeaderResolution::Inconclusive(reason) => TargetResolution::Inconclusive(reason),
    }
}

enum HeaderResolution<'a> {
    Resolved(&'a CompileEntry, Vec<String>, bool),
    Uncovered(String),
    Inconclusive(String),
}

fn resolve_header_tu<'a>(
    root: &Path,
    target_rel: &str,
    abs_header: &Path,
    cfg: &CppConfig,
    db: &'a CompilationDatabase,
    probe: &HeaderProbeContext<'_>,
) -> HeaderResolution<'a> {
    let header_key = canonical_key(abs_header);
    let (prod_candidates, test_candidates) = mapping_candidates(root, target_rel, cfg, db);
    if !prod_candidates.is_empty() || !test_candidates.is_empty() {
        let (verified_prod, inc_prod) =
            partition_including(prod_candidates, abs_header, &header_key, true, probe);
        if inc_prod {
            return HeaderResolution::Inconclusive(format!(
                "could not verify all mapped candidate translation units for {target_rel}"
            ));
        }
        if !verified_prod.is_empty() {
            return pick_unique_candidate(verified_prod, abs_header, target_rel);
        }
        let (verified_test, inc_test) =
            partition_including(test_candidates, abs_header, &header_key, true, probe);
        if inc_test {
            return HeaderResolution::Inconclusive(format!(
                "could not verify all mapped test translation units for {target_rel}"
            ));
        }
        if !verified_test.is_empty() {
            return pick_unique_candidate(verified_test, abs_header, target_rel);
        }
        return HeaderResolution::Uncovered(format!(
            "no mapped translation unit is verified to include {target_rel}"
        ));
    }

    let same_stem = same_stem_candidates(root, abs_header, db);
    let (verified, has_inconclusive) =
        partition_including(same_stem, abs_header, &header_key, false, probe);
    if has_inconclusive {
        return HeaderResolution::Inconclusive(format!(
            "could not verify all candidate translation units for {target_rel}"
        ));
    }
    if verified.is_empty() {
        return HeaderResolution::Uncovered(format!(
            "no compiled translation unit is verified to include {target_rel}"
        ));
    }
    pick_unique_candidate(verified, abs_header, target_rel)
}

fn mapping_candidates<'a>(
    root: &Path,
    target_rel: &str,
    cfg: &CppConfig,
    db: &'a CompilationDatabase,
) -> (Vec<HeaderCandidate<'a>>, Vec<HeaderCandidate<'a>>) {
    let wanted = normalized_rel(Path::new(target_rel));
    let mut prod = Vec::new();
    let mut tests = Vec::new();
    let mut seen_prod = BTreeSet::new();
    let mut seen_tests = BTreeSet::new();
    for mapping in &cfg.test {
        let mentions_header = mapping
            .sources
            .iter()
            .chain(&mapping.test_sources)
            .any(|src| normalized_rel(src) == wanted);
        if !mentions_header {
            continue;
        }
        collect_compiled_entries(root, &mapping.sources, db, &mut seen_prod, &mut prod);
        collect_compiled_entries(root, &mapping.test_sources, db, &mut seen_tests, &mut tests);
    }
    (prod, tests)
}

fn collect_compiled_entries<'a>(
    root: &Path,
    paths: &[PathBuf],
    db: &'a CompilationDatabase,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<HeaderCandidate<'a>>,
) {
    for src in paths {
        if !is_compiled_source(src) {
            continue;
        }
        let candidate = normalize(&root.join(src));
        let key = canonical_key(&candidate);
        match db.lookup_with_spellings(&candidate) {
            Some(CandidateEntry::Unique { entry, spellings })
                if seen.insert(canonical_key(&entry.file)) =>
            {
                out.push(HeaderCandidate::Unique { entry, spellings });
            }
            Some(CandidateEntry::Ambiguous(_)) if seen.insert(key) => {
                out.push(HeaderCandidate::Ambiguous);
            }
            _ => {}
        }
    }
}

fn spellings_match_stem(paths: &[PathBuf], root_key: &Path, stem: &std::ffi::OsStr) -> bool {
    paths.iter().any(|path| {
        is_compiled_source(path)
            && canonical_key(path).starts_with(root_key)
            && path.file_stem() == Some(stem)
    })
}

fn same_stem_candidates<'a>(
    root: &Path,
    abs_header: &Path,
    db: &'a CompilationDatabase,
) -> Vec<HeaderCandidate<'a>> {
    let Some(stem) = abs_header.file_stem() else {
        return Vec::new();
    };
    let root_key = canonical_key(root);
    let mut candidates: Vec<HeaderCandidate<'a>> = db
        .candidate_entries()
        .into_iter()
        .filter_map(|record| match record {
            CandidateEntry::Unique { entry, spellings }
                if spellings_match_stem(spellings, &root_key, stem) =>
            {
                Some(HeaderCandidate::Unique { entry, spellings })
            }
            CandidateEntry::Ambiguous(paths) if spellings_match_stem(paths, &root_key, stem) => {
                Some(HeaderCandidate::Ambiguous)
            }
            _ => None,
        })
        .collect();
    if db.has_unresolvable_stem(stem) {
        candidates.push(HeaderCandidate::Ambiguous);
    }
    candidates
}

struct IncludedCandidate<'a> {
    entry: &'a CompileEntry,
    spellings: &'a [PathBuf],
    raw_spellings: Vec<String>,
    diagnostic_only: bool,
}

fn partition_including<'a>(
    candidates: Vec<HeaderCandidate<'a>>,
    abs_header: &Path,
    header_key: &Path,
    allow_same_stem_tiebreak: bool,
    probe: &HeaderProbeContext<'_>,
) -> (Vec<IncludedCandidate<'a>>, bool) {
    let mut included = Vec::new();
    for candidate in candidates {
        let (entry, spellings) = match candidate {
            HeaderCandidate::Unique { entry, spellings } => (entry, spellings),
            HeaderCandidate::Ambiguous => return (included, true),
        };
        match entry_includes_header(entry, spellings, header_key, probe) {
            IncludeStatus::Included(raw_spellings) => {
                included.push(IncludedCandidate {
                    entry,
                    spellings,
                    raw_spellings,
                    diagnostic_only: false,
                });
                if is_already_ambiguous(&included, abs_header, allow_same_stem_tiebreak) {
                    return (included, false);
                }
            }
            IncludeStatus::DiagnosticOnly(raw_spellings) => {
                included.push(IncludedCandidate {
                    entry,
                    spellings,
                    raw_spellings,
                    diagnostic_only: true,
                });
                if is_already_ambiguous(&included, abs_header, allow_same_stem_tiebreak) {
                    return (included, false);
                }
            }
            IncludeStatus::Excluded => {}
            IncludeStatus::Inconclusive => return (included, true),
        }
    }
    (included, false)
}

fn is_already_ambiguous(
    included: &[IncludedCandidate<'_>],
    abs_header: &Path,
    allow_same_stem_tiebreak: bool,
) -> bool {
    if included.len() < 2 {
        return false;
    }
    if included.iter().any(|cand| cand.diagnostic_only) {
        return true;
    }
    if !allow_same_stem_tiebreak {
        return true;
    }
    let Some(stem) = abs_header.file_stem() else {
        return true;
    };
    let same_stem_count = included
        .iter()
        .filter(|cand| cand.spellings.iter().any(|p| p.file_stem() == Some(stem)))
        .count();
    same_stem_count >= 2
}

fn pick_unique_candidate<'a>(
    mut candidates: Vec<IncludedCandidate<'a>>,
    abs_header: &Path,
    target_rel: &str,
) -> HeaderResolution<'a> {
    if candidates.len() == 1 {
        let only = candidates.swap_remove(0);
        return HeaderResolution::Resolved(only.entry, only.raw_spellings, only.diagnostic_only);
    }
    if candidates.iter().any(|cand| cand.diagnostic_only) {
        return HeaderResolution::Inconclusive(format!(
            "header discovery probe exited non-zero across candidate translation units for {target_rel}"
        ));
    }
    if let Some(stem) = abs_header.file_stem() {
        let mut same_stem: Vec<_> = candidates
            .into_iter()
            .filter(|cand| cand.spellings.iter().any(|p| p.file_stem() == Some(stem)))
            .collect();
        if same_stem.len() == 1 {
            let only = same_stem.swap_remove(0);
            return HeaderResolution::Resolved(only.entry, only.raw_spellings, false);
        }
    }
    HeaderResolution::Uncovered(format!(
        "{target_rel} is included by multiple translation units; ambiguous context"
    ))
}

fn entry_includes_header(
    entry: &CompileEntry,
    spellings: &[PathBuf],
    header_key: &Path,
    probe: &HeaderProbeContext<'_>,
) -> IncludeStatus {
    match probe_compiler_deps(entry, spellings, probe) {
        CompilerDepProbe::Complete { deps, inconclusive } => {
            if inconclusive.contains(header_key) {
                IncludeStatus::Inconclusive
            } else if let Some(raw_spellings) = deps.get(header_key) {
                IncludeStatus::Included(raw_spellings.clone())
            } else {
                IncludeStatus::Excluded
            }
        }
        CompilerDepProbe::Partial(deps) => match deps.get(header_key) {
            Some(raw_spellings) => IncludeStatus::DiagnosticOnly(raw_spellings.clone()),
            None => IncludeStatus::Inconclusive,
        },
        CompilerDepProbe::Inconclusive => IncludeStatus::Inconclusive,
    }
}

fn effective_env_for_entry(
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

fn probe_compiler_deps(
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

struct TempDepfileGuard(PathBuf);

impl Drop for TempDepfileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn allocate_probe_depfile(project_root: &Path) -> Option<TempDepfileGuard> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let base = project_cache_dir(project_root).ok()?;
    fs::create_dir_all(&base).ok()?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    Some(TempDepfileGuard(base.join(format!(
        "header-probe-{}-{nanos}-{seq}.d",
        std::process::id()
    ))))
}

fn inject_depfile_flags(dep_args: Vec<String>, depfile: &Path) -> Vec<String> {
    let mut out = Vec::with_capacity(dep_args.len() + 9);
    let mut inserted = false;
    for arg in dep_args {
        if !inserted && arg == "-w" {
            // Strip `-w` during discovery probes so `-Wgnu-line-marker` is never silenced by
            // command-line warning suppression.
            continue;
        }
        let is_h = !inserted && arg == "-H";
        out.push(arg);
        if is_h {
            out.push("-dI".into());
            out.push("-fshow-skipped-includes".into());
            out.push("-MD".into());
            out.push("-MF".into());
            out.push(depfile.to_string_lossy().into_owned());
            out.push("-MT".into());
            out.push("probe".into());
            out.push("-Wgnu-line-marker".into());
            out.push("-Wno-error=gnu-line-marker".into());
            inserted = true;
        }
    }
    out
}

fn run_compiler_dep_probe(
    entry: &CompileEntry,
    driver: &Path,
    dep_args: Vec<String>,
    effective_env: Vec<(String, String)>,
    probe: &HeaderProbeContext<'_>,
) -> CompilerDepProbe {
    let budget = probe.budget();
    let deadline = budget.deadline();
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return CompilerDepProbe::Inconclusive;
    }
    let Some(depfile_guard) = allocate_probe_depfile(&probe.project_root) else {
        return CompilerDepProbe::Inconclusive;
    };
    let run_args = inject_depfile_flags(dep_args, &depfile_guard.0);
    let timeout = remaining.min(probe.per_probe_timeout);
    let spec = CommandSpec::new(
        driver.to_string_lossy(),
        run_args.into_iter().map(Arg::Literal).collect(),
        &entry.directory,
        timeout,
    )
    .with_env(effective_env);
    let run_result = match probe.runner {
        Some(custom) => custom.run(&spec, &[]),
        None => ProcessRunner.run_until(&spec, &[], deadline),
    };
    let Ok(output) = run_result else {
        return CompilerDepProbe::Inconclusive;
    };
    if output.timed_out
        || output.output_incomplete
        || stderr_has_gnu_line_marker_warning(&output.stderr)
    {
        return CompilerDepProbe::Inconclusive;
    }
    let opened_keys = fs::read_to_string(&depfile_guard.0)
        .ok()
        .and_then(|text| parse_make_depfile_keys(&entry.directory, &text));
    if output.exit_code == Some(0) && opened_keys.is_none() {
        return CompilerDepProbe::Inconclusive;
    }
    let di_parsed = parse_di_entered_paths(&output.stdout);
    if di_parsed.has_conflict {
        return CompilerDepProbe::Inconclusive;
    }
    if output.exit_code == Some(0) {
        reconcile_complete_probe(entry, &di_parsed, &output.stderr, opened_keys.as_ref())
    } else {
        reconcile_partial_probe(entry, &di_parsed, opened_keys.as_ref())
    }
}

fn canonicalize_probe_path(directory: &Path, raw: &str) -> Option<PathBuf> {
    let joined = join_entry_path(directory, raw);
    dunce::canonicalize(&joined)
        .ok()
        .map(canonical_key_from_canonical)
}

fn record_spelling(deps: &mut BTreeMap<PathBuf, Vec<String>>, key: PathBuf, raw: String) {
    let spellings = deps.entry(key).or_default();
    if !spellings.contains(&raw) {
        spellings.push(raw);
    }
}

fn reconcile_complete_probe(
    entry: &CompileEntry,
    di_parsed: &DiParseResult,
    stderr: &str,
    opened_keys: Option<&BTreeSet<PathBuf>>,
) -> CompilerDepProbe {
    let h_entries = parse_include_trace_entries(stderr);
    if h_entries.len() != di_parsed.source_events.len() {
        return CompilerDepProbe::Inconclusive;
    }
    let mut deps: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for cmd_path in &di_parsed.cmd_entered {
        let Some(key) = canonicalize_probe_path(&entry.directory, cmd_path) else {
            return CompilerDepProbe::Inconclusive;
        };
        if opened_keys.is_some_and(|opened| !opened.contains(&key)) {
            return CompilerDepProbe::Inconclusive;
        }
        record_spelling(&mut deps, key, cmd_path.clone());
    }
    for (event, (h_depth, h_path)) in di_parsed.source_events.iter().zip(h_entries) {
        if h_depth != event.depth {
            return CompilerDepProbe::Inconclusive;
        }
        let Some(h_key) = canonicalize_probe_path(&entry.directory, &h_path) else {
            return CompilerDepProbe::Inconclusive;
        };
        if let Some(ref di_path) = event.entered_path {
            let Some(di_key) = canonicalize_probe_path(&entry.directory, di_path) else {
                return CompilerDepProbe::Inconclusive;
            };
            if di_key != h_key || opened_keys.is_some_and(|opened| !opened.contains(&di_key)) {
                return CompilerDepProbe::Inconclusive;
            }
            record_spelling(&mut deps, di_key.clone(), di_path.clone());
            record_spelling(&mut deps, di_key, h_path);
        }
    }
    CompilerDepProbe::Complete {
        deps,
        inconclusive: BTreeSet::new(),
    }
}

fn reconcile_partial_probe(
    entry: &CompileEntry,
    di_parsed: &DiParseResult,
    opened_keys: Option<&BTreeSet<PathBuf>>,
) -> CompilerDepProbe {
    let mut deps: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    let all_entered = di_parsed.cmd_entered.iter().chain(
        di_parsed
            .source_events
            .iter()
            .filter_map(|e| e.entered_path.as_ref()),
    );
    for raw in all_entered {
        let Some(key) = canonicalize_probe_path(&entry.directory, raw) else {
            return CompilerDepProbe::Inconclusive;
        };
        if opened_keys.is_some_and(|opened| !opened.contains(&key)) {
            return CompilerDepProbe::Inconclusive;
        }
        record_spelling(&mut deps, key, raw.clone());
    }
    CompilerDepProbe::Partial(deps)
}

fn stderr_has_gnu_line_marker_warning(stderr: &str) -> bool {
    stderr
        .lines()
        .any(|line| line.contains("[-Wgnu-line-marker]"))
}

fn parse_make_depfile_keys(directory: &Path, dep_text: &str) -> Option<BTreeSet<PathBuf>> {
    let mut joined = String::with_capacity(dep_text.len());
    for raw_line in dep_text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(prefix) = line.strip_suffix('\\') {
            joined.push_str(prefix);
            joined.push(' ');
        } else {
            joined.push_str(line);
            joined.push('\n');
        }
    }
    let mut keys = BTreeSet::new();
    let mut saw_probe_rule = false;
    for line in joined.lines() {
        let trimmed = line.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (lhs, rhs) = split_depfile_colon(trimmed)?;
        let lhs_words = split_make_dep_words(lhs);
        if lhs_words.as_slice() != ["probe"] {
            return None;
        }
        saw_probe_rule = true;
        for word in split_make_dep_words(rhs) {
            let path = join_entry_path(directory, &word);
            let canon = dunce::canonicalize(&path).ok()?;
            keys.insert(canonical_key_from_canonical(canon));
        }
    }
    saw_probe_rule.then_some(keys)
}

fn split_depfile_colon(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut chars = line.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if ch == '\\' {
            chars.next();
        } else if ch == ':' {
            let drive = match &bytes[..i] {
                [letter] => letter.is_ascii_alphabetic(),
                [.., space, letter] => space.is_ascii_whitespace() && letter.is_ascii_alphabetic(),
                _ => false,
            };
            if drive && matches!(chars.peek(), Some((_, '/' | '\\'))) {
                continue;
            }
            return Some((&line[..i], &line[i + 1..]));
        }
    }
    None
}

/// Parses Clang `-H` include trace lines (`^(\.+) (<raw_path>)$`) from stderr without any Make
/// unescaping, preserving `(depth, raw_path)` verbatim while skipping macOS SDK `SDKSettings.json`
/// metadata entries.
fn parse_include_trace_entries(stderr: &str) -> Vec<(usize, String)> {
    let mut entries = Vec::new();
    for raw_line in stderr.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let dot_count = line.bytes().take_while(|&b| b == b'.').count();
        if dot_count == 0 {
            continue;
        }
        if let Some(path) = line[dot_count..].strip_prefix(' ')
            && !path.is_empty()
            && !is_sdk_metadata_trace_entry(path)
        {
            entries.push((dot_count, path.to_owned()));
        }
    }
    entries
}

fn is_sdk_metadata_trace_entry(raw: &str) -> bool {
    Path::new(raw)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "SDKSettings.json")
}

struct DiDirective {
    is_include_next: bool,
    is_angled: bool,
    target_path: String,
    source_event_idx: Option<usize>,
}

struct DiSourceEvent {
    depth: usize,
    entered_path: Option<String>,
}

struct DiParseResult {
    source_events: Vec<DiSourceEvent>,
    cmd_entered: Vec<String>,
    has_conflict: bool,
}

enum DiEnterState {
    Idle,
    AfterDirective(DiDirective),
    AfterIncluderReset(DiDirective),
}

enum LexState {
    Normal,
    BlockComment,
    RawString(String),
}

/// Scans `clang -E -dI` stdout in C/C++ lexical state so text inside raw string literals
/// (`R"delim(...)delim"`), string/character literals, or comments is never treated as a
/// preprocessor directive or linemarker.
fn extract_top_level_preprocessor_lines(stdout: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut state = LexState::Normal;
    for raw_line in stdout.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if matches!(state, LexState::Normal) {
            let trimmed = line.trim_start_matches(is_make_ascii_whitespace);
            if trimmed.starts_with('#') {
                out.push(line);
                continue;
            }
        }
        advance_lex_state(line, &mut state);
    }
    out
}

fn advance_lex_state(line: &str, state: &mut LexState) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let start = i;
        match state {
            LexState::BlockComment => i = advance_block_comment(bytes, i, state),
            LexState::RawString(delim) => {
                if let Some(next) = match_raw_string_end(bytes, i, delim) {
                    *state = LexState::Normal;
                    i = next;
                } else {
                    i += 1;
                }
            }
            LexState::Normal => match advance_normal_byte(bytes, i, state) {
                Some(next) => i = next,
                None => return,
            },
        }
        debug_assert!(i > start, "lexer must consume at least one byte");
    }
}

fn advance_block_comment(bytes: &[u8], i: usize, state: &mut LexState) -> usize {
    if bytes[i..].starts_with(b"*/") {
        *state = LexState::Normal;
        i + 2
    } else {
        i + 1
    }
}

fn match_raw_string_end(bytes: &[u8], i: usize, delim: &str) -> Option<usize> {
    let rest = bytes[i..]
        .strip_prefix(b")")?
        .strip_prefix(delim.as_bytes())?
        .strip_prefix(b"\"")?;
    Some(bytes.len() - rest.len())
}

fn advance_normal_byte(bytes: &[u8], i: usize, state: &mut LexState) -> Option<usize> {
    match bytes[i] {
        b'/' if bytes.get(i + 1) == Some(&b'/') => None,
        b'/' if bytes.get(i + 1) == Some(&b'*') => {
            *state = LexState::BlockComment;
            Some(i + 2)
        }
        b'R' if bytes.get(i + 1) == Some(&b'"') && is_raw_string_prefix_boundary(bytes, i) => {
            if let Some((delim, body_start)) = parse_raw_string_header(bytes, i + 2) {
                *state = LexState::RawString(delim);
                Some(body_start)
            } else {
                Some(i + 1)
            }
        }
        b'"' => Some(skip_quoted_literal(bytes, i + 1, b'"')),
        b'\'' if !is_digit_separator(bytes, i) => Some(skip_quoted_literal(bytes, i + 1, b'\'')),
        _ => Some(i + 1),
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_raw_string_prefix_boundary(bytes: &[u8], r_idx: usize) -> bool {
    let prefix = &bytes[..r_idx];
    let before = match prefix {
        [before @ .., b'u', b'8'] | [before @ .., b'L' | b'u' | b'U'] => before,
        _ => prefix,
    };
    before.last().is_none_or(|&b| !is_ident_byte(b))
}

fn parse_raw_string_header(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    // A C++ raw delimiter has at most 16 bytes before the opening parenthesis.
    for (offset, &b) in bytes[start..].iter().take(17).enumerate() {
        if b == b'(' {
            let end = start + offset;
            let delim = std::str::from_utf8(&bytes[start..end]).ok()?.to_owned();
            return Some((delim, end + 1));
        }
        if b.is_ascii_whitespace() || matches!(b, b')' | b'\\') {
            return None;
        }
    }
    None
}

fn is_digit_separator(bytes: &[u8], quote_idx: usize) -> bool {
    bytes[..quote_idx].last().is_some_and(u8::is_ascii_hexdigit)
        && bytes.get(quote_idx + 1).is_some_and(u8::is_ascii_hexdigit)
}

fn skip_quoted_literal(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut tail = bytes[start..].iter();
    while let Some(&b) = tail.next() {
        if b == b'\\' {
            tail.next();
        } else if b == quote {
            break;
        }
    }
    bytes.len() - tail.len()
}

/// Extracts header paths entered by an actual executed `#include`, `#include_next`, `#import`, or
/// `-include` directive from top-level lexical state of `clang -E -dI` stdout.
///
/// Clang emits a 3-line sequence for every real header entry:
/// 1. `#<dir> <target> /* clang -E -dI */`
/// 2. `# <line> "<includer>"` (no enter/return flags, matching the active file on the stack)
/// 3. `# 1 "<entered_path>" 1` (enter flag `1`, whose decoded path ends with `<target>`'s
///    normalized path components)
///
/// Repeated non-`#include_next` directives from the same includer with the same target must
/// resolve consistently; conflicting destinations mark `has_conflict = true` so callers fail
/// closed as inconclusive.
fn parse_di_entered_paths(stdout: &str) -> DiParseResult {
    let mut source_events: Vec<DiSourceEvent> = Vec::new();
    let mut cmd_entered: Vec<String> = Vec::new();
    let mut has_conflict = false;
    let mut state = DiEnterState::Idle;
    let mut file_stack: Vec<String> = Vec::new();
    let mut resolved_directives: BTreeMap<(String, bool, String), String> = BTreeMap::new();

    for line in extract_top_level_preprocessor_lines(stdout) {
        if pragma_suppresses_line_marker(line) {
            has_conflict = true;
            state = DiEnterState::Idle;
            continue;
        }
        if let Some(mut directive) = parse_di_include_directive(line) {
            let in_cmd_context = is_in_cmd_context(&file_stack);
            if !in_cmd_context {
                let depth = file_stack.len().max(1);
                directive.source_event_idx = Some(source_events.len());
                source_events.push(DiSourceEvent {
                    depth,
                    entered_path: None,
                });
            }
            state = DiEnterState::AfterDirective(directive);
            continue;
        }
        if let Some((line_num, path, flags)) = parse_linemarker(line) {
            let has_enter = flags.contains(&"1");
            let has_return = flags.contains(&"2");
            let in_cmd_context = is_in_cmd_context(&file_stack);
            let current_includer = file_stack.last().cloned().unwrap_or_default();

            state = step_di_linemarker(
                state,
                &DiLinemarkerStep {
                    line_num,
                    path: &path,
                    has_enter,
                    has_return,
                    in_cmd_context,
                    current_includer: &current_includer,
                    stack_empty: file_stack.is_empty(),
                },
                &mut resolved_directives,
                &mut source_events,
                &mut cmd_entered,
                &mut has_conflict,
            );
            update_file_stack(&mut file_stack, path, has_enter, has_return);
            continue;
        }
        state = DiEnterState::Idle;
    }

    DiParseResult {
        source_events,
        cmd_entered,
        has_conflict,
    }
}

fn is_in_cmd_context(file_stack: &[String]) -> bool {
    file_stack
        .iter()
        .any(|f| matches!(f.as_str(), "<built-in>" | "<command line>"))
}

fn pragma_suppresses_line_marker(line: &str) -> bool {
    let trimmed = line.trim_start_matches(is_make_ascii_whitespace);
    let Some(after_hash) = trimmed.strip_prefix('#') else {
        return false;
    };
    let after_hash = after_hash.trim_start_matches(is_make_ascii_whitespace);
    let Some(rest) = after_hash.strip_prefix("pragma") else {
        return false;
    };
    if !rest.starts_with(is_make_ascii_whitespace) {
        return false;
    }
    rest.contains("diagnostic")
        && rest.contains("ignored")
        && (rest.contains("-Wgnu-line-marker")
            || rest.contains("\"-Wgnu\"")
            || rest.contains("\"-Weverything\""))
}

struct DiLinemarkerStep<'a> {
    line_num: u32,
    path: &'a str,
    has_enter: bool,
    has_return: bool,
    in_cmd_context: bool,
    current_includer: &'a str,
    stack_empty: bool,
}

fn is_includer_reset(step: &DiLinemarkerStep<'_>) -> bool {
    !step.has_enter && !step.has_return && (step.stack_empty || step.path == step.current_includer)
}

fn is_file_enter(step: &DiLinemarkerStep<'_>) -> bool {
    step.line_num == 1
        && step.has_enter
        && !(step.path.starts_with('<') && step.path.ends_with('>'))
}

fn step_di_linemarker(
    state: DiEnterState,
    step: &DiLinemarkerStep<'_>,
    resolved_directives: &mut BTreeMap<(String, bool, String), String>,
    source_events: &mut [DiSourceEvent],
    cmd_entered: &mut Vec<String>,
    has_conflict: &mut bool,
) -> DiEnterState {
    match state {
        DiEnterState::AfterDirective(directive) if is_includer_reset(step) => {
            DiEnterState::AfterIncluderReset(directive)
        }
        DiEnterState::AfterDirective(directive) if step.in_cmd_context && is_file_enter(step) => {
            record_di_entry(
                &directive,
                step,
                resolved_directives,
                source_events,
                cmd_entered,
                has_conflict,
            );
            DiEnterState::Idle
        }
        DiEnterState::AfterIncluderReset(directive) if is_file_enter(step) => {
            record_di_entry(
                &directive,
                step,
                resolved_directives,
                source_events,
                cmd_entered,
                has_conflict,
            );
            DiEnterState::Idle
        }
        _ => DiEnterState::Idle,
    }
}

fn record_di_entry(
    directive: &DiDirective,
    step: &DiLinemarkerStep<'_>,
    resolved_directives: &mut BTreeMap<(String, bool, String), String>,
    source_events: &mut [DiSourceEvent],
    cmd_entered: &mut Vec<String>,
    has_conflict: &mut bool,
) {
    if !di_target_matches(&directive.target_path, step.path) {
        return;
    }
    let norm_entered = normalized_path_segments(step.path).join("/");
    if !directive.is_include_next {
        let target_key = normalized_path_segments(&directive.target_path).join("/");
        let lookup_key = (
            step.current_includer.to_owned(),
            directive.is_angled,
            target_key,
        );
        if let Some(prev) = resolved_directives.get(&lookup_key) {
            if prev != &norm_entered {
                *has_conflict = true;
            }
        } else {
            resolved_directives.insert(lookup_key, norm_entered);
        }
    }
    if step.in_cmd_context {
        cmd_entered.push(step.path.to_owned());
    } else if let Some(idx) = directive.source_event_idx
        && let Some(event) = source_events.get_mut(idx)
    {
        event.entered_path = Some(step.path.to_owned());
    }
}

fn update_file_stack(stack: &mut Vec<String>, path: String, has_enter: bool, has_return: bool) {
    if has_enter {
        stack.push(path);
        return;
    }
    if has_return {
        stack.pop();
    }
    if let Some(top) = stack.last_mut() {
        *top = path;
    } else {
        stack.push(path);
    }
}

fn parse_di_include_directive(line: &str) -> Option<DiDirective> {
    const MARKER: &str = " /* clang -E -dI */";
    let body = line.strip_suffix(MARKER)?;
    let trimmed = body.trim_start_matches(is_make_ascii_whitespace);
    let after_hash = trimmed.strip_prefix('#')?;
    let after_hash = after_hash.trim_start_matches(is_make_ascii_whitespace);
    let (is_include_next, rest) = after_hash
        .strip_prefix("include_next")
        .map(|r| (true, r))
        .or_else(|| {
            after_hash
                .strip_prefix("include")
                .or_else(|| after_hash.strip_prefix("import"))
                .map(|r| (false, r))
        })?;
    let rest = rest.trim_matches(is_make_ascii_whitespace);
    let (is_angled, target) = rest
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(|quoted| (false, quoted))
        .or_else(|| {
            rest.strip_prefix('<')
                .and_then(|s| s.strip_suffix('>'))
                .map(|angled| (true, angled))
        })?;
    if target.is_empty() {
        return None;
    }
    Some(DiDirective {
        is_include_next,
        is_angled,
        target_path: target.to_owned(),
        source_event_idx: None,
    })
}

fn normalized_path_segments(raw: &str) -> Vec<&str> {
    raw.split(['/', '\\'])
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect()
}

fn di_target_matches(expected_target: &str, entered_path: &str) -> bool {
    let target_segs = normalized_path_segments(expected_target);
    let entered_segs = normalized_path_segments(entered_path);
    if target_segs.is_empty() || entered_segs.len() < target_segs.len() {
        return false;
    }
    let tail = &entered_segs[entered_segs.len() - target_segs.len()..];
    tail.iter().zip(&target_segs).all(|(actual, expected)| {
        if cfg!(any(windows, target_os = "macos")) {
            actual.eq_ignore_ascii_case(expected)
        } else {
            actual == expected
        }
    })
}

fn parse_linemarker(line: &str) -> Option<(u32, String, Vec<&str>)> {
    let rest = line.strip_prefix("# ")?;
    let (num_str, after_num) = rest.split_once(' ')?;
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let line_num = num_str.parse::<u32>().ok()?;
    let after_quote = after_num.strip_prefix('"')?;
    let (path, tail) = parse_c_quoted_string(after_quote)?;
    if path.is_empty() {
        return None;
    }
    let flags: Vec<&str> = tail
        .split(is_make_ascii_whitespace)
        .filter(|s| !s.is_empty())
        .collect();
    Some((line_num, path, flags))
}

fn parse_c_quoted_string(rest: &str) -> Option<(String, &str)> {
    let mut bytes = rest.bytes().peekable();
    let mut out = Vec::with_capacity(rest.len());
    while let Some(b) = bytes.next() {
        match b {
            b'"' => {
                return Some((
                    String::from_utf8(out).ok()?,
                    &rest[rest.len() - bytes.len()..],
                ));
            }
            b'\\' => out.push(decode_c_escape(&mut bytes)?),
            _ => out.push(b),
        }
    }
    None
}

const SIMPLE_C_ESCAPES: &[(u8, u8)] = &[
    (b'\\', b'\\'),
    (b'"', b'"'),
    (b'\'', b'\''),
    (b'?', b'?'),
    (b'a', 0x07),
    (b'b', 0x08),
    (b'f', 0x0c),
    (b'n', b'\n'),
    (b'r', b'\r'),
    (b't', b'\t'),
    (b'v', 0x0b),
];

fn decode_c_escape(bytes: &mut std::iter::Peekable<std::str::Bytes<'_>>) -> Option<u8> {
    let esc = *bytes.peek()?;
    let (radix, limit) = match esc {
        b'0'..=b'7' => (8, 3),
        b'x' => {
            bytes.next();
            (16, 2)
        }
        _ => {
            bytes.next();
            let mapped = SIMPLE_C_ESCAPES
                .iter()
                .find_map(|&(k, v)| (k == esc).then_some(v));
            return Some(mapped.unwrap_or(esc));
        }
    };
    let mut value = char::from(bytes.next()?).to_digit(radix)?;
    for _ in 1..limit {
        let Some(digit) = bytes.peek().and_then(|&b| char::from(b).to_digit(radix)) else {
            break;
        };
        bytes.next();
        value = value * radix + digit;
    }
    u8::try_from(value).ok()
}

fn normalized_rel(path: &Path) -> String {
    normalize(path).to_string_lossy().replace('\\', "/")
}

/// Builds a `clang-tidy --header-filter=...` regex that matches canonical absolute, normalized
/// absolute, unnormalized absolute (`<tu_dir>/../include/a.hpp` and `<entry_dir>/../include/a.hpp`),
/// `entry.directory`-relative spellings, and any raw unescaped header spellings captured from
/// verified `-dI` enter markers and Clang `-H` trace lines (preserving transitive
/// `../mid/../include/a.hpp`, `$`/`#` characters, dot-segment `./`, non-ASCII UTF-8, and symlink
/// alias chains without Make unescaping).
pub(crate) fn build_header_filter(
    abs_header: &Path,
    entry: &CompileEntry,
    raw_spellings: &[String],
) -> String {
    let canon_header = dunce::canonicalize(abs_header).unwrap_or_else(|_| normalize(abs_header));
    let norm_header = normalize(abs_header);
    let canon_dir =
        dunce::canonicalize(&entry.directory).unwrap_or_else(|_| normalize(&entry.directory));
    let norm_dir = normalize(&entry.directory);
    let canon_tu = dunce::canonicalize(&entry.file).unwrap_or_else(|_| normalize(&entry.file));
    let norm_tu = normalize(&entry.file);
    let mut patterns = BTreeSet::new();

    for raw in raw_spellings {
        let raw_path = Path::new(raw);
        push_exact_path_pattern(&mut patterns, raw_path);
        if raw_path.is_relative() {
            push_relative_path_pattern(&mut patterns, raw_path);
            push_exact_path_pattern(&mut patterns, &canon_dir.join(raw_path));
            push_exact_path_pattern(&mut patterns, &norm_dir.join(raw_path));
        } else if let Ok(rel) = raw_path
            .strip_prefix(&canon_dir)
            .or_else(|_| raw_path.strip_prefix(&norm_dir))
        {
            push_relative_path_pattern(&mut patterns, rel);
        }
    }
    push_exact_path_pattern(&mut patterns, &canon_header);
    push_exact_path_pattern(&mut patterns, &norm_header);
    push_dir_and_tu_patterns(&mut patterns, &canon_dir, &canon_tu, &canon_header, true);
    push_dir_and_tu_patterns(&mut patterns, &norm_dir, &norm_tu, &norm_header, false);

    let items: Vec<String> = patterns.into_iter().collect();
    match items.as_slice() {
        [] => escape_header_filter(abs_header),
        [single] => single.clone(),
        many => format!("({})", many.join("|")),
    }
}

fn push_dir_and_tu_patterns(
    patterns: &mut BTreeSet<String>,
    dir: &Path,
    tu: &Path,
    header: &Path,
    include_relative: bool,
) {
    if let Some(rel) = diff_paths(dir, header) {
        push_exact_path_pattern(patterns, &dir.join(&rel));
        if include_relative {
            push_relative_path_pattern(patterns, &rel);
        }
    }
    if let Some(tu_dir) = tu.parent()
        && let Some(hdr_from_tu) = diff_paths(tu_dir, header)
    {
        push_exact_path_pattern(patterns, &tu_dir.join(&hdr_from_tu));
        if include_relative && let Some(tu_rel_dir) = diff_paths(dir, tu_dir) {
            let combined = if tu_rel_dir.as_os_str().is_empty() {
                hdr_from_tu
            } else {
                tu_rel_dir.join(hdr_from_tu)
            };
            push_relative_path_pattern(patterns, &combined);
        }
    }
}

fn push_exact_path_pattern(out: &mut BTreeSet<String>, path: &Path) {
    let raw = path.to_string_lossy();
    if !raw.is_empty() {
        out.insert(format!("^{}$", escape_path_regex_for(&raw, cfg!(windows))));
    }
}

fn push_relative_path_pattern(out: &mut BTreeSet<String>, rel: &Path) {
    if let Some(pattern) = format_relative_path_pattern(rel, cfg!(windows)) {
        out.insert(pattern);
    }
}

fn format_relative_path_pattern(rel: &Path, windows: bool) -> Option<String> {
    let text = rel.to_string_lossy().replace('\\', "/");
    let trimmed = text.trim_start_matches("./");
    if trimmed.is_empty() {
        return None;
    }
    let sep = if windows { r"[/\\]" } else { "/" };
    let body = escape_path_regex_for(trimmed, windows);
    Some(format!(r"^(\.{sep})?{body}$"))
}

fn escape_path_regex_for(raw: &str, windows: bool) -> String {
    if windows {
        let mut out = String::with_capacity(raw.len() + 16);
        for ch in raw.chars() {
            if matches!(ch, '/' | '\\') {
                out.push_str(r"[/\\]");
            } else {
                push_escaped_char(&mut out, ch);
            }
        }
        out
    } else {
        escape_regex(raw)
    }
}

fn diff_paths(from: &Path, to: &Path) -> Option<PathBuf> {
    let from_parts: Vec<Component<'_>> = from.components().collect();
    let to_parts: Vec<Component<'_>> = to.components().collect();
    if from_parts.first() != to_parts.first() {
        return None;
    }
    let common = from_parts
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = PathBuf::new();
    for _ in common..from_parts.len() {
        out.push("..");
    }
    for comp in &to_parts[common..] {
        out.push(comp.as_os_str());
    }
    Some(out)
}

/// Escapes regex metacharacters in `abs_header` for `clang-tidy --header-filter=...`.
pub(crate) fn escape_header_filter(abs_header: &Path) -> String {
    let resolved = dunce::canonicalize(abs_header).unwrap_or_else(|_| normalize(abs_header));
    escape_regex(&resolved.to_string_lossy())
}

/// Escapes every regex metacharacter in `raw`.
pub(crate) fn escape_regex(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        push_escaped_char(&mut escaped, ch);
    }
    escaped
}

fn push_escaped_char(out: &mut String, ch: char) {
    if matches!(
        ch,
        '.' | '^' | '$' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '*' | '+' | '?' | '\\'
    ) {
        out.push('\\');
    }
    out.push(ch);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hookah_application::error::PortError;
    use hookah_application::ports::ProcessOutput;

    use crate::config::cpp::CppTestMapping;
    use crate::ecosystems::cpp::compilation::database::DatabaseLocation;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-cpp-hdr-{label}-{}-{}",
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

        fn fake_clangxx(&self) -> PathBuf {
            let exe = if cfg!(windows) {
                "clang++.exe"
            } else {
                "clang++"
            };
            let path = self.write(&format!("bin/{exe}"), "");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }

        fn db(&self, entries: serde_json::Value) -> CompilationDatabase {
            let loc = DatabaseLocation {
                db_path: self.0.join("build/compile_commands.json"),
                build_dir: self.0.join("build"),
            };
            CompilationDatabase::parse(&entries.to_string(), loc).unwrap()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn empty_host() -> Host {
        Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        }
    }

    type StubDepOutputs = BTreeMap<PathBuf, (ProcessOutput, String)>;

    struct StubDepRunner {
        outputs: StubDepOutputs,
        calls: AtomicUsize,
    }

    impl StubDepRunner {
        fn new(outputs: StubDepOutputs) -> Self {
            Self {
                outputs,
                calls: AtomicUsize::new(0),
            }
        }
    }

    fn stub_dep_empty(tu: &Path) -> (PathBuf, (ProcessOutput, String)) {
        (
            canonical_key(tu),
            (
                ProcessOutput {
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                    output_incomplete: false,
                },
                format!("probe: {}\n", tu.to_string_lossy().replace('\\', "/")),
            ),
        )
    }

    fn stub_dep_with_header(tu: &Path, dep: &Path) -> (PathBuf, (ProcessOutput, String)) {
        let tu_str = tu.to_string_lossy().replace('\\', "/");
        let dep_str = dep.to_string_lossy().replace('\\', "/");
        let di_stdout = format!(
            "#include \"{dep_str}\" /* clang -E -dI */\n# 1 \"{tu_str}\"\n# 1 \"{dep_str}\" 1\n# 2 \"{tu_str}\" 2\n"
        );
        (
            canonical_key(tu),
            (
                ProcessOutput {
                    exit_code: Some(0),
                    stdout: di_stdout,
                    stderr: format!(". {dep_str}\n"),
                    timed_out: false,
                    output_incomplete: false,
                },
                format!("probe: {tu_str} {dep_str}\n"),
            ),
        )
    }

    fn stub_dep_timeout(tu: &Path) -> (PathBuf, (ProcessOutput, String)) {
        (
            canonical_key(tu),
            (
                ProcessOutput {
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: true,
                    output_incomplete: false,
                },
                format!("probe: {}\n", tu.display()),
            ),
        )
    }

    impl CheckRunner for StubDepRunner {
        fn run(&self, spec: &CommandSpec, targets: &[String]) -> Result<ProcessOutput, PortError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let args = spec.expand_args(targets);
            let input = args.last().cloned().unwrap_or_default();
            let key = canonical_key(&join_entry_path(&spec.cwd, &input));
            let mf_path = args
                .iter()
                .position(|a| a == "-MF")
                .and_then(|idx| args.get(idx + 1));
            Ok(self
                .outputs
                .get(&key)
                .map(|(out, dep_payload)| {
                    let _ = mf_path.map(|path| fs::write(path, dep_payload));
                    out.clone()
                })
                .unwrap_or_else(|| ProcessOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "unmatched stub TU".into(),
                    timed_out: false,
                    output_incomplete: false,
                }))
        }
    }

    fn resolve_with_stub(
        dir: &Dir,
        target_rel: &str,
        cfg: &CppConfig,
        db: &CompilationDatabase,
        runner: &dyn CheckRunner,
    ) -> TargetResolution {
        dir.fake_clangxx();
        let host = empty_host();
        let path_dirs = [dir.0.join("bin")];
        let probe =
            HeaderProbeContext::new(&dir.0, &host, &path_dirs, &[], Duration::from_secs(5), None)
                .with_runner(runner);
        resolve_target(&dir.0, target_rel, cfg, db, &probe)
    }

    #[test]
    fn resolve_target_returns_direct_tu_for_compiled_source() {
        let dir = Dir::new("direct");
        let foo = dir.write("src/foo.cpp", "int foo() { return 0; }\n");
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": foo.to_string_lossy(),
            "arguments": ["clang++", foo.to_string_lossy()]
        }]));
        let runner = StubDepRunner::new(BTreeMap::new());

        let resolved = resolve_with_stub(&dir, "src/foo.cpp", &CppConfig::default(), &db, &runner);

        assert_eq!(
            resolved,
            TargetResolution::Resolved(ResolvedTarget {
                tu_path: foo,
                header_filter: None,
                uncertified_probe: false,
            })
        );
        assert_eq!(runner.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn resolve_target_skips_unrelated_first_source_and_picks_verified_including_source() {
        let dir = Dir::new("unrelated-first");
        let hdr = dir.write("include/a.hpp", "int a();\n");
        let x = dir.write("src/x.cpp", "int x() { return 0; }\n");
        let a = dir.write("src/a.cpp", "#include \"a.hpp\"\nint a() { return 1; }\n");
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([
            {"directory": dir.0.join("build").to_string_lossy(), "file": x.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), x.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), a.to_string_lossy()]}
        ]));
        let cfg = CppConfig {
            test: vec![CppTestMapping {
                sources: vec![
                    PathBuf::from("include/a.hpp"),
                    PathBuf::from("src/x.cpp"),
                    PathBuf::from("src/a.cpp"),
                ],
                test_sources: vec![],
                target: "a_test".into(),
                executable: None,
                names: vec!["A.Works".into()],
            }],
            ..CppConfig::default()
        };
        let runner = StubDepRunner::new(BTreeMap::from([
            stub_dep_empty(&x),
            stub_dep_with_header(&a, &hdr),
        ]));

        let TargetResolution::Resolved(resolved) =
            resolve_with_stub(&dir, "include/a.hpp", &cfg, &db, &runner)
        else {
            panic!("expected verified TU");
        };

        assert_eq!(resolved.tu_path, a);
        let filter = resolved.header_filter.as_deref().unwrap();
        #[cfg(windows)]
        const SEP: &str = r"[/\\]";
        #[cfg(not(windows))]
        const SEP: &str = "/";
        let expected_rel = format!(r"\.\.{SEP}include{SEP}a\.hpp");
        assert!(filter.contains(r"a\.hpp"));
        assert!(filter.contains(&expected_rel));
    }

    #[test]
    fn resolve_target_rejects_unrelated_same_stem_source() {
        let dir = Dir::new("unrelated-stem");
        dir.write("include/math.hpp", "int add(int a, int b);\n");
        let math = dir.write("src/math.cpp", "int unrelated() { return 0; }\n");
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": math.to_string_lossy(),
            "arguments": ["clang++", "-I", inc.to_string_lossy(), math.to_string_lossy()]
        }]));
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_empty(&math)]));

        let resolved = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &db,
            &runner,
        );

        assert!(matches!(resolved, TargetResolution::Uncovered(_)));
    }

    #[test]
    fn resolve_target_never_trusts_external_depfile_or_preprocessor_when_probe_cannot_run() {
        let dir = Dir::new("no-untrusted-fallback");
        let hdr = dir.write("include/a.hpp", "#error BROKEN\n");
        let tu = dir.write(
            "src/a.cpp",
            "#if !__has_include(<gate.hpp>)\n#include \"a.hpp\"\n#endif\nint ok() { return 0; }\n",
        );
        let dep = dir.write(
            "build/a.d",
            &format!("a.o: {} {}\n", tu.display(), hdr.display()),
        );
        let inc = dir.0.join("include");
        // Unsupported flag (-fno-sanitize=all) blocks sanitized -M replay -> MUST return Uncovered.
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [
                "clang++",
                "-fno-sanitize=all",
                "-I", inc.to_string_lossy(),
                "-MMD", "-MF", dep.to_string_lossy(),
                tu.to_string_lossy()
            ]
        }]));
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_with_header(&tu, &hdr)]));

        let resolved =
            resolve_with_stub(&dir, "include/a.hpp", &CppConfig::default(), &db, &runner);

        assert!(matches!(resolved, TargetResolution::Inconclusive(_)));
        assert_eq!(runner.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn resolve_target_resolves_header_only_library_via_test_sources() {
        let dir = Dir::new("header-only");
        let hdr = dir.write(
            "include/algo.hpp",
            "inline int twice(int x) { return x * 2; }\n",
        );
        let test = dir.write(
            "tests/algo_test.cpp",
            "#include \"algo.hpp\"\nint main() { return twice(2) - 4; }\n",
        );
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": test.to_string_lossy(),
            "arguments": ["clang++", "-I", inc.to_string_lossy(), test.to_string_lossy()]
        }]));
        let cfg = CppConfig {
            test: vec![CppTestMapping {
                sources: vec![PathBuf::from("include/algo.hpp")],
                test_sources: vec![PathBuf::from("tests/algo_test.cpp")],
                target: "algo_test".into(),
                executable: None,
                names: vec!["Algo.Twice".into()],
            }],
            ..CppConfig::default()
        };
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_with_header(&test, &hdr)]));

        let TargetResolution::Resolved(resolved) =
            resolve_with_stub(&dir, "include/algo.hpp", &cfg, &db, &runner)
        else {
            panic!("expected header-only test TU");
        };

        assert_eq!(resolved.tu_path, test);
    }

    #[test]
    fn resolve_target_maps_header_via_verified_unique_same_stem_tu() {
        let dir = Dir::new("same-stem");
        let hdr = dir.write("include/math.hpp", "int add(int a, int b);\n");
        let math = dir.write(
            "src/math.cpp",
            "#include \"math.hpp\"\nint add(int a, int b) { return a + b; }\n",
        );
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": math.to_string_lossy(),
            "arguments": ["clang++", "-I", inc.to_string_lossy(), math.to_string_lossy()]
        }]));
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_with_header(&math, &hdr)]));

        let TargetResolution::Resolved(resolved) = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &db,
            &runner,
        ) else {
            panic!("expected verified same-stem TU");
        };

        assert_eq!(resolved.tu_path, math);
        assert!(resolved.header_filter.is_some());
    }

    fn setup_three_same_stem_candidates(
        label: &str,
    ) -> (Dir, PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        let dir = Dir::new(label);
        let hdr = dir.write("include/math.hpp", "int add(int a, int b);\n");
        let a = dir.write("src/a/math.cpp", "#include \"math.hpp\"\nint x = 1;\n");
        let b = dir.write("src/b/math.cpp", "#include \"math.hpp\"\nint y = 2;\n");
        let c = dir.write("src/c/math.cpp", "#include \"math.hpp\"\nint z = 3;\n");
        let inc = dir.0.join("include");
        (dir, hdr, a, b, c, inc)
    }

    #[test]
    fn resolve_target_short_circuits_on_conflicting_database_rows() {
        let (dir, hdr, a, b, _, inc) = setup_three_same_stem_candidates("conflict-shortcircuit");
        let conflict_db = dir.db(serde_json::json!([
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-DBAD=1", "-I", inc.to_string_lossy(), a.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-DBAD=0", "-I", inc.to_string_lossy(), a.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": b.to_string_lossy(), "arguments": ["clang++", "-DBAD=0", "-I", inc.to_string_lossy(), b.to_string_lossy()]}
        ]));
        let conflict_runner = StubDepRunner::new(BTreeMap::from([stub_dep_with_header(&b, &hdr)]));

        let conflict_res = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &conflict_db,
            &conflict_runner,
        );

        assert!(matches!(conflict_res, TargetResolution::Inconclusive(_)));
        assert_eq!(conflict_runner.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn resolve_target_short_circuits_on_timed_out_candidate() {
        let (dir, _, a, b, c, inc) = setup_three_same_stem_candidates("timeout-shortcircuit");
        let triple_db = dir.db(serde_json::json!([
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), a.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": b.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), b.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": c.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), c.to_string_lossy()]}
        ]));
        let timeout_runner = StubDepRunner::new(BTreeMap::from([stub_dep_timeout(&a)]));

        let timeout_res = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &triple_db,
            &timeout_runner,
        );

        assert!(matches!(timeout_res, TargetResolution::Inconclusive(_)));
        assert_eq!(timeout_runner.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn resolve_target_reports_ambiguity_and_short_circuits_after_two_matches() {
        let (dir, hdr, a, b, c, inc) = setup_three_same_stem_candidates("ambig-shortcircuit");
        let triple_db = dir.db(serde_json::json!([
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), a.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": b.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), b.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": c.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), c.to_string_lossy()]}
        ]));
        let ambig_runner = StubDepRunner::new(BTreeMap::from([
            stub_dep_with_header(&a, &hdr),
            stub_dep_with_header(&b, &hdr),
            stub_dep_with_header(&c, &hdr),
        ]));

        let ambig_res = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &triple_db,
            &ambig_runner,
        );

        assert!(matches!(ambig_res, TargetResolution::Uncovered(msg) if msg.contains("multiple")));
        assert_eq!(ambig_runner.calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn escape_regex_escapes_all_metacharacters() {
        let escaped = escape_regex(r"C:\proj\inc(1)\foo+bar.hpp");

        assert_eq!(escaped, r"C:\\proj\\inc\(1\)\\foo\+bar\.hpp");
    }

    #[test]
    fn format_relative_path_pattern_generates_windows_and_unix_separators() {
        let rel = Path::new("../include/a.hpp");

        let win = format_relative_path_pattern(rel, true).unwrap();
        let unix = format_relative_path_pattern(rel, false).unwrap();

        assert_eq!(win, r"^(\.[/\\])?\.\.[/\\]include[/\\]a\.hpp$");
        assert_eq!(unix, r"^(\./)?\.\./include/a\.hpp$");
    }

    #[test]
    fn build_header_filter_includes_relative_and_unnormalized_raw_spellings() {
        let dir = Dir::new("unnorm-abs");
        let hdr = dir.write("include/a.hpp", "inline int* a = 0;\n");
        let tu = dir.write("src/a.cpp", "#include \"../mid/m.hpp\"\n");
        let entry = CompileEntry {
            directory: dir.0.clone(),
            file: tu,
            arguments: vec!["clang++".into(), "-c".into(), "src/a.cpp".into()],
            directory_was_relative: false,
        };

        let filter = build_header_filter(
            &hdr,
            &entry,
            &[
                "src/../mid/../include/a.hpp".into(),
                "src/../include/./a.hpp".into(),
                "src/../include/alias.hpp".into(),
            ],
        );

        #[cfg(windows)]
        const SEP: &str = r"[/\\]";
        #[cfg(not(windows))]
        const SEP: &str = "/";
        assert!(filter.contains(&format!(r"^(\.{SEP})?include{SEP}a\.hpp$")));
        assert!(filter.contains(&format!(
            r"src{SEP}\.\.{SEP}mid{SEP}\.\.{SEP}include{SEP}a\.hpp"
        )));
        assert!(filter.contains(&format!(r"src{SEP}\.\.{SEP}include{SEP}\.{SEP}a\.hpp")));
        assert!(filter.contains(&format!(r"src{SEP}\.\.{SEP}include{SEP}alias\.hpp")));
    }

    #[test]
    fn depfile_separator_skips_escaped_colons_and_drive_prefixes() {
        for (lhs, rhs) in [
            (r"obj\:name", " item.h"),
            (r"C:\out\obj", " a.h"),
            ("foo  D:/out", " b.h"),
            ("target", "/src/a.h"),
            ("dir d", "relative"),
            ("x 7", "/src/a.h"),
            ("", " empty"),
        ] {
            let line = format!("{lhs}:{rhs}");
            assert_eq!(split_depfile_colon(&line), Some((lhs, rhs)), "{line}");
        }
        for invalid in ["", "missing", r"escaped\:", r"tail\", "C:/file"] {
            assert_eq!(split_depfile_colon(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn depfile_ignores_blank_lines_and_comments_but_requires_a_probe_rule() {
        let dir = Dir::new("depfile");
        let header = dir.write("a.hpp", "");
        let text = "  # generated\r\n\nprobe: \\\r\n a.hpp\n";
        assert_eq!(
            parse_make_depfile_keys(&dir.0, text),
            Some(BTreeSet::from([canonical_key(&header)]))
        );
        assert_eq!(parse_make_depfile_keys(&dir.0, "\n# ignored\n"), None);
        assert_eq!(parse_make_depfile_keys(&dir.0, "other: a.hpp"), None);
    }

    #[test]
    fn lexical_state_hides_directives_only_inside_multiline_comments_and_raw_strings() {
        let stdout = r##"int a = 1'000; /* start
# 1 "comment.h" 1
* still / inside
# 2 "comment.h" 1
*/ auto s = u8R"tag(
#include "raw.h" /* clang -E -dI */
)bad" )tagx
# 1 "still-raw.h" 1
)tag"; // /*
# 1 "real.h" 1
const char *p = "\"/*"; char c = '\''; // /*
# 2 "real.h" 2"##;

        assert_eq!(
            extract_top_level_preprocessor_lines(stdout),
            [r#"# 1 "real.h" 1"#, r#"# 2 "real.h" 2"#]
        );
    }

    #[test]
    fn block_comment_closes_only_on_a_star_slash_pair() {
        let mut state = LexState::BlockComment;
        let bytes = b" / **/";
        for i in 0..4 {
            assert_eq!(advance_block_comment(bytes, i, &mut state), i + 1);
            assert!(matches!(state, LexState::BlockComment));
        }
        assert_eq!(advance_block_comment(bytes, 4, &mut state), 6);
        assert!(matches!(state, LexState::Normal));
    }

    #[test]
    fn raw_string_closer_requires_matching_delimiter_and_final_quote() {
        assert_eq!(match_raw_string_end(br#"xx)tag";"#, 2, "tag"), Some(7));
        assert_eq!(match_raw_string_end(br#")""#, 0, ""), Some(2));
        for input in [")", ")tag", ")tagx", ")bad\"", "(tag\""] {
            assert_eq!(
                match_raw_string_end(input.as_bytes(), 0, "tag"),
                None,
                "{input}"
            );
        }
    }

    #[test]
    fn normal_byte_distinguishes_operators_literals_and_comment_starts() {
        for (line, index, next) in [
            ("a / b", 2, Some(3)),
            ("a // b", 2, None),
            ("a + b", 2, Some(3)),
            (r#"a "abc" z"#, 2, Some(7)),
            (r"a 'x' z", 2, Some(5)),
            ("0xff'0a", 4, Some(5)),
            (r#"idR"tag("#, 2, Some(3)),
            ("x Rabc(", 2, Some(3)),
            (r#"x R"bad delim("#, 2, Some(3)),
        ] {
            let mut state = LexState::Normal;
            assert_eq!(
                advance_normal_byte(line.as_bytes(), index, &mut state),
                next,
                "{line}"
            );
            assert!(matches!(state, LexState::Normal), "{line}");
        }

        let mut state = LexState::Normal;
        assert_eq!(advance_normal_byte(b"ab /*", 3, &mut state), Some(5));
        assert!(matches!(state, LexState::BlockComment));
        state = LexState::Normal;
        assert_eq!(advance_normal_byte(br#"xx R"tag("#, 3, &mut state), Some(9));
        assert!(matches!(state, LexState::RawString(tag) if tag == "tag"));
    }

    #[test]
    fn raw_prefix_must_start_a_token_even_with_an_encoding_prefix() {
        for prefix in ["", " ", "L", "u", "U", "u8", "x L", ";u8"] {
            assert!(
                is_raw_string_prefix_boundary(prefix.as_bytes(), prefix.len()),
                "{prefix}"
            );
        }
        for prefix in ["name", "_", "0", "xL", "_u", "xU", "zu8", "8", "x8", "U8"] {
            assert!(
                !is_raw_string_prefix_boundary(prefix.as_bytes(), prefix.len()),
                "{prefix}"
            );
        }
    }

    #[test]
    fn raw_string_delimiters_are_bounded_and_exclude_special_characters() {
        assert_eq!(
            parse_raw_string_header(br#"R"(body"#, 2),
            Some((String::new(), 3))
        );
        assert_eq!(
            parse_raw_string_header(br#"R"0123456789abcdef("#, 2),
            Some(("0123456789abcdef".into(), 19))
        );
        for invalid in [
            "",
            "unfinished",
            "0123456789abcdefg(",
            "a b(",
            "a\t(",
            "a)(",
            r"a\(",
        ] {
            assert_eq!(
                parse_raw_string_header(invalid.as_bytes(), 0),
                None,
                "{invalid}"
            );
        }
    }

    #[test]
    fn apostrophes_require_hex_digits_on_both_sides_to_separate_digits() {
        for (text, expected) in [
            ("1'2", true),
            ("0xa'B", true),
            ("'a", false),
            ("a'", false),
            ("u'a'", false),
            ("abcL'f'", false),
            ("0'g", false),
            ("f' ", false),
        ] {
            assert_eq!(
                is_digit_separator(text.as_bytes(), text.find('\'').unwrap()),
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn quoted_literals_skip_escapes_and_stop_at_line_end_if_unclosed() {
        assert_eq!(skip_quoted_literal(br#""a\"bc" tail"#, 1, b'"'), 7);
        assert_eq!(skip_quoted_literal(br"'\'' tail", 1, b'\''), 4);
        assert_eq!(skip_quoted_literal(br#""abc\"#, 1, b'"'), 5);
        assert_eq!(skip_quoted_literal(b"\"abc", 1, b'"'), 4);
    }

    #[test]
    fn linemarkers_decode_bounded_numeric_and_simple_escapes_before_flags() {
        let marker = r#"# 17 "dir\\a\"b\t\101\57\7z\x41B\x6a\x4F\x9z\q.h" 1 3"#;
        assert_eq!(
            parse_linemarker(marker),
            Some((17, "dir\\a\"b\tA/\x07zABjO\tzq.h".into(), vec!["1", "3"]))
        );
        assert_eq!(
            parse_c_quoted_string(r#"\303\xA9\1017" tail"#),
            Some(("éA7".into(), " tail"))
        );
        assert_eq!(
            parse_c_quoted_string(r#"\x0a\x0D\n"next"#),
            Some(("\n\r\n".into(), "next"))
        );
    }

    #[test]
    fn malformed_linemarkers_do_not_supply_paths() {
        for line in [
            r#"# +1 "a""#,
            r#"#  "a""#,
            r#"# 1 """#,
            r#"# 1 "open"#,
            r#"# 1 "a\"#,
            r#"# 1 "\x""#,
            r#"# 1 "\xQ""#,
            r#"# 1 "\400""#,
            r#"# 1 "\xFF""#,
        ] {
            assert_eq!(parse_linemarker(line), None, "{line}");
        }
    }

    #[test]
    fn source_entries_require_an_includer_reset_then_a_real_enter() {
        let head = "# 1 \"main.cpp\"\n#include \"a.h\" /* clang -E -dI */\n";
        for (markers, expected) in [
            ("# 4 \"main.cpp\"\n# 1 \"a.h\" 1", Some("a.h")),
            ("# 1 \"a.h\" 1", None),
            ("# 4 \"wrong.cpp\"\n# 1 \"a.h\" 1", None),
            ("# 4 \"main.cpp\" 2\n# 1 \"a.h\" 1", None),
            ("# 4 \"main.cpp\" 1\n# 1 \"a.h\" 1", None),
            ("# 4 \"main.cpp\"\n# 2 \"a.h\" 1", None),
            ("# 4 \"main.cpp\"\n# 1 \"a.h\"", None),
            ("# 4 \"main.cpp\"\n# 1 \"other.h\" 1", None),
        ] {
            let result = parse_di_entered_paths(&format!("{head}{markers}"));
            assert_eq!(result.source_events.len(), 1);
            assert_eq!(
                result.source_events[0].entered_path.as_deref(),
                expected,
                "{markers}"
            );
        }
    }

    #[test]
    fn command_line_includes_can_enter_directly_until_return_to_source() {
        let result = parse_di_entered_paths(
            r#"# 1 "main.cpp"
# 1 "<built-in>" 1
#include "force.h" /* clang -E -dI */
# 1 "force.h" 1
#include "nested.h" /* clang -E -dI */
# 1 "nested.h" 1
# 2 "force.h" 2
# 1 "<built-in>" 2
# 1 "main.cpp" 2
#include "local.h" /* clang -E -dI */
# 4 "main.cpp"
# 1 "local.h" 1"#,
        );
        assert_eq!(result.cmd_entered, ["force.h", "nested.h"]);
        assert_eq!(result.source_events.len(), 1);
        assert_eq!(result.source_events[0].depth, 1);
        assert_eq!(
            result.source_events[0].entered_path.as_deref(),
            Some("local.h")
        );
        assert!(!result.has_conflict);
    }

    #[test]
    fn command_context_still_requires_a_real_file_enter() {
        for (target, line, expected) in [
            ("<built-in>", 1, false),
            ("<odd.h", 1, true),
            ("odd.h>", 1, true),
            ("late.h", 2, false),
        ] {
            let result = parse_di_entered_paths(&format!(
                "# 1 \"<command line>\"\n#include \"{target}\" /* clang -E -dI */\n# {line} \"{target}\" 1"
            ));
            assert!(result.source_events.is_empty());
            assert_eq!(!result.cmd_entered.is_empty(), expected, "{target}");
        }
    }

    #[test]
    fn repeated_directives_conflict_only_when_the_resolved_path_changes() {
        let first = r#"# 1 "main.cpp"
#include "a.h" /* clang -E -dI */
# 4 "main.cpp"
# 1 "inc/a.h" 1
# 5 "main.cpp" 2
#include "a.h" /* clang -E -dI */
# 6 "main.cpp"
"#;
        for (path, conflict) in [("./inc//a.h", false), ("other/a.h", true)] {
            let result = parse_di_entered_paths(&format!("{first}# 1 \"{path}\" 1"));
            assert_eq!(result.has_conflict, conflict);
            assert_eq!(result.source_events[1].entered_path.as_deref(), Some(path));
        }
    }

    #[test]
    fn directive_targets_match_complete_nonempty_path_suffixes() {
        assert_eq!(
            normalized_path_segments(r"./inc\\./sub/a.h"),
            ["inc", "sub", "a.h"]
        );
        assert!(di_target_matches("inc/a.h", r"C:\proj\inc\.\a.h"));
        assert!(!di_target_matches("inc/a.h", "a.h"));
        assert!(!di_target_matches("inc/a.h", "other/a.h"));
        assert!(!di_target_matches("./", "inc/a.h"));
        assert_eq!(
            di_target_matches("inc/a.h", "INC/A.H"),
            cfg!(any(windows, target_os = "macos"))
        );
    }

    #[test]
    fn diagnostic_pragmas_that_hide_gnu_line_markers_invalidate_the_trace() {
        for flag in ["-Wgnu-line-marker", "-Wgnu", "-Weverything"] {
            let pragma = format!("  # pragma clang diagnostic ignored \"{flag}\"");
            assert!(parse_di_entered_paths(&pragma).has_conflict, "{flag}");
        }
        for line in [
            r#"#pragmaX clang diagnostic ignored "-Wgnu""#,
            r#"#pragma clang diagnostic warning "-Wgnu""#,
            r#"#pragma clang diagnostic ignored "-Wgnu-other""#,
        ] {
            assert!(!parse_di_entered_paths(line).has_conflict, "{line}");
        }
    }

    #[test]
    fn trace_ignores_sdk_metadata_without_losing_header_depth() {
        let stderr = ". /SDK/SDKSettings.json\n.. inc/a.h\n. SDKSettings.json.h\n";
        assert_eq!(
            parse_include_trace_entries(stderr),
            [(2, "inc/a.h".into()), (1, "SDKSettings.json.h".into())]
        );
    }

    #[test]
    fn header_filter_anchors_nonempty_spellings_and_escapes_metacharacters() {
        let mut patterns = BTreeSet::new();
        push_exact_path_pattern(&mut patterns, Path::new(""));
        push_exact_path_pattern(&mut patterns, Path::new("v1+(api).h"));
        assert_eq!(patterns, BTreeSet::from([r"^v1\+\(api\)\.h$".into()]));
        assert_eq!(
            escape_header_filter(Path::new("v1+(api).h")),
            r"v1\+\(api\)\.h"
        );
    }

    fn source_entry(dir: &Dir, name: &str) -> CompileEntry {
        CompileEntry {
            directory: dir.0.clone(),
            file: dir.write(name, ""),
            arguments: vec!["clang++".into(), name.to_owned()],
            directory_was_relative: false,
        }
    }

    #[test]
    fn shared_probe_cache_rechecks_changed_dependencies_and_source_files() {
        let dir = Dir::new("shared-cache");
        dir.fake_clangxx();
        let entry = source_entry(&dir, "a.cpp");
        let header = dir.write("a.h", "");
        let key = canonical_key(&header);
        let (tu, (output, _)) = stub_dep_with_header(&entry.file, &header);
        let runner =
            StubDepRunner::new(BTreeMap::from([(tu, (output, "probe: a.cpp a.h".into()))]));
        let host = empty_host();
        let cache = HeaderProbeCache::default();
        let path = [dir.0.join("bin")];
        let run = || {
            let probe = HeaderProbeContext::new(
                &dir.0,
                &host,
                &path,
                &[],
                Duration::from_secs(5),
                Some(&cache),
            )
            .with_runner(&runner);
            let status = entry_includes_header(&entry, &[], &key, &probe);
            assert_eq!(
                status,
                IncludeStatus::Included(vec![header.to_string_lossy().replace('\\', "/")])
            );
            runner.calls.load(Ordering::Relaxed)
        };

        assert_eq!(run(), 1);
        assert_eq!(run(), 1);
        dir.write("a.h", "int x;");
        assert_eq!(run(), 2);
        assert_eq!(run(), 2);
        dir.write("a.cpp", "#include \"a.h\"");
        assert_eq!(run(), 3);
    }

    #[test]
    fn timed_out_probes_are_reused_only_until_the_request_is_cleared() {
        let dir = Dir::new("request-cache");
        dir.fake_clangxx();
        let entry = source_entry(&dir, "a.cpp");
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_timeout(&entry.file)]));
        let host = empty_host();
        let shared = HeaderProbeCache::default();
        let request = RequestProbeCache::default();
        let path = [dir.0.join("bin")];
        let run = || {
            let probe = HeaderProbeContext::new(
                &dir.0,
                &host,
                &path,
                &[],
                Duration::from_secs(5),
                Some(&shared),
            )
            .with_request_cache(Some(&request))
            .with_runner(&runner);
            assert!(matches!(
                probe_compiler_deps(&entry, &[], &probe),
                CompilerDepProbe::Inconclusive
            ));
            runner.calls.load(Ordering::Relaxed)
        };

        assert_eq!(run(), 1);
        assert_eq!(run(), 1);
        request.clear();
        assert_eq!(run(), 2);
    }

    #[test]
    fn shared_budget_is_lazy_expires_and_resets_without_sleeping() {
        let host = empty_host();
        let request = RequestProbeBudget::default();
        let ctx = HeaderProbeContext::new(
            Path::new("."),
            &host,
            &[],
            &[],
            Duration::from_secs(10),
            None,
        )
        .with_request_budget(Some(&request));
        let budget = ctx.budget();
        assert!(!ctx.is_budget_exhausted());
        assert_eq!(budget.per_probe_timeout(), Duration::from_millis(1500));
        request.deadline(Duration::ZERO);
        assert!(ctx.is_budget_exhausted());
        assert!(budget.remaining().is_zero());

        request.clear();
        assert_eq!(budget.remaining(), Duration::from_millis(2500));
        assert!(!budget.is_exhausted());
    }

    #[test]
    fn probe_environment_overrides_base_values_in_the_entry_directory() {
        let dir = Dir::new("probe-env");
        let entry = source_entry(&dir, "a.cpp");
        dir.write(".hookah.toml", "[env]\nCPATH = 'inc'\n");
        let host = empty_host();
        let base = [
            ("OTHER".into(), "kept".into()),
            ("CPATH".into(), "old".into()),
        ];
        let probe =
            HeaderProbeContext::new(&dir.0, &host, &[], &base, Duration::from_secs(1), None);

        assert_eq!(
            effective_env_for_entry(&entry, &probe),
            [
                ("CPATH".into(), "inc".into()),
                ("OTHER".into(), "kept".into())
            ]
        );
    }

    #[test]
    fn mapping_candidates_ignore_sources_mapped_to_other_headers() {
        let dir = Dir::new("distinct-mappings");
        let db = dir.db(serde_json::json!([
            {"directory":dir.0, "file":"one.cpp", "command":"clang++ one.cpp"},
            {"directory":dir.0, "file":"two.cpp", "command":"clang++ two.cpp"}
        ]));
        let cfg = CppConfig {
            test: ["one", "two"]
                .map(|name| CppTestMapping {
                    sources: vec![format!("inc/{name}.h").into(), format!("{name}.cpp").into()],
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };

        let (sources, _) = mapping_candidates(&dir.0, "src/../inc/two.h", &cfg, &db);

        assert!(
            matches!(sources.as_slice(), [HeaderCandidate::Unique { entry, .. }]
            if entry.file == dir.0.join("two.cpp"))
        );
    }

    #[test]
    fn mappings_deduplicate_unique_and_conflicting_sources_and_skip_headers() {
        let dir = Dir::new("mapped");
        let db = dir.db(serde_json::json!([
            {"directory":dir.0, "file":"a.cpp", "command":"clang++ a.cpp"},
            {"directory":dir.0, "file":"a.h", "command":"clang++ a.h"},
            {"directory":dir.0, "file":"b.cpp", "command":"clang++ b.cpp"},
            {"directory":dir.0, "file":"b.cpp", "command":"clang++ -DB b.cpp"}
        ]));
        let paths = ["a.h", "a.cpp", "./a.cpp", "b.cpp", "b.cpp"].map(PathBuf::from);
        let mut out = Vec::new();
        collect_compiled_entries(&dir.0, &paths, &db, &mut BTreeSet::new(), &mut out);

        assert!(
            matches!(out.as_slice(), [HeaderCandidate::Unique { entry, .. }, HeaderCandidate::Ambiguous] if entry.file.ends_with("a.cpp"))
        );
        let same = same_stem_candidates(&dir.0, Path::new("a.h"), &db);
        assert!(
            matches!(same.as_slice(), [HeaderCandidate::Unique { entry, .. }] if entry.file.ends_with("a.cpp"))
        );
    }

    #[test]
    fn mapped_candidates_tie_break_only_on_a_single_matching_stem() {
        let dir = Dir::new("tie-break");
        let a = source_entry(&dir, "a.cpp");
        let second = source_entry(&dir, "a.c");
        let other = source_entry(&dir, "other.cpp");
        let header = Path::new("a.hpp");
        fn included(entry: &CompileEntry) -> IncludedCandidate<'_> {
            IncludedCandidate {
                entry,
                spellings: std::slice::from_ref(&entry.file),
                raw_spellings: vec!["a.hpp".into()],
                diagnostic_only: false,
            }
        }

        let candidates = vec![included(&other), included(&a)];
        assert!(!is_already_ambiguous(&candidates, header, true));
        assert!(matches!(pick_unique_candidate(candidates, header, "a.hpp"),
            HeaderResolution::Resolved(entry, _, false) if entry == &a));
        let tied = vec![included(&a), included(&second)];
        assert!(is_already_ambiguous(&tied, header, true));
        assert!(matches!(
            pick_unique_candidate(tied, header, "a.hpp"),
            HeaderResolution::Uncovered(_)
        ));
    }

    #[test]
    fn probe_flags_enable_warnings_once_and_leave_the_input_untouched() {
        let args = ["-w", "-E", "-H", "--", "-w"].map(String::from);
        let result = inject_depfile_flags(args.into(), Path::new("out.d"));
        assert_eq!(
            result,
            [
                "-E",
                "-H",
                "-dI",
                "-fshow-skipped-includes",
                "-MD",
                "-MF",
                "out.d",
                "-MT",
                "probe",
                "-Wgnu-line-marker",
                "-Wno-error=gnu-line-marker",
                "--",
                "-w"
            ]
        );
    }

    #[test]
    fn temporary_depfile_is_removed_on_drop() {
        let dir = Dir::new("depfile-cleanup");
        let path = dir.write("out.d", "probe: a.cpp");
        let guard = TempDepfileGuard(path.clone());
        assert!(path.is_file());
        drop(guard);
        assert!(!path.exists());
    }

    #[test]
    fn incomplete_capture_marker_warning_or_missing_rule_invalidates_success() {
        let dir = Dir::new("probe-output");
        let entry = source_entry(&dir, "a.cpp");
        let host = empty_host();
        let run = |incomplete, stderr: &str, depfile: &str, exit| {
            let (key, (mut output, _)) = stub_dep_empty(&entry.file);
            output.output_incomplete = incomplete;
            output.stderr = stderr.into();
            output.exit_code = Some(exit);
            let runner = StubDepRunner::new(BTreeMap::from([(key, (output, depfile.into()))]));
            let probe =
                HeaderProbeContext::new(&dir.0, &host, &[], &[], Duration::from_secs(5), None)
                    .with_runner(&runner);
            run_compiler_dep_probe(
                &entry,
                Path::new("clang++"),
                vec!["-H".into(), "a.cpp".into()],
                vec![],
                &probe,
            )
        };
        let valid = "probe: a.cpp";
        for result in [
            run(true, "", valid, 0),
            run(false, "warning: extension [-Wgnu-line-marker]", valid, 0),
            run(false, "", "", 0),
        ] {
            assert!(matches!(result, CompilerDepProbe::Inconclusive));
        }
        assert!(matches!(
            run(false, "", "", 1),
            CompilerDepProbe::Partial(_)
        ));
        assert!(matches!(
            run(false, "", valid, 0),
            CompilerDepProbe::Complete { .. }
        ));
    }

    #[test]
    fn source_includes_must_agree_with_the_trace_and_opened_files() {
        let dir = Dir::new("source-includes");
        let entry = source_entry(&dir, "a.cpp");
        let key = canonical_key(&dir.write("a.h", ""));
        let opened = BTreeSet::from([key.clone()]);
        let other = BTreeSet::from([canonical_key(&dir.write("b.h", ""))]);
        let di = DiParseResult {
            source_events: vec![DiSourceEvent {
                depth: 1,
                entered_path: Some("a.h".into()),
            }],
            cmd_entered: vec![],
            has_conflict: false,
        };

        let mismatch = reconcile_complete_probe(&entry, &di, ". b.h", Some(&opened));
        let unopened = reconcile_complete_probe(&entry, &di, ". a.h", Some(&other));
        let partial = reconcile_partial_probe(&entry, &di, Some(&opened));
        let missing = reconcile_partial_probe(&entry, &di, Some(&other));

        assert!(matches!(mismatch, CompilerDepProbe::Inconclusive));
        assert!(matches!(unopened, CompilerDepProbe::Inconclusive));
        assert!(matches!(partial, CompilerDepProbe::Partial(deps) if deps[&key] == ["a.h"]));
        assert!(matches!(missing, CompilerDepProbe::Inconclusive));
    }

    #[test]
    fn forced_include_must_be_opened_and_retains_unique_spellings() {
        let dir = Dir::new("forced-include");
        let entry = source_entry(&dir, "a.cpp");
        let key = canonical_key(&dir.write("a.h", ""));
        let di = DiParseResult {
            source_events: vec![],
            cmd_entered: vec!["a.h".into(), "./a.h".into(), "a.h".into()],
            has_conflict: false,
        };

        let absent = reconcile_complete_probe(&entry, &di, "", Some(&BTreeSet::new()));
        assert!(matches!(absent, CompilerDepProbe::Inconclusive));
        let opened = BTreeSet::from([key.clone()]);
        let CompilerDepProbe::Complete { deps, .. } =
            reconcile_complete_probe(&entry, &di, "", Some(&opened))
        else {
            panic!("expected verified forced include");
        };
        assert_eq!(deps[&key], ["a.h", "./a.h"]);
    }
}
