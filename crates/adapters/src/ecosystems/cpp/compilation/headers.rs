//! Header-to-TU resolution for semantic checks (`clang-tidy`, `clang -fsyntax-only`).
//!
//! Headers are never compiled standalone. Semantic tools resolve a header only to a compiled
//! translation unit verified to include that header (via a fresh compiler depfile whose
//! prerequisites and database have not changed, real Clang `-M` preprocessor dependency output
//! using the row's sanitized flags, or a comment/raw-string/conditional-aware transitive
//! `#include` fallback), preferring explicit `[[cpp.test]]` mappings (including `test_sources`
//! for header-only libraries) before a unique same-stem TU.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use hookah_application::ports::CheckRunner;
use hookah_domain::toolchain::{Arg, CommandSpec};

use crate::config::cpp::CppConfig;
use crate::config::env::{self, Host};
use crate::ecosystems::output::normalize;
use crate::process::ProcessRunner;

use super::database::{
    CompilationDatabase, CompileEntry, LookupResult, canonical_key, resolve_entry_file,
};
use super::driver::{resolve_clang_driver, sanitize_dep_args};

const HEADER_EXTS: &[&str] = &["h", "hh", "hpp", "hxx", "ipp", "tpp", "inl"];
const SOURCE_EXTS: &[&str] = &["c", "cc", "cpp", "cxx"];
const MAX_INCLUDE_DEPTH: usize = 16;
const MAX_VISITED_INCLUDES: usize = 256;
const MAX_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_TOTAL_PROBE_BUDGET: Duration = Duration::from_secs(5);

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
struct CachedProbeEntry {
    probe: CompilerDepProbe,
    tu_stamp: FileStamp,
    dep_stamps: Vec<(PathBuf, FileStamp)>,
    recorded_at: Instant,
}

#[derive(Debug, Clone)]
struct ProjectDeadline {
    started_at: Instant,
}

/// Shared, thread-safe cache and phase-budget tracker for compiler `-M` dependency probes across
/// baseline discovery and all semantic tool specializations in a single process.
#[derive(Default)]
pub(crate) struct HeaderProbeCache {
    entries: Mutex<BTreeMap<HeaderProbeKey, CachedProbeEntry>>,
    deadlines: Mutex<BTreeMap<PathBuf, ProjectDeadline>>,
}

impl HeaderProbeCache {
    fn get_fresh(&self, key: &HeaderProbeKey, tu_path: &Path) -> Option<CompilerDepProbe> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.get(key)?;
        if is_cached_probe_fresh(entry, tu_path) {
            return Some(entry.probe.clone());
        }
        guard.remove(key);
        None
    }

    fn insert(&self, key: HeaderProbeKey, entry: CachedProbeEntry) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key, entry);
    }

    fn deadline_for(&self, project_root: &Path, budget: Duration) -> Instant {
        let root_key = canonical_key(project_root);
        let now = Instant::now();
        let mut guard = self
            .deadlines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(&root_key)
            && now.saturating_duration_since(existing.started_at) < MAX_TOTAL_PROBE_BUDGET * 2
        {
            return existing.started_at + budget;
        }
        guard.insert(root_key, ProjectDeadline { started_at: now });
        now + budget
    }
}

fn file_stamp(path: &Path) -> FileStamp {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

fn is_cached_probe_fresh(entry: &CachedProbeEntry, tu_path: &Path) -> bool {
    if file_stamp(tu_path) != entry.tu_stamp {
        return false;
    }
    match &entry.probe {
        CompilerDepProbe::Verified(_) => entry
            .dep_stamps
            .iter()
            .all(|(path, stamp)| file_stamp(path) == *stamp),
        CompilerDepProbe::Inconclusive => entry.recorded_at.elapsed() < MAX_TOTAL_PROBE_BUDGET,
        CompilerDepProbe::Unavailable => true,
    }
}

/// Per-run bounded context and cache for compiler `-M` dependency probes.
pub(crate) struct HeaderProbeContext<'a> {
    project_root: PathBuf,
    host: &'a Host,
    path_dirs: &'a [PathBuf],
    base_env: &'a [(String, String)],
    per_probe_timeout: Duration,
    deadline: Instant,
    shared: Option<&'a HeaderProbeCache>,
    local_cache: RefCell<BTreeMap<HeaderProbeKey, CompilerDepProbe>>,
}

#[derive(Debug, Clone)]
enum CompilerDepProbe {
    /// Canonical dependency key -> raw lexical spellings emitted by `clang -M`.
    Verified(BTreeMap<PathBuf, Vec<String>>),
    Inconclusive,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum IncludeStatus {
    Included(Vec<String>),
    Excluded,
    Inconclusive,
}

impl<'a> HeaderProbeContext<'a> {
    /// Creates a bounded probe context honoring `host` `[env]`, `base_env`, `tool_timeout`, and
    /// an optional shared cross-tool [`HeaderProbeCache`].
    pub(crate) fn new(
        project_root: &Path,
        host: &'a Host,
        path_dirs: &'a [PathBuf],
        base_env: &'a [(String, String)],
        tool_timeout: Duration,
        shared: Option<&'a HeaderProbeCache>,
    ) -> Self {
        let per_probe_timeout = tool_timeout.min(MAX_PROBE_TIMEOUT);
        let total_budget = tool_timeout.min(MAX_TOTAL_PROBE_BUDGET);
        let deadline = match shared {
            Some(cache) => cache.deadline_for(project_root, total_budget),
            None => Instant::now() + total_budget,
        };
        Self {
            project_root: project_root.to_path_buf(),
            host,
            path_dirs,
            base_env,
            per_probe_timeout,
            deadline,
            shared,
            local_cache: RefCell::new(BTreeMap::new()),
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
}

/// Outcome of resolving a project-relative target to a compiled TU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TargetResolution {
    Resolved(ResolvedTarget),
    Uncovered(String),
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
        Ok((entry, raw_spellings)) => TargetResolution::Resolved(ResolvedTarget {
            tu_path: entry.file.clone(),
            header_filter: Some(build_header_filter(&abs_target, entry, &raw_spellings)),
        }),
        Err(reason) => TargetResolution::Uncovered(reason),
    }
}

fn resolve_header_tu<'a>(
    root: &Path,
    target_rel: &str,
    abs_header: &Path,
    cfg: &CppConfig,
    db: &'a CompilationDatabase,
    probe: &HeaderProbeContext<'_>,
) -> Result<(&'a CompileEntry, Vec<String>), String> {
    let header_key = canonical_key(abs_header);
    let db_path = &db.location.db_path;
    let (prod_candidates, test_candidates) = mapping_candidates(root, target_rel, cfg, db);
    if !prod_candidates.is_empty() || !test_candidates.is_empty() {
        let (verified_prod, inc_prod) =
            partition_including(root, prod_candidates, db_path, &header_key, probe);
        if inc_prod {
            return Err(format!(
                "could not verify all mapped candidate translation units for {target_rel}"
            ));
        }
        if !verified_prod.is_empty() {
            return pick_unique_candidate(verified_prod, abs_header, target_rel);
        }
        let (verified_test, inc_test) =
            partition_including(root, test_candidates, db_path, &header_key, probe);
        if inc_test {
            return Err(format!(
                "could not verify all mapped test translation units for {target_rel}"
            ));
        }
        if !verified_test.is_empty() {
            return pick_unique_candidate(verified_test, abs_header, target_rel);
        }
        return Err(format!(
            "no mapped translation unit is verified to include {target_rel}"
        ));
    }

    let same_stem = same_stem_candidates(root, abs_header, db);
    let (verified, has_inconclusive) =
        partition_including(root, same_stem, db_path, &header_key, probe);
    if has_inconclusive {
        return Err(format!(
            "could not verify all candidate translation units for {target_rel}"
        ));
    }
    if verified.is_empty() {
        return Err(format!(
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
) -> (Vec<&'a CompileEntry>, Vec<&'a CompileEntry>) {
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
    out: &mut Vec<&'a CompileEntry>,
) {
    for src in paths {
        if !is_compiled_source(src) {
            continue;
        }
        let candidate = normalize(&root.join(src));
        if let LookupResult::Unique(entry) = db.lookup(&candidate)
            && seen.insert(canonical_key(&entry.file))
        {
            out.push(entry);
        }
    }
}

fn same_stem_candidates<'a>(
    root: &Path,
    abs_header: &Path,
    db: &'a CompilationDatabase,
) -> Vec<&'a CompileEntry> {
    let Some(stem) = abs_header.file_stem() else {
        return Vec::new();
    };
    let root_key = canonical_key(root);
    db.unique_entries()
        .into_iter()
        .filter(|entry| {
            is_compiled_source(&entry.file)
                && canonical_key(&entry.file).starts_with(&root_key)
                && entry.file.file_stem() == Some(stem)
        })
        .collect()
}

fn partition_including<'a>(
    root: &Path,
    candidates: Vec<&'a CompileEntry>,
    db_path: &Path,
    header_key: &Path,
    probe: &HeaderProbeContext<'_>,
) -> (Vec<(&'a CompileEntry, Vec<String>)>, bool) {
    let mut included = Vec::new();
    let mut has_inconclusive = false;
    for entry in candidates {
        match entry_includes_header(root, entry, db_path, header_key, probe) {
            IncludeStatus::Included(raw_spellings) => included.push((entry, raw_spellings)),
            IncludeStatus::Excluded => {}
            IncludeStatus::Inconclusive => has_inconclusive = true,
        }
    }
    (included, has_inconclusive)
}

fn pick_unique_candidate<'a>(
    mut candidates: Vec<(&'a CompileEntry, Vec<String>)>,
    abs_header: &Path,
    target_rel: &str,
) -> Result<(&'a CompileEntry, Vec<String>), String> {
    if candidates.len() == 1 {
        return Ok(candidates.swap_remove(0));
    }
    if let Some(stem) = abs_header.file_stem() {
        let mut same_stem: Vec<_> = candidates
            .into_iter()
            .filter(|(entry, _)| entry.file.file_stem() == Some(stem))
            .collect();
        if same_stem.len() == 1 {
            return Ok(same_stem.swap_remove(0));
        }
    }
    Err(format!(
        "{target_rel} is included by multiple translation units; ambiguous context"
    ))
}

fn entry_includes_header(
    root: &Path,
    entry: &CompileEntry,
    db_path: &Path,
    header_key: &Path,
    probe: &HeaderProbeContext<'_>,
) -> IncludeStatus {
    match probe_compiler_deps(entry, probe) {
        CompilerDepProbe::Verified(deps) => {
            return match deps.get(header_key) {
                Some(raw_spellings) => IncludeStatus::Included(raw_spellings.clone()),
                None => IncludeStatus::Excluded,
            };
        }
        CompilerDepProbe::Inconclusive => return IncludeStatus::Inconclusive,
        CompilerDepProbe::Unavailable => {}
    }
    let effective_env = effective_env_for_entry(entry, probe);
    if effective_env.is_empty()
        && let Some(from_depfile) = depfile_includes_header(root, entry, db_path, header_key)
    {
        return if from_depfile {
            IncludeStatus::Included(Vec::new())
        } else {
            IncludeStatus::Excluded
        };
    }
    let search = extract_include_dirs(&entry.directory, &entry.arguments);
    let mut visited = BTreeSet::new();
    if scan_file_includes(&entry.file, header_key, &search, 0, &mut visited) {
        IncludeStatus::Included(Vec::new())
    } else {
        IncludeStatus::Excluded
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

fn depfile_includes_header(
    root: &Path,
    entry: &CompileEntry,
    db_path: &Path,
    header_key: &Path,
) -> Option<bool> {
    let dep_path = find_depfile_path(&entry.directory, &entry.arguments)?;
    let dep_mtime = fs::metadata(&dep_path).ok()?.modified().ok()?;
    let tu_mtime = fs::metadata(&entry.file).ok()?.modified().ok()?;
    if dep_mtime <= tu_mtime {
        return None;
    }
    for guard_file in [
        db_path.to_path_buf(),
        root.join(env::PROJECT_FILE),
        root.join(env::LOCAL_FILE),
    ] {
        if guard_file.is_file() {
            let guard_mtime = fs::metadata(&guard_file).ok()?.modified().ok()?;
            if dep_mtime <= guard_mtime {
                return None;
            }
        }
    }
    let text = fs::read_to_string(&dep_path).ok()?;
    let deps = parse_depfile_paths(&text);
    let tu_key = canonical_key(&entry.file);
    let mut saw_tu = false;
    let mut found_header = false;
    for raw in &deps {
        let abs = resolve_entry_file(&entry.directory, raw);
        let key = canonical_key(&abs);
        let prereq_mtime = fs::metadata(&abs).ok()?.modified().ok()?;
        if key != header_key && prereq_mtime >= dep_mtime {
            return None;
        }
        if key == tu_key {
            saw_tu = true;
        }
        if key == header_key {
            found_header = true;
        }
    }
    saw_tu.then_some(found_header)
}

fn probe_compiler_deps(entry: &CompileEntry, probe: &HeaderProbeContext<'_>) -> CompilerDepProbe {
    let Some(prog) = entry.arguments.first() else {
        return CompilerDepProbe::Unavailable;
    };
    let Some(driver) = resolve_clang_driver(prog, &entry.directory, probe.path_dirs) else {
        return CompilerDepProbe::Unavailable;
    };
    let Some((_, dep_args)) = sanitize_dep_args(&entry.directory, &entry.arguments, &entry.file)
    else {
        return CompilerDepProbe::Unavailable;
    };
    let tu_key = canonical_key(&entry.file);
    let effective_env = effective_env_for_entry(entry, probe);
    let key = HeaderProbeKey {
        tu: tu_key.clone(),
        cwd: canonical_key(&entry.directory),
        driver: canonical_key(&driver),
        sanitized_args: dep_args.clone(),
        effective_env: effective_env.clone(),
    };
    if let Some(cached) = probe.local_cache.borrow().get(&key) {
        return cached.clone();
    }
    if let Some(shared) = probe.shared
        && let Some(cached) = shared.get_fresh(&key, &entry.file)
    {
        probe.local_cache.borrow_mut().insert(key, cached.clone());
        return cached;
    }
    let result = run_compiler_dep_probe(entry, &tu_key, &driver, dep_args, effective_env, probe);
    probe
        .local_cache
        .borrow_mut()
        .insert(key.clone(), result.clone());
    if let Some(shared) = probe.shared {
        let dep_stamps = collect_dep_stamps(&result, &probe.project_root);
        shared.insert(
            key,
            CachedProbeEntry {
                probe: result.clone(),
                tu_stamp: file_stamp(&entry.file),
                dep_stamps,
                recorded_at: Instant::now(),
            },
        );
    }
    result
}

fn collect_dep_stamps(probe: &CompilerDepProbe, project_root: &Path) -> Vec<(PathBuf, FileStamp)> {
    let CompilerDepProbe::Verified(deps) = probe else {
        return Vec::new();
    };
    let root_key = canonical_key(project_root);
    deps.keys()
        .filter(|path| path.starts_with(&root_key))
        .map(|path| (path.clone(), file_stamp(path)))
        .collect()
}

fn run_compiler_dep_probe(
    entry: &CompileEntry,
    tu_key: &Path,
    driver: &Path,
    dep_args: Vec<String>,
    effective_env: Vec<(String, String)>,
    probe: &HeaderProbeContext<'_>,
) -> CompilerDepProbe {
    let remaining = probe.deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return CompilerDepProbe::Inconclusive;
    }
    let timeout = remaining.min(probe.per_probe_timeout);
    let spec = CommandSpec::new(
        driver.to_string_lossy(),
        dep_args.into_iter().map(Arg::Literal).collect(),
        &entry.directory,
        timeout,
    )
    .with_env(effective_env);
    let Ok(output) = ProcessRunner.run(&spec, &[]) else {
        return CompilerDepProbe::Inconclusive;
    };
    if output.timed_out {
        return CompilerDepProbe::Inconclusive;
    }
    let mut deps: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for raw in parse_depfile_paths(&output.stdout) {
        let key = canonical_key(&resolve_entry_file(&entry.directory, &raw));
        let spellings = deps.entry(key).or_default();
        if !spellings.contains(&raw) {
            spellings.push(raw);
        }
    }
    if deps.contains_key(tu_key) {
        CompilerDepProbe::Verified(deps)
    } else {
        CompilerDepProbe::Inconclusive
    }
}

fn find_depfile_path(directory: &Path, arguments: &[String]) -> Option<PathBuf> {
    if let Some(explicit) = extract_flag_value(arguments, "-MF") {
        return Some(resolve_entry_file(directory, explicit));
    }
    let has_md = arguments
        .iter()
        .any(|arg| matches!(arg.as_str(), "-MD" | "-MMD"));
    if !has_md {
        return None;
    }
    let obj = resolve_entry_file(directory, extract_flag_value(arguments, "-o")?);
    let direct = PathBuf::from(format!("{}.d", obj.display()));
    if direct.is_file() {
        return Some(direct);
    }
    let stem_d = obj.with_extension("d");
    stem_d.is_file().then_some(stem_d)
}

fn extract_flag_value<'a>(arguments: &'a [String], flag: &str) -> Option<&'a str> {
    let mut idx = 0usize;
    while idx < arguments.len() {
        let arg = arguments[idx].as_str();
        if arg == flag {
            return arguments.get(idx + 1).map(String::as_str);
        }
        if let Some(rest) = arg.strip_prefix(flag)
            && !rest.is_empty()
        {
            return Some(rest);
        }
        idx += 1;
    }
    None
}

fn parse_depfile_paths(text: &str) -> Vec<String> {
    let joined = text.replace("\\\r\n", " ").replace("\\\n", " ");
    let body = joined
        .split_once(": ")
        .or_else(|| joined.split_once(":\t"))
        .or_else(|| joined.split_once(":\n"))
        .map_or(joined.as_str(), |(_, rest)| rest);
    let mut paths = Vec::new();
    let mut current = String::new();
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek().is_some_and(|c| c.is_whitespace()) {
            if let Some(ws) = chars.next() {
                current.push(ws);
            }
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                paths.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        paths.push(current);
    }
    paths
}

struct IncludeSearchDirs {
    iquote: Vec<PathBuf>,
    standard: Vec<PathBuf>,
    fallback: PathBuf,
}

fn extract_include_dirs(directory: &Path, arguments: &[String]) -> IncludeSearchDirs {
    let mut search = IncludeSearchDirs {
        iquote: Vec::new(),
        standard: Vec::new(),
        fallback: directory.to_path_buf(),
    };
    let mut idx = 1usize;
    while idx < arguments.len() {
        let arg = &arguments[idx];
        if let Some((flag, val)) = split_include_arg(arguments, &mut idx) {
            let resolved = resolve_entry_file(directory, val);
            if flag == "-iquote" {
                search.iquote.push(resolved);
            } else {
                search.standard.push(resolved);
            }
        } else if arg == "--" {
            break;
        }
        idx += 1;
    }
    search
}

fn split_include_arg<'a>(
    arguments: &'a [String],
    idx: &mut usize,
) -> Option<(&'static str, &'a str)> {
    let arg = arguments[*idx].as_str();
    for flag in ["-iquote", "-I", "-isystem", "-idirafter"] {
        if arg == flag {
            let next = arguments.get(*idx + 1)?;
            *idx += 1;
            return Some((flag, next.as_str()));
        }
        if let Some(rest) = arg.strip_prefix(flag)
            && !rest.is_empty()
        {
            return Some((flag, rest));
        }
    }
    None
}

fn scan_file_includes(
    file: &Path,
    header_key: &Path,
    search: &IncludeSearchDirs,
    depth: usize,
    visited: &mut BTreeSet<PathBuf>,
) -> bool {
    if depth > MAX_INCLUDE_DEPTH || visited.len() >= MAX_VISITED_INCLUDES {
        return false;
    }
    let key = canonical_key(file);
    if !visited.insert(key) {
        return false;
    }
    let Ok(text) = fs::read_to_string(file) else {
        return false;
    };
    let file_dir = file.parent().unwrap_or(&search.fallback);
    for (quoted, target) in parse_active_includes(&text) {
        if let Some(resolved) = resolve_include_path(file_dir, &target, quoted, search) {
            if canonical_key(&resolved) == header_key {
                return true;
            }
            if scan_file_includes(&resolved, header_key, search, depth + 1, visited) {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
struct CondFrame {
    parent_active: bool,
    branch_active: bool,
    taken: bool,
    uncertain: bool,
}

/// Extracts only unconditionally active `#include` directives when compiler `-M` evidence is
/// unavailable. Only numeric integer literal `#if 1` / `#if 0` conditions are resolved; any
/// `#ifdef`, `#ifndef`, `#elifdef`, `#elifndef`, non-numeric `#if` (including `#if true` /
/// `#if false`), or unrecognized conditional directive is treated as uncertain so neither branch
/// is certified.
fn parse_active_includes(text: &str) -> Vec<(bool, String)> {
    let logical_lines = extract_logical_directive_lines(text);
    let mut out = Vec::new();
    let mut stack: Vec<CondFrame> = Vec::new();
    for line in logical_lines {
        let Some(after_hash) = line.trim_start().strip_prefix('#') else {
            continue;
        };
        let (kw, tail) = split_directive_kw(after_hash.trim_start());
        if !step_directive(kw, tail, &mut stack, &mut out) {
            return Vec::new();
        }
    }
    out
}

fn step_directive(
    kw: &str,
    tail: &str,
    stack: &mut Vec<CondFrame>,
    out: &mut Vec<(bool, String)>,
) -> bool {
    let active = stack.last().is_none_or(|f| f.branch_active);
    match kw {
        "if" => push_cond(stack, active, eval_literal_if_expr(tail)),
        "ifdef" | "ifndef" => push_cond(stack, active, TriBool::Uncertain),
        "elif" => return apply_elif(stack, eval_literal_if_expr(tail)),
        "elifdef" | "elifndef" => return apply_elif(stack, TriBool::Uncertain),
        "else" => {
            if stack.is_empty() {
                return false;
            }
            handle_else(stack);
        }
        "endif" => return stack.pop().is_some(),
        "include" | "include_next" if active => {
            if let Some(inc) = parse_include_target(tail) {
                out.push(inc);
            }
        }
        other if other.starts_with("elif") => return apply_elif(stack, TriBool::Uncertain),
        other if other.starts_with("if") => push_cond(stack, active, TriBool::Uncertain),
        _ => {}
    }
    true
}

fn apply_elif(stack: &mut [CondFrame], cond: TriBool) -> bool {
    if stack.is_empty() {
        return false;
    }
    handle_elif(stack, cond);
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TriBool {
    True,
    False,
    Uncertain,
}

fn push_cond(stack: &mut Vec<CondFrame>, parent_active: bool, cond: TriBool) {
    let branch_active = parent_active && cond == TriBool::True;
    stack.push(CondFrame {
        parent_active,
        branch_active,
        taken: cond == TriBool::True,
        uncertain: cond == TriBool::Uncertain,
    });
}

fn handle_elif(stack: &mut [CondFrame], cond: TriBool) {
    let Some(top) = stack.last_mut() else {
        return;
    };
    if !top.parent_active || top.taken || top.uncertain {
        top.branch_active = false;
        return;
    }
    match cond {
        TriBool::True => {
            top.branch_active = true;
            top.taken = true;
        }
        TriBool::False => top.branch_active = false,
        TriBool::Uncertain => {
            top.branch_active = false;
            top.uncertain = true;
        }
    }
}

fn handle_else(stack: &mut [CondFrame]) {
    let Some(top) = stack.last_mut() else {
        return;
    };
    if !top.parent_active || top.taken || top.uncertain {
        top.branch_active = false;
    } else {
        top.branch_active = true;
        top.taken = true;
    }
}

fn eval_literal_if_expr(tail: &str) -> TriBool {
    match tail.trim() {
        "0" => TriBool::False,
        "1" => TriBool::True,
        _ => TriBool::Uncertain,
    }
}

fn split_directive_kw(rest: &str) -> (&str, &str) {
    let kw_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    (&rest[..kw_len], rest[kw_len..].trim_start())
}

fn parse_include_target(rest: &str) -> Option<(bool, String)> {
    if let Some(inner) = rest.strip_prefix('"').and_then(|s| s.split('"').next())
        && !inner.is_empty()
    {
        return Some((true, inner.to_owned()));
    }
    if let Some(inner) = rest.strip_prefix('<').and_then(|s| s.split('>').next())
        && !inner.is_empty()
    {
        return Some((false, inner.to_owned()));
    }
    None
}

/// Strips comments, ordinary quoted strings, and multiline raw string literals while preserving
/// logical preprocessor lines (handling `\` + newline splicing).
fn extract_logical_directive_lines(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(splice) = splice_len(&bytes[i..]) {
            i += splice;
            continue;
        }
        if bytes[i] == b'\n' {
            if !current.trim().is_empty() {
                lines.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i = skip_line_comment(bytes, i + 2);
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_block_comment(bytes, i + 2);
            current.push(' ');
            continue;
        }
        if let Some(next) = skip_raw_string_literal(source, i) {
            current.push(' ');
            i = next;
            continue;
        }
        if current.trim_start().starts_with('#') {
            if let Some(ch) = source[i..].chars().next() {
                current.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }
        if matches!(bytes[i], b'"' | b'\'') {
            i = skip_quoted_literal(bytes, i, bytes[i]);
            current.push(' ');
            continue;
        }
        if let Some(ch) = source[i..].chars().next() {
            current.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    if !current.trim().is_empty() {
        lines.push(current);
    }
    lines
}

fn splice_len(bytes: &[u8]) -> Option<usize> {
    if bytes.first() != Some(&b'\\') {
        return None;
    }
    match bytes.get(1) {
        Some(b'\n') => Some(2),
        Some(b'\r') if bytes.get(2) == Some(&b'\n') => Some(3),
        _ => None,
    }
}

fn skip_line_comment(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if let Some(splice) = splice_len(&bytes[i..]) {
            i += splice;
            continue;
        }
        if bytes[i] == b'\n' {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_raw_string_literal(source: &str, start: usize) -> Option<usize> {
    let rest = &source[start..];
    let after_open = ["u8R\"", "uR\"", "UR\"", "LR\"", "R\""]
        .iter()
        .find_map(|prefix| rest.strip_prefix(prefix).map(|tail| (prefix.len(), tail)))?;
    let (prefix_len, tail) = after_open;
    let (delim, body) = tail.split_once('(')?;
    if delim.len() > 16
        || delim
            .bytes()
            .any(|b| matches!(b, b')' | b'\\' | b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c))
    {
        return None;
    }
    let closing = format!("){delim}\"");
    let end_offset = match body.find(&closing) {
        Some(pos) => prefix_len + delim.len() + 1 + pos + closing.len(),
        None => rest.len(),
    };
    Some(start + end_offset)
}

fn skip_quoted_literal(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if let Some(splice) = splice_len(&bytes[i..]) {
            i += splice;
            continue;
        }
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        if bytes[i] == b'\n' {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn resolve_include_path(
    file_dir: &Path,
    target: &str,
    quoted: bool,
    search: &IncludeSearchDirs,
) -> Option<PathBuf> {
    let raw = Path::new(target);
    if raw.is_absolute() {
        return raw.is_file().then(|| normalize(raw));
    }
    let mut bases: Vec<&Path> = Vec::new();
    if quoted {
        bases.push(file_dir);
        bases.extend(search.iquote.iter().map(PathBuf::as_path));
    }
    bases.extend(search.standard.iter().map(PathBuf::as_path));
    bases.push(search.fallback.as_path());
    for base in bases {
        let candidate = normalize(&base.join(raw));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn normalized_rel(path: &Path) -> String {
    normalize(path).to_string_lossy().replace('\\', "/")
}

/// Builds a `clang-tidy --header-filter=...` regex that matches canonical absolute, normalized
/// absolute, unnormalized absolute (`<tu_dir>/../include/a.hpp` and `<entry_dir>/../include/a.hpp`),
/// `entry.directory`-relative spellings, and any raw dependency spellings reported by `clang -M`
/// (preserving transitive `../mid/../include/a.hpp`, dot-segment `./`, and symlink alias chains).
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

    fn resolve_without_path(
        root: &Path,
        target_rel: &str,
        cfg: &CppConfig,
        db: &CompilationDatabase,
    ) -> TargetResolution {
        let host = empty_host();
        let probe = HeaderProbeContext::new(root, &host, &[], &[], Duration::from_secs(5), None);
        resolve_target(root, target_rel, cfg, db, &probe)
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

        let resolved = resolve_without_path(&dir.0, "src/foo.cpp", &CppConfig::default(), &db);

        assert_eq!(
            resolved,
            TargetResolution::Resolved(ResolvedTarget {
                tu_path: foo,
                header_filter: None,
            })
        );
    }

    #[test]
    fn resolve_target_skips_unrelated_first_source_and_picks_verified_including_source() {
        let dir = Dir::new("unrelated-first");
        dir.write("include/a.hpp", "int a();\n");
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

        let TargetResolution::Resolved(resolved) =
            resolve_without_path(&dir.0, "include/a.hpp", &cfg, &db)
        else {
            panic!("expected verified TU");
        };

        assert_eq!(resolved.tu_path, a);
        let filter = resolved.header_filter.as_deref().unwrap();
        let sep = if cfg!(windows) { r"[/\\]" } else { "/" };
        let expected_rel = format!(r"\.\.{sep}include{sep}a\.hpp");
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

        let resolved = resolve_without_path(&dir.0, "include/math.hpp", &CppConfig::default(), &db);

        assert!(matches!(resolved, TargetResolution::Uncovered(_)));
    }

    #[test]
    fn resolve_target_rejects_if0_and_multiline_raw_string_includes() {
        let dir = Dir::new("inactive-inc");
        dir.write("include/a.hpp", "#error BROKEN_HEADER\n");
        let if0 = dir.write(
            "src/a.cpp",
            "#if 0\n#include \"a.hpp\"\n#endif\nint ok() { return 0; }\n",
        );
        let inc = dir.0.join("include");
        let db_if0 = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": if0.to_string_lossy(),
            "arguments": ["clang++", "-I", inc.to_string_lossy(), if0.to_string_lossy()]
        }]));
        let res_if0 = resolve_without_path(&dir.0, "include/a.hpp", &CppConfig::default(), &db_if0);
        assert!(matches!(res_if0, TargetResolution::Uncovered(_)));

        let raw = dir.write(
            "src/a.cpp",
            "const char* s = R\"(\n#include \"a.hpp\"\n)\";\nint ok() { return 0; }\n",
        );
        let db_raw = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": raw.to_string_lossy(),
            "arguments": ["clang++", "-I", inc.to_string_lossy(), raw.to_string_lossy()]
        }]));
        let res_raw = resolve_without_path(&dir.0, "include/a.hpp", &CppConfig::default(), &db_raw);
        assert!(matches!(res_raw, TargetResolution::Uncovered(_)));
    }

    #[test]
    fn resolve_target_invalidates_stale_depfile_when_intermediate_header_changes() {
        let dir = Dir::new("stale-mid-dep");
        let hdr = dir.write("include/a.hpp", "#error BROKEN\n");
        let mid = dir.write("include/mid.hpp", "#include \"a.hpp\"\n");
        let tu = dir.write(
            "src/a.cpp",
            "#include \"mid.hpp\"\nint ok() { return 0; }\n",
        );
        let dep = dir.write(
            "build/a.d",
            &format!(
                "a.o: {} {} {}\n",
                tu.display(),
                mid.display(),
                hdr.display()
            ),
        );
        // Ensure intermediate header is strictly newer than the depfile and no longer includes a.hpp.
        std::thread::sleep(std::time::Duration::from_millis(20));
        dir.write("include/mid.hpp", "// removed include\n");
        assert!(
            fs::metadata(&mid).unwrap().modified().unwrap()
                > fs::metadata(&dep).unwrap().modified().unwrap()
        );
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [
                "clang++",
                "-I", inc.to_string_lossy(),
                "-MMD", "-MF", dep.to_string_lossy(),
                tu.to_string_lossy()
            ]
        }]));

        let resolved = resolve_without_path(&dir.0, "include/a.hpp", &CppConfig::default(), &db);

        assert!(matches!(resolved, TargetResolution::Uncovered(_)));
    }

    #[test]
    fn resolve_target_resolves_header_only_library_via_test_sources() {
        let dir = Dir::new("header-only");
        dir.write(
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

        let TargetResolution::Resolved(resolved) =
            resolve_without_path(&dir.0, "include/algo.hpp", &cfg, &db)
        else {
            panic!("expected header-only test TU");
        };

        assert_eq!(resolved.tu_path, test);
    }

    #[test]
    fn resolve_target_maps_header_via_verified_unique_same_stem_tu() {
        let dir = Dir::new("same-stem");
        dir.write("include/math.hpp", "int add(int a, int b);\n");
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

        let TargetResolution::Resolved(resolved) =
            resolve_without_path(&dir.0, "include/math.hpp", &CppConfig::default(), &db)
        else {
            panic!("expected verified same-stem TU");
        };

        assert_eq!(resolved.tu_path, math);
        assert!(resolved.header_filter.is_some());
    }

    #[test]
    fn resolve_target_reports_ambiguity_when_multiple_same_stem_tus_include_header() {
        let dir = Dir::new("ambig-stem");
        dir.write("include/math.hpp", "int add(int a, int b);\n");
        let a = dir.write("src/a/math.cpp", "#include \"math.hpp\"\nint x = 1;\n");
        let b = dir.write("src/b/math.cpp", "#include \"math.hpp\"\nint y = 2;\n");
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), a.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": b.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), b.to_string_lossy()]}
        ]));

        let result = resolve_without_path(&dir.0, "include/math.hpp", &CppConfig::default(), &db);

        assert!(matches!(result, TargetResolution::Uncovered(msg) if msg.contains("multiple")));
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
    fn fallback_treats_ifdef_ifndef_and_nonliteral_if_as_uncertain_never_true() {
        let dir = Dir::new("fallback-uncertain");
        dir.write("include/a.hpp", "#error BROKEN_HEADER\n");
        let inc = dir.0.join("include");
        let guarded_cases = [
            "#ifndef __clang__\n#include \"a.hpp\"\n#endif\n",
            "#ifdef UNKNOWN_MACRO\n#include \"a.hpp\"\n#else\n#include \"a.hpp\"\n#endif\n",
            "#if !defined(__clang__)\n#include \"a.hpp\"\n#endif\n",
            "#if !__has_include(<gate.hpp>)\n#include \"a.hpp\"\n#endif\n",
            "#if true\n#include \"a.hpp\"\n#endif\n",
            "#if false\n#include \"nope.hpp\"\n#else\n#include \"a.hpp\"\n#endif\n",
            "#if 1\nint ok = 1;\n#elifdef UNKNOWN_MACRO\n#include \"a.hpp\"\n#endif\n",
            "#if 0\n#include \"nope.hpp\"\n#elifndef UNKNOWN_MACRO\n#include \"a.hpp\"\n#endif\n",
        ];
        for (idx, body) in guarded_cases.iter().enumerate() {
            let tu = dir.write(&format!("src/case{idx}.cpp"), body);
            let db = dir.db(serde_json::json!([{
                "directory": dir.0.join("build").to_string_lossy(),
                "file": tu.to_string_lossy(),
                "arguments": ["clang++", "-funknown-flag", "-I", inc.to_string_lossy(), "-c", tu.to_string_lossy()]
            }]));
            let cfg = CppConfig {
                test: vec![CppTestMapping {
                    sources: vec![
                        PathBuf::from("include/a.hpp"),
                        PathBuf::from(format!("src/case{idx}.cpp")),
                    ],
                    target: "u".into(),
                    names: vec!["U".into()],
                    ..CppTestMapping::default()
                }],
                ..CppConfig::default()
            };
            let res = resolve_without_path(&dir.0, "include/a.hpp", &cfg, &db);
            assert!(
                matches!(res, TargetResolution::Uncovered(_)),
                "case {idx} must stay uncovered when compiler evidence is unavailable: {res:?}"
            );
        }

        let lit_tu = dir.write(
            "src/a.cpp",
            "#if 0\n#include \"nope.hpp\"\n#else\n#include \"a.hpp\"\n#endif\n",
        );
        let lit_db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": lit_tu.to_string_lossy(),
            "arguments": ["clang++", "-funknown-flag", "-I", inc.to_string_lossy(), "-c", lit_tu.to_string_lossy()]
        }]));
        assert!(matches!(
            resolve_without_path(&dir.0, "include/a.hpp", &CppConfig::default(), &lit_db),
            TargetResolution::Resolved(_)
        ));
    }

    #[test]
    fn build_header_filter_includes_unnormalized_absolute_tu_dir_spelling() {
        let dir = Dir::new("unnorm-abs");
        let hdr = dir.write("include/a.hpp", "inline int* a = 0;\n");
        let tu = dir.write("src/a.cpp", "#include \"../include/a.hpp\"\n");
        let entry = CompileEntry {
            directory: dir.0.clone(),
            file: tu,
            arguments: vec!["clang++".into(), "-c".into(), "src/a.cpp".into()],
            directory_was_relative: false,
        };

        let filter = build_header_filter(&hdr, &entry, &[]);
        let expected_unnorm = dir.0.join("src").join("../include/a.hpp");
        let expected_pat = escape_path_regex_for(&expected_unnorm.to_string_lossy(), cfg!(windows));

        assert!(
            filter.contains(&expected_pat),
            "expected filter {filter} to contain {expected_pat}"
        );
    }
}
