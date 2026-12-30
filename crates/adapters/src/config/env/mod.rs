//! Per-project tool environment.
//!
//! `hookah` hooks are installed once for all projects, but the tools of one project may need
//! their own environment: a JDK, a Maven `settings.xml` for a corporate registry, a `PATH`
//! entry. [`resolve`] works out the variables for a directory and [`ProjectEnvRunner`] applies
//! them to every tool process spawned for it, in every phase (the baseline job included).
//!
//! Sources, lowest to highest precedence:
//!
//! 1. `<root>/.hookah.toml`, `[env]`: committed, shared with the team;
//! 2. `<root>/.hookah.local.toml`, `[env]`: personal, not committed;
//! 3. the user config, every `[[project]]` whose `path` matches the root, in file order (later
//!    sections win): the place for repositories that cannot take a file.
//!
//! The root is the nearest directory, from the tool's working directory up to the git root,
//! that holds a `.hookah.toml` or `.hookah.local.toml`; failing that the git root; failing that
//! the working directory itself. A broken file is skipped with a warning and never blocks.

mod expand;
pub(crate) mod file;
mod policy;
mod runner;

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use hookah_domain::model::ModelFilter;
use hookah_domain::slop::{SlopConfig, SlopMode, SlopProfile};

use crate::config::cpp::{CppSection, CppSetting};
pub use policy::{POLICY_MODE_VAR, PolicySetting};
pub use runner::ProjectEnvRunner;

use expand::{
    CompiledPattern, Context, expand, matches, matches_against_segs, may_match_tree, normalize_cow,
};

/// Project config file shared with the team.
pub const PROJECT_FILE: &str = ".hookah.toml";
/// Personal project config file, kept out of version control.
pub const LOCAL_FILE: &str = ".hookah.local.toml";
/// Environment variable that names the user config file.
pub const CONFIG_VAR: &str = "HOOKAH_CONFIG";
/// Environment variable that overrides the configured model filter (comma-separated patterns).
pub const MODELS_VAR: &str = "HOOKAH_MODELS";
/// Environment variable that overrides the configured sloppiness mode.
pub const SLOP_MODE_VAR: &str = "HOOKAH_SLOP_MODE";
/// Environment variable that disables session-start harness hints when truthy.
pub const NO_HINTS_VAR: &str = "HOOKAH_NO_HINTS";

/// An environment lookup.
pub type VarFn = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The machine facts config resolution depends on, injectable for tests.
pub struct Host {
    /// Environment lookup.
    pub var: VarFn,
    /// Whether the host is Windows (path matching ignores case there).
    pub windows: bool,
}

impl Host {
    /// The running process's environment.
    pub fn from_process() -> Self {
        Self {
            var: Box::new(|name| std::env::var(name).ok()),
            windows: cfg!(windows),
        }
    }

    fn home(&self) -> Option<String> {
        let name = if self.windows { "USERPROFILE" } else { "HOME" };
        (self.var)(name).filter(|h| !h.is_empty())
    }

    /// The user config path: `$HOOKAH_CONFIG` when absolute; on Windows
    /// `%APPDATA%\hookah\config.toml`; elsewhere `$XDG_CONFIG_HOME/hookah/config.toml` when that is
    /// absolute, else `~/.config/hookah/config.toml` (macOS included).
    pub fn user_config(&self) -> Option<PathBuf> {
        let absolute = |name: &str| {
            (self.var)(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        if let Some(path) = absolute(CONFIG_VAR) {
            return Some(path);
        }
        let base = if self.windows {
            absolute("APPDATA").or_else(|| {
                self.home()
                    .map(|h| PathBuf::from(h).join("AppData").join("Roaming"))
            })
        } else {
            absolute("XDG_CONFIG_HOME")
                .or_else(|| self.home().map(|h| PathBuf::from(h).join(".config")))
        };
        base.map(|b| b.join("hookah").join("config.toml"))
    }
}

/// One variable of the effective environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvEntry {
    /// Variable name.
    pub key: String,
    /// Expanded value.
    pub value: String,
    /// The file (and for the user config, the section) that set it last.
    pub source: String,
}

/// The effective model filter and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelSetting {
    /// Which models hooks run for.
    pub filter: ModelFilter,
    /// The config file, `[[project]]` section, or environment variable that set it.
    pub source: Option<String>,
}

/// The effective sloppiness settings and the highest precedence source that set a value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SlopSetting {
    pub config: SlopConfig,
    pub source: Option<String>,
}

impl SlopSetting {
    fn apply(&mut self, section: file::SlopSection, source: &str, warnings: &mut Vec<String>) {
        let mut applied = false;
        if let Some(mode) = section.mode {
            if let Some(mode) = SlopMode::from_name(&mode) {
                self.config.mode = mode;
                applied = true;
            } else {
                warnings.push(format!("{source}: invalid slop.mode {mode:?}; ignoring it"));
            }
        }
        if let Some(profile) = section.profile {
            if let Some(profile) = SlopProfile::from_name(&profile) {
                self.config = SlopConfig {
                    mode: self.config.mode,
                    external: self.config.external.clone(),
                    ..SlopConfig::for_profile(profile)
                };
                applied = true;
            } else {
                warnings.push(format!(
                    "{source}: invalid slop.profile {profile:?}; ignoring it"
                ));
            }
        }
        if let Some(thresholds) = section.thresholds {
            if thresholds.max_index_delta {
                warnings.push(format!("{source}: slop.thresholds.max_index_delta was retired with the composite score in v2 and is ignored"));
            }
            applied |= thresholds.apply(&mut self.config.thresholds);
        }
        if let Some(rules) = section.rules {
            applied |= rules.apply(&mut self.config.rules);
        }
        if let Some(external) = section.external {
            applied |= external.apply(&mut self.config.external, source, warnings);
        }
        if applied {
            self.source = Some(source.to_owned());
        }
    }
}

/// What config says about one project.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectEnv {
    /// The config root.
    pub root: PathBuf,
    /// The git checkout root, or [`ProjectEnv::root`] when there is none.
    pub git_root: PathBuf,
    /// The user config path, if one can be resolved (it may not exist).
    pub user_config: Option<PathBuf>,
    /// Config files that exist and parsed, lowest precedence first.
    pub files: Vec<PathBuf>,
    /// The effective variables, sorted by name.
    pub entries: Vec<EnvEntry>,
    /// The effective model filter for hook invocations.
    pub models: ModelSetting,
    /// The effective native sloppiness analysis settings.
    pub slop: SlopSetting,
    /// The effective verification policy settings.
    pub policy: PolicySetting,
    /// The effective C/C++ settings.
    pub cpp: CppSetting,
    /// Problems that made a file or value be skipped.
    pub warnings: Vec<String>,
}

impl ProjectEnv {
    /// The variables as `(name, value)` pairs.
    pub fn pairs(&self) -> Vec<(String, String)> {
        self.entries
            .iter()
            .map(|e| (e.key.clone(), e.value.clone()))
            .collect()
    }
}

/// Resolves the shell advisory switch without preparing any tool environment.
pub fn shell_guard_enabled(dir: Option<&Path>, host: &Host) -> bool {
    if let Some(value) = (host.var)("HOOKAH_SHELL_GUARD") {
        match value.trim().to_ascii_lowercase().as_str() {
            "on" | "1" | "true" => return true,
            "off" | "0" | "false" => return false,
            _ => {}
        }
    }
    let enabled = |path: &Path| {
        let text = std::fs::read_to_string(path).ok()?;
        file::parse(&text).ok()?.shell_guard.enabled
    };
    let root = dir.map(|dir| roots(dir).0);
    root.and_then(|root| {
        enabled(&root.join(LOCAL_FILE)).or_else(|| enabled(&root.join(PROJECT_FILE)))
    })
    .or_else(|| host.user_config().as_deref().and_then(enabled))
    .unwrap_or(true)
}

/// Resolves the layered `[cpp]` configuration and its validation warnings for `dir`.
pub fn resolve_cpp(dir: &Path, host: &Host) -> (crate::config::cpp::CppConfig, Vec<String>) {
    let resolved = resolve(dir, host);
    (resolved.cpp.config, resolved.cpp.warnings)
}

/// Resolves the session-start harness hint switch without preparing any tool environment.
///
/// `HOOKAH_NO_HINTS` wins over config files: values other than empty, `0`, `false`, `no`, or
/// `off` disable hints; explicit `0`/`false`/`no`/`off` re-enables them. Otherwise `.hookah.local.toml`
/// overrides `.hookah.toml`, which overrides the user config (`[hints] enabled = ...`), defaulting
/// to `true`.
pub fn hints_enabled(dir: Option<&Path>, host: &Host) -> bool {
    if let Some(value) = (host.var)(NO_HINTS_VAR) {
        let trimmed = value.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            return matches!(trimmed.as_str(), "0" | "false" | "no" | "off");
        }
    }
    let enabled = |path: &Path| {
        let text = std::fs::read_to_string(path).ok()?;
        file::parse(&text).ok()?.hints.enabled
    };
    let root = dir.map(|dir| roots(dir).0);
    root.and_then(|root| {
        enabled(&root.join(LOCAL_FILE)).or_else(|| enabled(&root.join(PROJECT_FILE)))
    })
    .or_else(|| host.user_config().as_deref().and_then(enabled))
    .unwrap_or(true)
}

/// Resolves the environment for tools that run in `dir`.
pub fn resolve(dir: &Path, host: &Host) -> ProjectEnv {
    let dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let (root, git_root) = roots(&dir);
    let home = host.home();
    let (root_text, git_text) = (text(&root), text(&git_root));
    let ctx = Context {
        home: home.as_deref(),
        root: &root_text,
        git_root: &git_text,
        var: &*host.var,
    };
    let mut out = ProjectEnv {
        root: root.clone(),
        git_root: git_root.clone(),
        user_config: host.user_config(),
        ..ProjectEnv::default()
    };
    let mut acc = LayerAccum::default();
    for name in [PROJECT_FILE, LOCAL_FILE] {
        let path = root.join(name);
        if let Some(parsed) = load(&path, &mut out) {
            let source = text(&path);
            acc.push_layer(
                source,
                parsed.models,
                parsed.slop,
                parsed.policy,
                parsed.cpp,
                parsed.env,
            );
        }
    }
    if let Some(user) = out.user_config.clone()
        && let Some(parsed) = load(&user, &mut out)
    {
        let user_text = text(&user);
        if let Some(list) = parsed.models {
            acc.user_models = Some(ModelSetting {
                filter: ModelFilter::from_patterns(list),
                source: Some(user_text.clone()),
            });
        }
        out.slop.apply(parsed.slop, &user_text, &mut out.warnings);
        out.policy
            .apply(parsed.policy, &user_text, &mut out.warnings);
        out.cpp.apply(parsed.cpp, &user_text, &mut out.warnings);
        for section in parsed.project {
            let pattern = expand(&section.path, &ctx);
            if matches(&pattern, &root_text, host.windows) {
                let source = format!("{user_text} [[project]] path = {:?}", section.path);
                acc.push_layer(
                    source,
                    section.models,
                    section.slop,
                    section.policy,
                    section.cpp,
                    section.env,
                );
            }
        }
    }
    for (source, section) in acc.slop_layers {
        out.slop.apply(section, &source, &mut out.warnings);
    }
    for (source, section) in acc.cpp_layers {
        out.cpp.apply(section, &source, &mut out.warnings);
    }
    policy::finalize(
        &mut out.policy,
        acc.policy_layers,
        &*host.var,
        &mut out.warnings,
    );
    apply_env_overrides(&mut out, host, acc.models.or(acc.user_models));
    out.entries = merge_env_entries(acc.env_layers, &ctx);
    out
}

#[derive(Default)]
struct LayerAccum {
    env_layers: Vec<(String, BTreeMap<String, String>)>,
    slop_layers: Vec<(String, file::SlopSection)>,
    policy_layers: Vec<(String, file::PolicySection)>,
    cpp_layers: Vec<(String, CppSection)>,
    user_models: Option<ModelSetting>,
    models: Option<ModelSetting>,
}

impl LayerAccum {
    fn push_layer(
        &mut self,
        source: String,
        models: Option<Vec<String>>,
        slop: file::SlopSection,
        policy: file::PolicySection,
        cpp: CppSection,
        env: BTreeMap<String, String>,
    ) {
        if let Some(list) = models {
            self.models = Some(ModelSetting {
                filter: ModelFilter::from_patterns(list),
                source: Some(source.clone()),
            });
        }
        self.slop_layers.push((source.clone(), slop));
        self.policy_layers.push((source.clone(), policy));
        self.cpp_layers.push((source.clone(), cpp));
        self.env_layers.push((source, env));
    }
}

fn apply_env_overrides(out: &mut ProjectEnv, host: &Host, resolved_models: Option<ModelSetting>) {
    if let Some(raw) = (host.var)(SLOP_MODE_VAR) {
        if let Some(mode) = SlopMode::from_name(raw.trim()) {
            out.slop.config.mode = mode;
            out.slop.source = Some(SLOP_MODE_VAR.to_owned());
        } else {
            out.warnings.push(format!(
                "{SLOP_MODE_VAR}: invalid slop mode {raw:?}; ignoring it"
            ));
        }
    }
    out.models = resolved_models.unwrap_or_default();
    if let Some(raw) = (host.var)(MODELS_VAR) {
        let parts: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if !parts.is_empty() {
            out.models = ModelSetting {
                filter: ModelFilter::from_patterns(parts),
                source: Some(MODELS_VAR.to_owned()),
            };
        }
    }
}

fn merge_env_entries(
    layers: Vec<(String, BTreeMap<String, String>)>,
    ctx: &Context<'_>,
) -> Vec<EnvEntry> {
    let mut merged: BTreeMap<String, EnvEntry> = BTreeMap::new();
    for (source, env) in layers {
        for (key, value) in env {
            let entry = EnvEntry {
                key: key.clone(),
                value: expand(&value, ctx),
                source: source.clone(),
            };
            merged.insert(key, entry);
        }
    }
    merged.into_values().collect()
}

/// True if global configuration (`HOOKAH_MODELS` or the user config file) currently defines any
/// model restriction, without needing a workspace directory.
///
/// Used when a model-switch event omits `cwd` so a fresh session still caches the switched model
/// when global filtering is active, while leaving default unfiltered installations untouched.
pub fn has_global_model_filter(host: &Host) -> bool {
    if let Some(raw) = (host.var)(MODELS_VAR) {
        let parts: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if !parts.is_empty() {
            return !ModelFilter::from_patterns(parts).is_all();
        }
    }
    let Some(user_path) = host.user_config() else {
        return false;
    };
    let Ok(content) = std::fs::read_to_string(user_path) else {
        return false;
    };
    let Ok(parsed) = file::parse(&content) else {
        return false;
    };
    let top_restricted = parsed
        .models
        .as_ref()
        .is_some_and(|list| !ModelFilter::from_patterns(list.iter().cloned()).is_all());
    let any_section_restricted = parsed.project.iter().any(|section| {
        section
            .models
            .as_ref()
            .is_some_and(|list| !ModelFilter::from_patterns(list.iter().cloned()).is_all())
    });
    top_restricted || any_section_restricted
}

/// Outcome of scanning one or more workspace trees for an effective model restriction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeFilterScan {
    /// Found an effective model restriction.
    Found,
    /// Completed scanning every workspace tree and found no effective model restriction.
    None,
    /// Stopped early because the caller's deadline expired before scanning finished.
    TimedOut,
}

/// True if `dir` itself, a matching `[[project]]` section of the user config, `HOOKAH_MODELS`, or
/// any nested `.hookah.toml` / `.hookah.local.toml` below `dir` currently restricts models (i.e.
/// resolves to something other than [`ModelFilter::All`]).
///
/// When `HOOKAH_MODELS` is set in the environment it overrides every config file, so
/// `HOOKAH_MODELS="*"` immediately returns `false` without walking the tree.
pub fn has_model_filter_in_tree(dir: &Path, host: &Host) -> bool {
    matches!(
        has_model_filter_in_trees_until(std::slice::from_ref(&dir.to_path_buf()), host, None),
        TreeFilterScan::Found
    )
}

/// Scans all `roots` for an effective model restriction, checking every root directly first and
/// then walking nested directories round-robin in breadth-first order so a large unrestricted
/// workspace cannot starve a smaller filtered workspace.
///
/// Stops early and returns [`TreeFilterScan::TimedOut`] once `deadline` passes (if set),
/// distinguishing an incomplete scan from a completed [`TreeFilterScan::None`] result.
///
/// The deadline is checked cooperatively before filesystem preflight, before each direct root,
/// and between directory scans; an in-progress filesystem read or directory enumeration is not
/// preempted.
pub fn has_model_filter_in_trees_until(
    roots: &[PathBuf],
    host: &Host,
    deadline: Option<Instant>,
) -> TreeFilterScan {
    has_model_filter_in_trees_with(
        roots,
        host,
        deadline,
        || {
            std::thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(1)
                .clamp(1, 8)
        },
        Instant::now,
    )
}

fn has_model_filter_in_trees_with(
    roots: &[PathBuf],
    host: &Host,
    deadline: Option<Instant>,
    worker_count: impl FnOnce() -> usize,
    now: impl Fn() -> Instant + Sync,
) -> TreeFilterScan {
    if let Some(raw) = (host.var)(MODELS_VAR) {
        let parts: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if !parts.is_empty() {
            return if ModelFilter::from_patterns(parts).is_all() {
                TreeFilterScan::None
            } else {
                TreeFilterScan::Found
            };
        }
    }
    if roots.is_empty() {
        return TreeFilterScan::None;
    }
    if let Some(limit) = deadline
        && now() >= limit
    {
        return TreeFilterScan::TimedOut;
    }
    let user_config = host.user_config();
    let user_text = user_config.as_deref().map(text);
    let user_parsed = user_config
        .as_deref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|content| file::parse(&content).ok());
    let home = host.home();
    let mut queues = Vec::with_capacity(roots.len());
    let mut unpruned_list = Vec::with_capacity(roots.len());
    for (root_idx, root) in roots.iter().enumerate() {
        if let Some(limit) = deadline
            && now() >= limit
        {
            return TreeFilterScan::TimedOut;
        }
        let dir = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let resolved = resolve(&dir, host);
        if !resolved.models.filter.is_all() {
            return TreeFilterScan::Found;
        }
        let mut check_unmarked = false;
        let mut unpruned = Unpruned::default();
        if let Some(parsed) = &user_parsed {
            let dir_text = text(&dir);
            let (root_text, git_text) = (text(&resolved.root), text(&resolved.git_root));
            let ctx = Context {
                home: home.as_deref(),
                root: &root_text,
                git_root: &git_text,
                var: &*host.var,
            };
            let any_dynamic = parsed
                .project
                .iter()
                .any(|s| s.path.contains("{root}") || s.path.contains("{git_root}"));
            for section in &parsed.project {
                let restricted = section
                    .models
                    .as_ref()
                    .is_some_and(|list| !ModelFilter::from_patterns(list.iter().cloned()).is_all());
                if !restricted {
                    continue;
                }
                if let Some(user_text) = &user_text {
                    unpruned
                        .rule_sources
                        .push(format!("{user_text} [[project]] path = {:?}", section.path));
                }
                if section.path.contains("{root}") || section.path.contains("{git_root}") {
                    unpruned.has_dynamic = true;
                    unpruned.dynamic_patterns.push(section.path.clone());
                    continue;
                }
                let expanded = expand(&section.path, &ctx);
                // Ignore static sections that cannot match `dir` or any descendant of `dir`, and
                // static sections that already matched `resolved.root` (since `resolved` stayed
                // `All`, a later static section matching `resolved.root` overrode them for the
                // whole subtree).
                if !may_match_tree(&expanded, &dir_text, host.windows) {
                    continue;
                }
                let already_overridden_at_root =
                    !any_dynamic && matches(&expanded, &root_text, host.windows);
                if !already_overridden_at_root {
                    unpruned
                        .static_patterns
                        .push(CompiledPattern::new(&expanded, host.windows));
                }
            }
            // Without an enclosing config or Git root, unmarked directories can match user project
            // rules under their own paths when at least one relevant static or dynamic
            // rule can actually match inside `dir`. Once a root is established, only a new root
            // can change the filter.
            check_unmarked = resolved.root == dir
                && (!unpruned.static_patterns.is_empty() || unpruned.has_dynamic);
        }
        queues.push(RootQueue {
            queue: VecDeque::from([ScanItem {
                root_idx,
                dir,
                nested: false,
                check_unmarked,
                rule_only: false,
            }]),
            deferred: VecDeque::new(),
        });
        unpruned_list.push(unpruned);
    }
    scan_nested_model_filters(
        queues,
        &unpruned_list,
        home.as_deref(),
        host,
        deadline,
        worker_count,
        now,
    )
}

struct ScanItem {
    root_idx: usize,
    dir: PathBuf,
    nested: bool,
    check_unmarked: bool,
    rule_only: bool,
}

struct RootQueue {
    queue: VecDeque<ScanItem>,
    deferred: VecDeque<ScanItem>,
}

#[derive(Default)]
struct Unpruned {
    static_patterns: Vec<CompiledPattern>,
    dynamic_patterns: Vec<String>,
    has_dynamic: bool,
    rule_sources: Vec<String>,
}

impl Unpruned {
    fn allows_static(&self, sub: &Path, windows: bool) -> bool {
        if self.static_patterns.is_empty() {
            return false;
        }
        let sub_text = sub.to_string_lossy();
        let norm = normalize_cow(&sub_text, windows);
        let segs: Vec<&str> = norm.split('/').collect();
        self.static_patterns
            .iter()
            .any(|p| p.may_match_tree_segs(&segs))
    }

    fn matches_unmarked(&self, dir: &Path, home: Option<&str>, host: &Host) -> bool {
        if self.static_patterns.is_empty() && self.dynamic_patterns.is_empty() {
            return false;
        }
        let dir_text = dir.to_string_lossy();
        let norm = normalize_cow(&dir_text, host.windows);
        let segs: Vec<&str> = norm.split('/').collect();
        if self.static_patterns.iter().any(|p| p.matches_segs(&segs)) {
            return true;
        }
        if self.dynamic_patterns.is_empty() {
            return false;
        }
        let ctx = Context {
            home,
            root: &dir_text,
            git_root: &dir_text,
            var: &*host.var,
        };
        self.dynamic_patterns
            .iter()
            .any(|raw| matches_against_segs(&expand(raw, &ctx), &segs, host.windows))
    }

    fn matches_rule_source(&self, source: Option<&str>) -> bool {
        source.is_some_and(|s| self.rule_sources.iter().any(|rs| rs == s))
    }
}

/// Standard Cache Directory Tagging header (<https://bford.info/cachedir/>), written by Cargo
/// (`target/CACHEDIR.TAG`), pytest, mypy, ruff, and similar build/cache tools.
const CACHEDIR_TAG_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

fn is_valid_cachedir_tag(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; CACHEDIR_TAG_SIGNATURE.len()];
    file.read_exact(&mut buf).is_ok() && buf == *CACHEDIR_TAG_SIGNATURE
}

fn same_path_entry(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!(
            (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)),
            (Ok(ma), Ok(mb)) if ma.dev() == mb.dev() && ma.ino() == mb.ino()
        )
    }
    #[cfg(not(unix))]
    {
        let _ = a;
        std::fs::symlink_metadata(b).is_ok()
    }
}

fn entry_matches_name(
    parent: &Path,
    entry: &std::fs::DirEntry,
    name: &str,
    canonical: &str,
    windows: bool,
) -> bool {
    if name == canonical {
        return true;
    }
    name.eq_ignore_ascii_case(canonical)
        && (windows || same_path_entry(&entry.path(), &parent.join(canonical)))
}

fn dir_matches_name(dir: &Path, canonical: &str, windows: bool) -> bool {
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name == canonical {
        return true;
    }
    name.eq_ignore_ascii_case(canonical)
        && (windows
            || dir
                .parent()
                .is_some_and(|parent| same_path_entry(dir, &parent.join(canonical))))
}

#[derive(Clone, Copy)]
enum DirKind {
    Other,
    NodeModules,
    Hg,
    Svn,
}

impl DirKind {
    fn of(dir: &Path, windows: bool) -> Self {
        if dir_matches_name(dir, "node_modules", windows) {
            Self::NodeModules
        } else if dir_matches_name(dir, ".hg", windows) {
            Self::Hg
        } else if dir_matches_name(dir, ".svn", windows) {
            Self::Svn
        } else {
            Self::Other
        }
    }
}

fn is_generated_or_vcs_marker(
    dir: &Path,
    entry: &std::fs::DirEntry,
    name_str: &str,
    kind: std::fs::FileType,
    dir_kind: DirKind,
    windows: bool,
) -> bool {
    // Per https://bford.info/cachedir/, a cache tag must be a regular file (never a symlink).
    if kind.is_file()
        && entry_matches_name(dir, entry, name_str, "CACHEDIR.TAG", windows)
        && is_valid_cachedir_tag(&entry.path())
    {
        return true;
    }
    if kind.is_file() && entry_matches_name(dir, entry, name_str, "pyvenv.cfg", windows) {
        return true;
    }
    match dir_kind {
        DirKind::NodeModules => {
            let pkg_file = kind.is_file()
                && [".package-lock.json", ".modules.yaml", ".yarn-integrity"]
                    .iter()
                    .any(|m| entry_matches_name(dir, entry, name_str, m, windows));
            let pkg_dir = kind.is_dir()
                && [".bin", ".pnpm", ".cache"]
                    .iter()
                    .any(|m| entry_matches_name(dir, entry, name_str, m, windows));
            pkg_file || pkg_dir
        }
        DirKind::Hg => {
            let hg_file = kind.is_file()
                && ["requires", "dirstate"]
                    .iter()
                    .any(|m| entry_matches_name(dir, entry, name_str, m, windows));
            let hg_dir =
                kind.is_dir() && entry_matches_name(dir, entry, name_str, "store", windows);
            hg_file || hg_dir
        }
        DirKind::Svn => {
            kind.is_file()
                && ["wc.db", "entries"]
                    .iter()
                    .any(|m| entry_matches_name(dir, entry, name_str, m, windows))
        }
        DirKind::Other => false,
    }
}

/// Scans one directory, returning `true` when an effective model restriction is found and pushing
/// child directories onto `out_queue` / `out_deferred`.
fn scan_one_dir(
    item: ScanItem,
    unpruned: &Unpruned,
    home: Option<&str>,
    host: &Host,
    out_queue: &mut Vec<ScanItem>,
    out_deferred: &mut Vec<ScanItem>,
) -> bool {
    let ScanItem {
        root_idx,
        dir,
        nested,
        check_unmarked,
        rule_only,
    } = item;
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return false;
    };
    let check_generated = nested;
    let dir_kind = if check_generated {
        DirKind::of(&dir, host.windows)
    } else {
        DirKind::Other
    };

    let mut child_dirs: Vec<PathBuf> = Vec::new();
    let mut marks_root = false;
    let mut generated_or_vcs = false;

    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            if kind.is_dir() {
                child_dirs.push(entry.path());
            }
            continue;
        };

        if name_str.starts_with('.') {
            if matches!(name_str, PROJECT_FILE | LOCAL_FILE) {
                if kind.is_file() || (kind.is_symlink() && entry.path().is_file()) {
                    marks_root = true;
                    continue;
                }
            } else if name_str.eq_ignore_ascii_case(PROJECT_FILE) {
                let entry_path = entry.path();
                let canonical = dir.join(PROJECT_FILE);
                if same_path_entry(&entry_path, &canonical) && canonical.is_file() {
                    marks_root = true;
                    continue;
                }
            } else if name_str.eq_ignore_ascii_case(LOCAL_FILE) {
                let entry_path = entry.path();
                let canonical = dir.join(LOCAL_FILE);
                if same_path_entry(&entry_path, &canonical) && canonical.is_file() {
                    marks_root = true;
                    continue;
                }
            } else if name_str == ".git" {
                marks_root |= !kind.is_symlink() || entry.path().exists();
                continue;
            } else if name_str.eq_ignore_ascii_case(".git") {
                let entry_path = entry.path();
                let canonical = dir.join(".git");
                if same_path_entry(&entry_path, &canonical)
                    && (!kind.is_symlink() || canonical.exists())
                {
                    marks_root = true;
                    continue;
                }
            }
        }

        if check_generated
            && !generated_or_vcs
            && is_generated_or_vcs_marker(&dir, &entry, name_str, kind, dir_kind, host.windows)
        {
            generated_or_vcs = true;
        }

        if !kind.is_symlink() && kind.is_dir() {
            child_dirs.push(entry.path());
        }
    }

    if nested && (marks_root || (check_unmarked && unpruned.matches_unmarked(&dir, home, host))) {
        let env = resolve(&dir, host);
        if !env.models.filter.is_all()
            && (!rule_only || unpruned.matches_rule_source(env.models.source.as_deref()))
        {
            return true;
        }
    }

    let child_check = check_unmarked && !marks_root;
    // Directories verified as caches (`CACHEDIR.TAG`), virtualenvs (`pyvenv.cfg`),
    // package-manager `node_modules`, or `.hg`/`.svn` internals (without their own `.git`
    // or `.hookah*.toml` root marker) are pruned unless a `[[project]]` rule can match
    // below them, in which case they are only probed in `rule_only` mode.
    if generated_or_vcs && !marks_root {
        for sub in child_dirs {
            if unpruned.allows_static(&sub, host.windows) {
                out_queue.push(ScanItem {
                    root_idx,
                    dir: sub,
                    nested: true,
                    check_unmarked: child_check,
                    rule_only: true,
                });
            } else if unpruned.has_dynamic {
                out_deferred.push(ScanItem {
                    root_idx,
                    dir: sub,
                    nested: true,
                    check_unmarked: child_check,
                    rule_only: true,
                });
            }
        }
    } else {
        for sub in child_dirs {
            out_queue.push(ScanItem {
                root_idx,
                dir: sub,
                nested: true,
                check_unmarked: child_check,
                rule_only,
            });
        }
    }
    false
}

struct SharedQueues {
    roots: Vec<RootQueue>,
    next_root: usize,
    active_workers: usize,
    draining_deferred: bool,
}

impl SharedQueues {
    fn pop_batch(&mut self, from_deferred: bool, max: usize, out: &mut Vec<ScanItem>) -> bool {
        let len = self.roots.len();
        let start = out.len();
        for _ in start..max {
            let Some(item) = (0..len).find_map(|_| {
                let idx = self.next_root;
                self.next_root = (idx + 1) % len;
                let root = &mut self.roots[idx];
                if from_deferred {
                    root.deferred.pop_front()
                } else {
                    root.queue.pop_front()
                }
            }) else {
                break;
            };
            out.push(item);
        }
        out.len() != start
    }

    fn push_all(&mut self, normal: &mut Vec<ScanItem>, deferred: &mut Vec<ScanItem>) {
        for item in normal.drain(..) {
            self.roots[item.root_idx].queue.push_back(item);
        }
        for item in deferred.drain(..) {
            self.roots[item.root_idx].deferred.push_back(item);
        }
    }
}

const PARALLEL_BATCH_SIZE: usize = 16;

fn scan_stopped(found: &AtomicBool, timed_out: &AtomicBool) -> bool {
    found.load(Ordering::Relaxed) || timed_out.load(Ordering::Relaxed)
}

fn run_parallel_scan(
    queues: Vec<RootQueue>,
    next_root: usize,
    workers: usize,
    deadline: Option<Instant>,
    now: &(impl Fn() -> Instant + Sync),
    scan_item: &(impl Fn(ScanItem, &mut Vec<ScanItem>, &mut Vec<ScanItem>) -> bool + Sync),
) -> TreeFilterScan {
    let shared = Mutex::new(SharedQueues {
        roots: queues,
        next_root,
        active_workers: 0,
        draining_deferred: false,
    });
    let cv = Condvar::new();
    let found = AtomicBool::new(false);
    let timed_out = AtomicBool::new(false);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut batch = Vec::with_capacity(PARALLEL_BATCH_SIZE);
                let mut local_queue = Vec::new();
                let mut local_deferred = Vec::new();
                loop {
                    batch.clear();
                    {
                        let mut guard = shared
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        loop {
                            if scan_stopped(&found, &timed_out) {
                                return;
                            }
                            if guard.pop_batch(false, PARALLEL_BATCH_SIZE, &mut batch) {
                                guard.draining_deferred = false;
                                guard.active_workers += 1;
                                break;
                            }
                            if guard.draining_deferred
                                && guard.pop_batch(true, PARALLEL_BATCH_SIZE, &mut batch)
                            {
                                guard.active_workers += 1;
                                break;
                            }
                            if guard.active_workers == 0 {
                                if guard.pop_batch(true, PARALLEL_BATCH_SIZE, &mut batch) {
                                    guard.draining_deferred = true;
                                    guard.active_workers += 1;
                                    cv.notify_all();
                                    break;
                                }
                                cv.notify_all();
                                return;
                            }
                            guard = cv
                                .wait(guard)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    }

                    let mut hit_found = false;
                    let mut hit_timeout = false;
                    for item in batch.drain(..) {
                        if scan_stopped(&found, &timed_out) {
                            break;
                        }
                        if let Some(limit) = deadline
                            && now() >= limit
                        {
                            hit_timeout = true;
                            break;
                        }
                        if scan_item(item, &mut local_queue, &mut local_deferred) {
                            hit_found = true;
                            break;
                        }
                    }

                    let mut guard = shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.active_workers -= 1;
                    if hit_found {
                        found.store(true, Ordering::Relaxed);
                        cv.notify_all();
                        return;
                    }
                    if hit_timeout {
                        timed_out.store(true, Ordering::Relaxed);
                        cv.notify_all();
                        return;
                    }
                    if !local_queue.is_empty() || !local_deferred.is_empty() {
                        guard.push_all(&mut local_queue, &mut local_deferred);
                        cv.notify_all();
                    }
                }
            });
        }
    });

    if found.load(Ordering::Relaxed) {
        TreeFilterScan::Found
    } else if timed_out.load(Ordering::Relaxed) {
        TreeFilterScan::TimedOut
    } else {
        TreeFilterScan::None
    }
}

fn scan_nested_model_filters(
    mut queues: Vec<RootQueue>,
    unpruned: &[Unpruned],
    home: Option<&str>,
    host: &Host,
    deadline: Option<Instant>,
    worker_count: impl FnOnce() -> usize,
    now: impl Fn() -> Instant + Sync,
) -> TreeFilterScan {
    // Run a short single-threaded round-robin BFS warmup so typical small workspaces and
    // shallow multi-root filters finish with zero thread-spawn overhead.
    const WARMUP_DIRS: usize = 64;

    let mut out_queue = Vec::new();
    let mut out_deferred = Vec::new();
    let mut visited = 0usize;
    let mut next_root = 0usize;
    let root_count = queues.len();

    while visited < WARMUP_DIRS {
        let use_deferred = queues.iter().all(|r| r.queue.is_empty());
        let mut next = None;
        for _ in 0..root_count {
            let idx = next_root;
            next_root = (idx + 1) % root_count;
            let popped = if use_deferred {
                queues[idx].deferred.pop_front()
            } else {
                queues[idx].queue.pop_front()
            };
            if popped.is_some() {
                next = popped;
                break;
            }
        }
        let Some(item) = next else {
            return TreeFilterScan::None;
        };
        if let Some(limit) = deadline
            && now() >= limit
        {
            return TreeFilterScan::TimedOut;
        }
        visited += 1;
        let root_idx = item.root_idx;
        if scan_one_dir(
            item,
            &unpruned[root_idx],
            home,
            host,
            &mut out_queue,
            &mut out_deferred,
        ) {
            return TreeFilterScan::Found;
        }
        for child in out_queue.drain(..) {
            queues[child.root_idx].queue.push_back(child);
        }
        for child in out_deferred.drain(..) {
            queues[child.root_idx].deferred.push_back(child);
        }
    }

    if queues
        .iter()
        .all(|r| r.queue.is_empty() && r.deferred.is_empty())
    {
        return TreeFilterScan::None;
    }

    if let Some(limit) = deadline
        && now() >= limit
    {
        return TreeFilterScan::TimedOut;
    }

    let workers = worker_count();
    if workers <= 1 {
        loop {
            let use_deferred = queues.iter().all(|r| r.queue.is_empty());
            let mut next = None;
            for _ in 0..root_count {
                let idx = next_root;
                next_root = (idx + 1) % root_count;
                let popped = if use_deferred {
                    queues[idx].deferred.pop_front()
                } else {
                    queues[idx].queue.pop_front()
                };
                if popped.is_some() {
                    next = popped;
                    break;
                }
            }
            let Some(item) = next else {
                return TreeFilterScan::None;
            };
            if let Some(limit) = deadline
                && now() >= limit
            {
                return TreeFilterScan::TimedOut;
            }
            let root_idx = item.root_idx;
            if scan_one_dir(
                item,
                &unpruned[root_idx],
                home,
                host,
                &mut out_queue,
                &mut out_deferred,
            ) {
                return TreeFilterScan::Found;
            }
            for child in out_queue.drain(..) {
                queues[child.root_idx].queue.push_back(child);
            }
            for child in out_deferred.drain(..) {
                queues[child.root_idx].deferred.push_back(child);
            }
        }
    }

    run_parallel_scan(
        queues,
        next_root,
        workers,
        deadline,
        &now,
        &|item, local_queue, local_deferred| {
            let root_idx = item.root_idx;
            scan_one_dir(
                item,
                &unpruned[root_idx],
                home,
                host,
                local_queue,
                local_deferred,
            )
        },
    )
}

/// Reads one config file; records it in `out.files`, or a warning when it is unusable. A file
/// that does not exist is silent.
fn load(path: &Path, out: &mut ProjectEnv) -> Option<file::ConfigFile> {
    let text_of = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            out.warnings
                .push(format!("{}: cannot read: {e}; ignoring it", text(path)));
            return None;
        }
    };
    match file::parse(&text_of) {
        Ok(parsed) => {
            out.files.push(path.to_path_buf());
            Some(parsed)
        }
        Err(e) => {
            out.warnings
                .push(format!("{}: {e}; ignoring it", text(path)));
            None
        }
    }
}

/// `(config root, git root)` for a directory; see the module docs.
fn roots(dir: &Path) -> (PathBuf, PathBuf) {
    let mut config_root: Option<&Path> = None;
    let mut git_root: Option<&Path> = None;
    for ancestor in dir.ancestors() {
        if config_root.is_none()
            && (ancestor.join(PROJECT_FILE).is_file() || ancestor.join(LOCAL_FILE).is_file())
        {
            config_root = Some(ancestor);
        }
        if ancestor.join(".git").exists() {
            git_root = Some(ancestor);
            break;
        }
    }
    let root = config_root.or(git_root).unwrap_or(dir);
    (root.to_path_buf(), git_root.unwrap_or(root).to_path_buf())
}

fn text(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// A scratch directory, canonical, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "hookah-env-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dunce::canonicalize(dir).unwrap())
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn host(vars: &[(&str, &str)], windows: bool) -> Host {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        Host {
            var: Box::new(move |name| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())),
            windows,
        }
    }

    #[test]
    fn slop_config_layers_reset_profile_defaults_and_override_individual_fields() {
        use hookah_domain::slop::{SlopMode, SlopProfile, SlopThresholds};

        let d = Scratch::new();
        let built_in = resolve(&d.0, &host(&[], false));
        assert_eq!(
            built_in.slop.config,
            hookah_domain::slop::SlopConfig::default()
        );
        assert_eq!(built_in.slop.source, None);

        let user = d.write(
            "user.toml",
            r#"
[slop]
mode = "block"
profile = "strict"
[slop.thresholds]
max_params = 2
[slop.rules]
complexity = false
[[project]]
path = "{root}"
[project.slop.thresholds]
max_nesting = 7
[[project]]
path = "{root}"
[project.slop.rules]
duplication = true
"#,
        );
        d.write(
            PROJECT_FILE,
            "[slop]\nprofile = \"minimal\"\n[slop.thresholds]\nmax_cc = 15\nmax_nesting = 4\n",
        );
        d.write(
            LOCAL_FILE,
            "[slop]\nmode = \"off\"\n[slop.thresholds]\nmax_cc = 17\n",
        );
        let user = user.to_str().unwrap();
        let vars = [(CONFIG_VAR, user)];
        let resolved = resolve(&d.0, &host(&vars, cfg!(windows)));
        let slop = &resolved.slop.config;
        assert_eq!(slop.mode, SlopMode::Off);
        assert_eq!(slop.profile, SlopProfile::Minimal);
        assert_eq!(slop.thresholds.max_cc, 17);
        assert_eq!(slop.thresholds.max_nesting, 7);
        assert_eq!(
            slop.thresholds.max_params,
            SlopThresholds::default().max_params
        );
        assert!(slop.rules.complexity);
        assert!(slop.rules.duplication);
        assert!(!slop.rules.comments);
        assert!(resolved.slop.source.unwrap().contains("[[project]]"));

        let overridden = resolve(
            &d.0,
            &host(
                &[(CONFIG_VAR, user), (SLOP_MODE_VAR, "block")],
                cfg!(windows),
            ),
        );
        assert_eq!(overridden.slop.config.mode, SlopMode::Block);
        assert_eq!(overridden.slop.config.thresholds, slop.thresholds);
        assert_eq!(overridden.slop.source.as_deref(), Some(SLOP_MODE_VAR));
    }

    #[test]
    fn individual_slop_settings_keep_the_mode_and_report_their_source() {
        let d = Scratch::new();
        d.write(PROJECT_FILE, "[slop]\nmode = 'block'\n");
        let local = d.write(LOCAL_FILE, "[slop]\nprofile = 'strict'\n");
        let host = host(&[], false);

        let with_profile = resolve(&d.0, &host);
        assert_eq!(with_profile.slop.config.mode, SlopMode::Block);
        assert_eq!(with_profile.slop.config.profile, SlopProfile::Strict);

        d.write(LOCAL_FILE, "[slop.thresholds]\nmax_cc = 17\n");
        let with_threshold = resolve(&d.0, &host);
        assert_eq!(with_threshold.slop.config.thresholds.max_cc, 17);
        assert_eq!(with_threshold.slop.source, Some(text(&local)));

        d.write(LOCAL_FILE, "[slop.rules]\ncomments = false\n");
        let with_rule = resolve(&d.0, &host);
        assert!(!with_rule.slop.config.rules.comments);
        assert_eq!(with_rule.slop.source, Some(text(&local)));
    }

    #[test]
    fn invalid_slop_modes_and_profiles_keep_the_previous_values() {
        use hookah_domain::slop::{SlopMode, SlopProfile};

        let d = Scratch::new();
        d.write(
            PROJECT_FILE,
            "[slop]\nmode = \"off\"\nprofile = \"strict\"\n",
        );
        d.write(
            LOCAL_FILE,
            "[slop]\nmode = \"oops\"\nprofile = \"oops\"\n[slop.thresholds]\nmax_cc = 9\n",
        );
        let found = resolve(&d.0, &host(&[(SLOP_MODE_VAR, "unknown")], false));
        assert_eq!(found.slop.config.mode, SlopMode::Off);
        assert_eq!(found.slop.config.profile, SlopProfile::Strict);
        assert_eq!(found.slop.config.thresholds.max_cc, 9);
        assert_eq!(found.warnings.len(), 3);
        assert!(found.warnings[0].contains("slop.mode"));
        assert!(found.warnings[1].contains("slop.profile"));
        assert!(found.warnings[2].contains(SLOP_MODE_VAR));
    }

    fn value<'a>(env: &'a ProjectEnv, key: &str) -> Option<&'a str> {
        env.entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| e.value.as_str())
    }

    #[test]
    fn user_config_location_follows_the_platform() {
        let unix = |vars: &[(&str, &str)]| host(vars, false).user_config();
        // `Path::is_absolute` follows the OS running the tests, so the absolute paths here are
        // spelled for it: `/c` on Unix, `C:/c` on Windows.
        let a = |p: &str| {
            if cfg!(windows) {
                format!("C:{p}")
            } else {
                p.to_string()
            }
        };
        assert_eq!(
            unix(&[("HOOKAH_CONFIG", a("/c/h.toml").as_str()), ("HOME", "/h")]),
            Some(PathBuf::from(a("/c/h.toml")))
        );
        assert_eq!(
            unix(&[("XDG_CONFIG_HOME", a("/x").as_str()), ("HOME", "/h")]),
            Some(PathBuf::from(a("/x")).join("hookah").join("config.toml"))
        );
        assert_eq!(
            unix(&[("XDG_CONFIG_HOME", "rel"), ("HOME", "/h")]),
            Some(
                PathBuf::from("/h")
                    .join(".config")
                    .join("hookah")
                    .join("config.toml")
            )
        );
        assert_eq!(
            unix(&[("HOOKAH_CONFIG", "rel"), ("HOME", "/h")]),
            Some(
                PathBuf::from("/h")
                    .join(".config")
                    .join("hookah")
                    .join("config.toml")
            )
        );
        assert_eq!(unix(&[("HOME", "")]), None);
        assert_eq!(unix(&[]), None);
    }

    #[test]
    fn user_config_location_on_windows() {
        let win = |vars: &[(&str, &str)]| host(vars, true).user_config();
        // `is_absolute` is OS specific, so only assert what holds on the running OS.
        if cfg!(windows) {
            assert_eq!(
                win(&[("APPDATA", "C:\\A")]),
                Some(PathBuf::from("C:\\A\\hookah\\config.toml"))
            );
        }
        assert_eq!(
            win(&[("USERPROFILE", "U")]),
            Some(
                PathBuf::from("U")
                    .join("AppData")
                    .join("Roaming")
                    .join("hookah")
                    .join("config.toml")
            )
        );
        assert_eq!(win(&[("HOME", "/h")]), None, "HOME is not a Windows home");
    }

    #[test]
    fn no_config_means_no_env() {
        let t = Scratch::new();
        let env = resolve(&t.0, &host(&[], false));
        assert!(env.entries.is_empty() && env.files.is_empty() && env.warnings.is_empty());
        assert_eq!(env.root, t.0);
        assert_eq!(env.git_root, t.0);
    }

    #[test]
    fn layers_override_in_order() {
        let t = Scratch::new();
        t.write(
            PROJECT_FILE,
            "[env]\nA = \"shared\"\nB = \"shared\"\nC = \"shared\"\n",
        );
        t.write(LOCAL_FILE, "[env]\nB = \"local\"\nC = \"local\"\n");
        let user = t.write(
            "user.toml",
            &format!(
                "[[project]]\npath = {:?}\n[project.env]\nC = \"user\"\n[[project]]\npath = \"/elsewhere\"\n[project.env]\nA = \"nope\"\n",
                t.0.display().to_string()
            ),
        );
        let cfg = user.display().to_string();
        let env = resolve(&t.0, &host(&[("HOOKAH_CONFIG", &cfg)], false));
        assert_eq!(value(&env, "A"), Some("shared"));
        assert_eq!(value(&env, "B"), Some("local"));
        assert_eq!(value(&env, "C"), Some("user"));
        assert_eq!(env.files.len(), 3);
        let source = |k: &str| {
            env.entries
                .iter()
                .find(|e| e.key == k)
                .unwrap()
                .source
                .clone()
        };
        assert!(source("A").ends_with(PROJECT_FILE));
        assert!(source("B").ends_with(LOCAL_FILE));
        assert!(source("C").contains("[[project]]"));
        let keys: Vec<_> = env.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["A", "B", "C"]);
        assert_eq!(env.pairs()[0], ("A".to_string(), "shared".to_string()));
    }

    #[test]
    fn later_project_sections_win_and_globs_match() {
        let t = Scratch::new();
        let base = t.0.display().to_string().replace('\\', "/");
        let user = t.write(
            "user.toml",
            &format!(
                "[[project]]\npath = \"{base}/**\"\n[project.env]\nK = \"first\"\nONLY = \"x\"\n[[project]]\npath = \"{base}\"\n[project.env]\nK = \"second\"\n"
            ),
        );
        let cfg = user.display().to_string();
        let env = resolve(&t.0, &host(&[("HOOKAH_CONFIG", &cfg)], cfg!(windows)));
        assert_eq!(value(&env, "K"), Some("second"));
        assert_eq!(value(&env, "ONLY"), Some("x"));
    }

    #[test]
    fn values_are_expanded_with_the_root_home_and_environment() {
        let t = Scratch::new();
        t.write(
            LOCAL_FILE,
            "[env]\nS = \"-s {root}/ci/settings.xml\"\nH = \"~/jdk\"\nP = \"{root}/bin:${PATH}\"\nG = \"{git_root}\"\n",
        );
        let env = resolve(&t.0, &host(&[("HOME", "/home/u"), ("PATH", "/bin")], false));
        let root = t.0.display().to_string();
        assert_eq!(
            value(&env, "S"),
            Some(format!("-s {root}/ci/settings.xml").as_str())
        );
        assert_eq!(value(&env, "H"), Some("/home/u/jdk"));
        assert_eq!(value(&env, "P"), Some(format!("{root}/bin:/bin").as_str()));
        assert_eq!(value(&env, "G"), Some(root.as_str()));
    }

    #[test]
    fn the_root_is_found_upwards_and_stops_at_the_git_root() {
        let t = Scratch::new();
        fs::create_dir_all(t.0.join("repo/.git")).unwrap();
        fs::create_dir_all(t.0.join("repo/mod/src")).unwrap();
        t.write(PROJECT_FILE, "[env]\nOUTSIDE = \"1\"\n");
        t.write("repo/.hookah.toml", "[env]\nREPO = \"1\"\n");
        let deep = t.0.join("repo/mod/src");
        let env = resolve(&deep, &host(&[], false));
        assert_eq!(env.root, t.0.join("repo"));
        assert_eq!(env.git_root, t.0.join("repo"));
        assert_eq!(value(&env, "REPO"), Some("1"));
        assert_eq!(value(&env, "OUTSIDE"), None);

        t.write("repo/mod/.hookah.local.toml", "[env]\nMOD = \"1\"\n");
        let env = resolve(&deep, &host(&[], false));
        assert_eq!(env.root, t.0.join("repo/mod"));
        assert_eq!(env.git_root, t.0.join("repo"));
        assert_eq!(value(&env, "MOD"), Some("1"));
        assert_eq!(value(&env, "REPO"), None, "the nearest root wins");

        fs::remove_file(t.0.join("repo/mod/.hookah.local.toml")).unwrap();
        fs::remove_file(t.0.join("repo/.hookah.toml")).unwrap();
        let env = resolve(&deep, &host(&[], false));
        assert_eq!(env.root, t.0.join("repo"), "no file: the git root");
    }

    #[test]
    fn a_broken_file_is_skipped_with_a_warning() {
        let t = Scratch::new();
        t.write(PROJECT_FILE, "[env\n");
        t.write(LOCAL_FILE, "[env]\nOK = \"1\"\n");
        let env = resolve(&t.0, &host(&[], false));
        assert_eq!(value(&env, "OK"), Some("1"));
        assert_eq!(env.warnings.len(), 1);
        assert!(env.warnings[0].contains(PROJECT_FILE));
        assert!(env.warnings[0].ends_with("ignoring it"));
        assert_eq!(env.files.len(), 1);
    }

    #[test]
    fn models_follow_precedence_and_env_override() {
        let t = Scratch::new();
        let user = t.write(
            "user.toml",
            &format!(
                "models = [\"global-*\"]\n[[project]]\npath = {:?}\nmodels = [\"section-*\"]\n",
                t.0.display().to_string()
            ),
        );
        let cfg = user.display().to_string();

        // Only user global default (when no [[project]] matches).
        let other = Scratch::new();
        let resolved = resolve(&other.0, &host(&[("HOOKAH_CONFIG", &cfg)], false));
        assert_eq!(
            resolved.models.filter,
            ModelFilter::Only(vec!["global-*".into()])
        );
        assert_eq!(resolved.models.source.as_deref(), Some(cfg.as_str()));

        // .hookah.toml beats user global default.
        other.write(PROJECT_FILE, "models = [\"project-*\"]\n");
        let resolved = resolve(&other.0, &host(&[("HOOKAH_CONFIG", &cfg)], false));
        assert_eq!(
            resolved.models.filter,
            ModelFilter::Only(vec!["project-*".into()])
        );
        assert!(resolved.models.source.unwrap().ends_with(PROJECT_FILE));

        // .hookah.local.toml beats .hookah.toml (and "*" resets to All).
        other.write(LOCAL_FILE, "models = [\"*\"]\n");
        let resolved = resolve(&other.0, &host(&[("HOOKAH_CONFIG", &cfg)], false));
        assert_eq!(resolved.models.filter, ModelFilter::All);
        assert!(resolved.models.source.unwrap().ends_with(LOCAL_FILE));

        // Matching [[project]] section beats .hookah.local.toml.
        t.write(LOCAL_FILE, "models = [\"local-*\"]\n");
        let resolved = resolve(&t.0, &host(&[("HOOKAH_CONFIG", &cfg)], false));
        assert_eq!(
            resolved.models.filter,
            ModelFilter::Only(vec!["section-*".into()])
        );
        assert!(resolved.models.source.unwrap().contains("[[project]]"));

        // HOOKAH_MODELS beats every config file; blank HOOKAH_MODELS is ignored.
        let resolved = resolve(
            &t.0,
            &host(
                &[
                    ("HOOKAH_CONFIG", &cfg),
                    (MODELS_VAR, " claude-sonnet-* , gpt-5 "),
                ],
                false,
            ),
        );
        assert_eq!(
            resolved.models.filter,
            ModelFilter::Only(vec!["claude-sonnet-*".into(), "gpt-5".into()])
        );
        assert_eq!(resolved.models.source.as_deref(), Some(MODELS_VAR));

        let blank = resolve(
            &t.0,
            &host(&[("HOOKAH_CONFIG", &cfg), (MODELS_VAR, " , ")], false),
        );
        assert_eq!(
            blank.models.filter,
            ModelFilter::Only(vec!["section-*".into()])
        );
    }

    #[test]
    fn an_unreadable_file_is_a_warning_not_a_failure() {
        let t = Scratch::new();
        fs::create_dir_all(t.0.join(PROJECT_FILE)).unwrap();
        fs::create_dir_all(t.0.join(".git")).unwrap();
        let env = resolve(&t.0, &host(&[], false));
        assert_eq!(env.warnings.len(), 1, "{:?}", env.warnings);
        assert!(env.warnings[0].contains("cannot read"));
    }

    #[test]
    fn a_deep_unfiltered_tree_has_no_model_filter_while_deep_and_wide_filters_are_found() {
        run_bounded_in_subprocess(
            "config::env::tests::a_deep_unfiltered_tree_has_no_model_filter_while_deep_and_wide_filters_are_found",
            || {
                let t = Scratch::new();
                let deep = t.0.join("d/".repeat(66));
                fs::create_dir_all(&deep).unwrap();
                let h = host(&[], false);

                assert!(!has_model_filter_in_tree(&t.0, &h));

                // A real filter at depth 65+ is found rather than dropped at an arbitrary depth cap.
                fs::write(deep.join(PROJECT_FILE), "models = [\"gpt-5\"]\n").unwrap();
                assert!(has_model_filter_in_tree(&t.0, &h));
            },
        );
    }

    #[test]
    fn a_wide_tree_finds_a_filtered_project_past_2048_sibling_directories() {
        run_bounded_in_subprocess(
            "config::env::tests::a_wide_tree_finds_a_filtered_project_past_2048_sibling_directories",
            || {
                let t = Scratch::new();
                for i in 0..2_060 {
                    fs::create_dir(t.0.join(format!("d{i:04}"))).unwrap();
                }
                let h = host(&[], false);
                assert!(!has_model_filter_in_tree(&t.0, &h));

                t.write("z-filtered/.hookah.toml", "models = [\"gpt-5\"]\n");
                assert!(has_model_filter_in_tree(&t.0, &h));
            },
        );
    }

    #[test]
    fn explicit_user_project_rule_under_pruned_dir_name_is_detected() {
        let t = Scratch::new();
        let out_dir = t.0.join("out");
        fs::create_dir(&out_dir).unwrap();
        let pattern = out_dir.to_string_lossy().replace('\\', "/");
        let mixed = format!("{}\\out", t.0.to_string_lossy().replace('\\', "/"));

        for pat in [&pattern, &mixed] {
            let restriction = format!("[[project]]\npath = {pat:?}\nmodels = [\"gpt-5\"]\n");
            let config = t.write("user.toml", &restriction);
            let h = host(&[(CONFIG_VAR, &config.to_string_lossy())], cfg!(windows));

            assert!(has_model_filter_in_tree(&t.0, &h), "pattern {pat}");

            // A later section overriding the same directory back to `"*"` disables detection.
            fs::write(
                &config,
                format!("{restriction}[[project]]\npath = {pattern:?}\nmodels = [\"*\"]\n"),
            )
            .unwrap();
            assert!(!has_model_filter_in_tree(&t.0, &h), "override {pat}");
        }
    }

    #[test]
    fn git_workspace_detects_nested_project_under_explicit_pruned_prefix() {
        let t = Scratch::new();
        fs::create_dir(t.0.join(".git")).unwrap();
        let tool_dir = t.0.join("out").join("tool");
        fs::create_dir_all(&tool_dir).unwrap();

        let root_slash = t.0.to_string_lossy().replace('\\', "/");
        let out_slash = format!("{root_slash}/out");
        let out_mixed = format!("{root_slash}\\out");
        let tool_slash = format!("{root_slash}/out/tool");
        let glob_pattern = format!("{root_slash}/*/tool");

        // Without a nested root marker, `out/tool` resolves against the unrestricted Git root.
        let config = t.write(
            "user.toml",
            &format!("[[project]]\npath = {out_slash:?}\nmodels = [\"gemini-*\"]\n"),
        );
        let h = host(&[(CONFIG_VAR, &config.to_string_lossy())], cfg!(windows));
        assert!(!has_model_filter_in_tree(&t.0, &h));

        // Once `out/tool/.hookah.toml` marks a nested root, literal, mixed-separator, glob, and
        // `{git_root}` rules pointing into `out` are all detected.
        t.write("out/tool/.hookah.toml", "");
        for pat in [&out_slash, &out_mixed, &glob_pattern, "{git_root}/out"] {
            let restriction = format!("[[project]]\npath = {pat:?}\nmodels = [\"gemini-*\"]\n");
            fs::write(&config, &restriction).unwrap();
            assert!(has_model_filter_in_tree(&t.0, &h), "pattern {pat}");

            // A later `models = ["*"]` override for the nested project clears detection.
            fs::write(
                &config,
                format!("{restriction}[[project]]\npath = {tool_slash:?}\nmodels = [\"*\"]\n"),
            )
            .unwrap();
            assert!(!has_model_filter_in_tree(&t.0, &h), "override {pat}");
        }

        // A `{git_root}/tool` rule also reaches a nested Git checkout rooted inside `out/`.
        fs::create_dir(t.0.join("out").join(".git")).unwrap();
        let nested_rule = "[[project]]\npath = \"{git_root}/tool\"\nmodels = [\"gemini-*\"]\n";
        fs::write(&config, nested_rule).unwrap();
        assert!(has_model_filter_in_tree(&t.0, &h));
        fs::write(
            &config,
            format!("{nested_rule}[[project]]\npath = {tool_slash:?}\nmodels = [\"*\"]\n"),
        )
        .unwrap();
        assert!(!has_model_filter_in_tree(&t.0, &h));
    }

    #[test]
    fn nested_source_projects_under_common_build_or_output_names_are_detected() {
        // Plain source directories named `build`, `dist`, `out`, `vendor`, `bin`, `target`
        // (without `CACHEDIR.TAG`), or `venv` (without `pyvenv.cfg`) are never pruned by name.
        for dir in ["build", "dist", "out", "vendor", "bin", "target", "venv"] {
            let t = Scratch::new();
            t.write(
                &format!("{dir}/component/.hookah.toml"),
                "models = [\"gemini-*\"]\n",
            );
            assert!(
                has_model_filter_in_tree(&t.0, &host(&[], false)),
                "plain {dir}/component"
            );
        }

        // Verified cache directories (`CACHEDIR.TAG`) and Python virtualenvs (`pyvenv.cfg`) are
        // pruned unless they carry their own root marker (`.git` / `.hookah*.toml`) or a matching
        // `[[project]]` rule.
        let cached = Scratch::new();
        cached.write(
            "target/CACHEDIR.TAG",
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        );
        cached.write("target/dep/.hookah.toml", "models = [\"gemini-*\"]\n");
        assert!(!has_model_filter_in_tree(&cached.0, &host(&[], false)));

        // A `CACHEDIR.TAG` without the standard signature does not prune the directory.
        cached.write("target/CACHEDIR.TAG", "not a cache tag\n");
        assert!(has_model_filter_in_tree(&cached.0, &host(&[], false)));

        // Per https://bford.info/cachedir/, a symlinked `CACHEDIR.TAG` is not a valid cache tag.
        #[cfg(unix)]
        {
            let linked = Scratch::new();
            let real_tag = linked.write(
                "real-tag.txt",
                "Signature: 8a477f597d28d172789f06886806bc55\n",
            );
            linked.write("build/component/.hookah.toml", "models = [\"gemini-*\"]\n");
            std::os::unix::fs::symlink(&real_tag, linked.0.join("build/CACHEDIR.TAG")).unwrap();
            assert!(has_model_filter_in_tree(&linked.0, &host(&[], false)));
        }

        // Global model filter detection works without a workspace path.
        assert!(!has_global_model_filter(&host(&[], false)));
        assert!(!has_global_model_filter(&host(&[(MODELS_VAR, "*")], false)));
        assert!(has_global_model_filter(&host(
            &[(MODELS_VAR, "gemini-*")],
            false
        )));
        let user_cfg = cached.write("global-user.toml", "models = [\"gemini-*\"]\n");
        assert!(has_global_model_filter(&host(
            &[(CONFIG_VAR, &user_cfg.to_string_lossy())],
            false
        )));
        assert!(!has_global_model_filter(&host(
            &[(CONFIG_VAR, &user_cfg.to_string_lossy()), (MODELS_VAR, "*"),],
            false
        )));

        let venv = Scratch::new();
        venv.write(".venv/pyvenv.cfg", "home = /usr/bin\n");
        venv.write(".venv/lib/pkg/.hookah.toml", "models = [\"gemini-*\"]\n");
        assert!(!has_model_filter_in_tree(&venv.0, &host(&[], false)));

        // Direct and inherited filters under nested Git checkouts named `bin`, `build`, or
        // `target` (even when `CACHEDIR.TAG` is present) are detected.
        for nested in ["bin", "build", "target"] {
            let direct = Scratch::new();
            fs::create_dir_all(direct.0.join(nested).join(".git")).unwrap();
            if nested == "target" {
                direct.write(
                    "target/CACHEDIR.TAG",
                    "Signature: 8a477f597d28d172789f06886806bc55\n",
                );
            }
            direct.write(
                &format!("{nested}/tool/.hookah.toml"),
                "models = [\"gemini-*\"]\n",
            );
            assert!(
                has_model_filter_in_tree(&direct.0, &host(&[], false)),
                "direct {nested}"
            );

            let inherited = Scratch::new();
            inherited.write(PROJECT_FILE, "models = [\"*\"]\n");
            fs::create_dir_all(inherited.0.join(nested).join(".git")).unwrap();
            inherited.write(&format!("{nested}/tool/.hookah.toml"), "");
            let cfg = inherited.write("user.toml", "models = [\"gemini-*\"]\n");
            let h = host(&[(CONFIG_VAR, &cfg.to_string_lossy())], false);
            assert!(
                has_model_filter_in_tree(&inherited.0, &h),
                "inherited {nested}"
            );
        }
    }

    #[test]
    fn uppercase_marker_and_skipped_dir_match_filesystem_case_sensitivity() {
        let t = Scratch::new();
        fs::create_dir_all(t.0.join("build/.git")).unwrap();
        t.write("build/tool/.HOOKAH.TOML", "models = [\"gemini-*\"]\n");
        let h = host(&[], cfg!(windows));
        let resolved_restricted = !resolve(&t.0.join("build/tool"), &h).models.filter.is_all();
        assert_eq!(has_model_filter_in_tree(&t.0, &h), resolved_restricted);

        let mixed_dep = Scratch::new();
        mixed_dep.write("Node_Modules/.package-lock.json", "{}");
        mixed_dep.write("Node_Modules/dep/.hookah.toml", "models = [\"gemini-*\"]\n");
        let aliased_to_lower = same_path_entry(
            &mixed_dep.0.join("Node_Modules"),
            &mixed_dep.0.join("node_modules"),
        );
        assert_eq!(
            has_model_filter_in_tree(&mixed_dep.0, &h),
            !aliased_to_lower
        );
    }

    #[test]
    fn dynamic_git_root_rule_finds_deep_checkouts_without_unpruning_unrelated_dependencies() {
        let t = Scratch::new();
        fs::create_dir(t.0.join(".git")).unwrap();
        t.write("node_modules/.package-lock.json", "{}");
        fs::create_dir_all(t.0.join("node_modules/dep/.git")).unwrap();
        t.write("node_modules/dep/.hookah.toml", "models = [\"gemini-*\"]\n");
        let tools_rule = "[[project]]\npath = \"{git_root}/tools\"\nmodels = [\"gemini-*\"]\n";
        let cfg = t.write("user.toml", tools_rule);
        let h = host(&[(CONFIG_VAR, &cfg.to_string_lossy())], cfg!(windows));
        assert!(!has_model_filter_in_tree(&t.0, &h));

        // Possible descendant matches inside `node_modules` (dynamic globs, dynamic literals, or
        // static literals) must not let an unrelated dependency config trigger detection.
        let root_slash = t.0.to_string_lossy().replace('\\', "/");
        let static_nm_tools = format!("{root_slash}/node_modules/tools");
        for pat in [
            "{git_root}/**/tools",
            "{git_root}/node_modules/tools",
            static_nm_tools.as_str(),
        ] {
            fs::write(
                &cfg,
                format!("[[project]]\npath = {pat:?}\nmodels = [\"gemini-*\"]\n"),
            )
            .unwrap();
            assert!(!has_model_filter_in_tree(&t.0, &h), "unrelated {pat}");
        }
        fs::write(&cfg, tools_rule).unwrap();

        // A nested checkout deeper inside a verified cache directory (`target/CACHEDIR.TAG` with
        // `target/sdk/.git`) IS found when `{git_root}/tools` actually matches `target/sdk/tools`,
        // while a later `"*"` override clears it.
        t.write(
            "target/CACHEDIR.TAG",
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        );
        fs::create_dir_all(t.0.join("target/sdk/.git")).unwrap();
        t.write("target/sdk/tools/.hookah.toml", "");
        assert!(has_model_filter_in_tree(&t.0, &h));
        let sdk_tools =
            t.0.join("target/sdk/tools")
                .to_string_lossy()
                .replace('\\', "/");
        fs::write(
            &cfg,
            format!("{tools_rule}[[project]]\npath = {sdk_tools:?}\nmodels = [\"*\"]\n"),
        )
        .unwrap();
        assert!(!has_model_filter_in_tree(&t.0, &h));

        // A dynamic rule targeting a cache directory under a nested Git checkout still finds it
        // without unpruning unrelated `node_modules`.
        let t2 = Scratch::new();
        fs::create_dir(t2.0.join(".git")).unwrap();
        fs::create_dir_all(t2.0.join("build/.git")).unwrap();
        t2.write("build/node_modules/.package-lock.json", "{}");
        t2.write(
            "build/node_modules/dep/.hookah.toml",
            "models = [\"gemini-*\"]\n",
        );
        let cfg2 = t2.write(
            "user.toml",
            "[[project]]\npath = \"{git_root}/target\"\nmodels = [\"gemini-*\"]\n",
        );
        let h2 = host(&[(CONFIG_VAR, &cfg2.to_string_lossy())], cfg!(windows));
        assert!(!has_model_filter_in_tree(&t2.0, &h2));

        t2.write(
            "build/target/CACHEDIR.TAG",
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        );
        t2.write("build/target/tool/.hookah.toml", "");
        assert!(has_model_filter_in_tree(&t2.0, &h2));
    }

    #[test]
    fn tree_detection_requires_an_effective_user_project_restriction() {
        let t = Scratch::new();
        let child = t.0.join("child");
        let pattern = child.to_string_lossy().replace('\\', "/");
        let restriction = format!("[[project]]\npath = {pattern:?}\nmodels = []\n");
        let config = t.write("user.toml", &restriction);
        let h = host(&[(CONFIG_VAR, &config.to_string_lossy())], cfg!(windows));

        assert!(!has_model_filter_in_tree(&t.0, &h));
        fs::create_dir(&child).unwrap();
        assert!(has_model_filter_in_tree(&t.0, &h));
        fs::write(
            &config,
            format!("{restriction}[[project]]\npath = {pattern:?}\nmodels = [\"*\"]\n"),
        )
        .unwrap();
        assert!(!has_model_filter_in_tree(&t.0, &h));
    }

    #[test]
    fn tree_filter_detection_handles_nested_git_roots_and_git_root_placeholders() {
        let t = Scratch::new();
        fs::create_dir_all(t.0.join(".git")).unwrap();
        fs::create_dir_all(t.0.join("frontend")).unwrap();
        fs::create_dir_all(t.0.join("backend")).unwrap();

        // A [[project]] with `{git_root}/backend` applies once backend has its own config root.
        let cfg_placeholder = t.write(
            "user-placeholder.toml",
            "[[project]]\npath = \"{git_root}/backend\"\nmodels = [\"claude-sonnet-*\"]\n",
        );
        let h = host(
            &[("HOOKAH_CONFIG", &cfg_placeholder.to_string_lossy())],
            false,
        );
        assert!(!has_model_filter_in_tree(&t.0.join("frontend"), &h));
        assert!(!has_model_filter_in_tree(&t.0.join("backend"), &h));
        let backend_config = t.write("backend/.hookah.toml", "");
        assert!(has_model_filter_in_tree(&t.0.join("backend"), &h));
        fs::remove_file(backend_config).unwrap();

        // Unrestricted root (`models = ["*"]`) with a nested git checkout 4 levels down that
        // inherits the user's top-level `models` filter MUST be detected.
        t.write(PROJECT_FILE, "models = [\"*\"]\n");
        let nested_git = t.0.join("a/b/c/d");
        fs::create_dir_all(nested_git.join(".git")).unwrap();
        let cfg_global = t.write("user-global.toml", "models = [\"gemini-*\"]\n");
        let h_global = host(&[("HOOKAH_CONFIG", &cfg_global.to_string_lossy())], false);
        assert!(has_model_filter_in_tree(&t.0, &h_global));
    }

    #[test]
    fn multi_root_scan_distinguishes_timeout_and_interleaves_secondary_roots() {
        run_bounded_in_subprocess(
            "config::env::tests::multi_root_scan_distinguishes_timeout_and_interleaves_secondary_roots",
            || {
                let wide = Scratch::new();
                for i in 0..300 {
                    fs::create_dir(wide.0.join(format!("d{i:03}"))).unwrap();
                }
                let filtered = Scratch::new();
                filtered.write("nested/.hookah.toml", "models = [\"gemini-*\"]\n");
                let h = host(&[], false);

                // An already-expired deadline reports `TimedOut` rather than `None`.
                assert_eq!(
                    has_model_filter_in_trees_until(
                        std::slice::from_ref(&wide.0),
                        &h,
                        Some(Instant::now()),
                    ),
                    TreeFilterScan::TimedOut
                );
                // Without a deadline, the completed unrestricted scan returns `None`.
                assert_eq!(
                    has_model_filter_in_trees_until(std::slice::from_ref(&wide.0), &h, None),
                    TreeFilterScan::None
                );
                // Round-robin BFS finds the nested filter in the second root promptly despite a wide
                // unrestricted first root.
                assert_eq!(
                    has_model_filter_in_trees_until(
                        &[wide.0.clone(), filtered.0.clone()],
                        &h,
                        None,
                    ),
                    TreeFilterScan::Found
                );
            },
        );
    }

    #[test]
    fn regression_directory_named_like_config_file_does_not_hide_descendants() {
        for dir_name in [PROJECT_FILE, LOCAL_FILE] {
            // Arrange
            let t = Scratch::new();
            let component = t.0.join("sub").join(dir_name).join("component");
            t.write(
                &format!("sub/{dir_name}/component/{PROJECT_FILE}"),
                "models = [\"gpt-5\"]\n",
            );
            let h = host(&[], false);

            // Act
            let direct = resolve(&component, &h);
            let scan = has_model_filter_in_trees_until(std::slice::from_ref(&t.0), &h, None);

            // Assert
            assert!(
                !direct.models.filter.is_all(),
                "direct resolve for {dir_name}"
            );
            assert_eq!(scan, TreeFilterScan::Found, "tree scan for {dir_name}");
        }
    }

    #[test]
    fn regression_warmup_does_not_start_item_after_deadline_and_return_late_positive() {
        // Arrange
        let t = Scratch::new();
        t.write("a/.hookah.toml", "[env]\nTRIGGER = \"${EXPIRE_NOW}\"\n");
        t.write("a/b/.hookah.toml", "models = [\"gpt-5\"]\n");
        let base = Instant::now();
        let deadline = base + std::time::Duration::from_secs(10);
        let after = base + std::time::Duration::from_secs(20);
        let expired = std::sync::Arc::new(AtomicBool::new(false));
        let trigger = std::sync::Arc::clone(&expired);
        let h = Host {
            var: Box::new(move |name| {
                if name == "EXPIRE_NOW" {
                    trigger.store(true, Ordering::SeqCst);
                }
                None
            }),
            windows: false,
        };

        // Act
        let scan = has_model_filter_in_trees_with(
            std::slice::from_ref(&t.0),
            &h,
            Some(deadline),
            || panic!("worker_count must not run during warmup"),
            || {
                if expired.load(Ordering::SeqCst) {
                    after
                } else {
                    base
                }
            },
        );

        // Assert
        assert_eq!(scan, TreeFilterScan::TimedOut);
    }

    #[test]
    fn regression_warmup_transition_distinguishes_exhausted_from_pending_work_at_deadline() {
        let base = Instant::now();
        let deadline = base + std::time::Duration::from_secs(10);
        let after = base + std::time::Duration::from_secs(20);
        let make_trigger_host = |flag: &std::sync::Arc<AtomicBool>, cfg: Option<&Path>| {
            let flag = std::sync::Arc::clone(flag);
            let cfg = cfg.map(|p| p.to_string_lossy().into_owned());
            Host {
                var: Box::new(move |name| {
                    if name == "EXPIRE_NOW" {
                        flag.store(true, Ordering::SeqCst);
                        return None;
                    }
                    if name == CONFIG_VAR {
                        return cfg.clone();
                    }
                    None
                }),
                windows: false,
            }
        };

        // Case 1: exactly 64 directories (root + 63 nested), leaf triggers expiration -> None.
        let exact = Scratch::new();
        let mut leaf = exact.0.clone();
        for i in 0..63 {
            leaf = leaf.join(format!("d{i}"));
        }
        fs::create_dir_all(&leaf).unwrap();
        fs::write(
            leaf.join(PROJECT_FILE),
            "[env]\nTRIGGER = \"${EXPIRE_NOW}\"\n",
        )
        .unwrap();
        let expired = std::sync::Arc::new(AtomicBool::new(false));
        let h_exact = make_trigger_host(&expired, None);
        let scan_exact = has_model_filter_in_trees_with(
            std::slice::from_ref(&exact.0),
            &h_exact,
            Some(deadline),
            || panic!("worker_count must not run when warmup exhausts queue"),
            || {
                if expired.load(Ordering::SeqCst) {
                    after
                } else {
                    base
                }
            },
        );
        assert_eq!(scan_exact, TreeFilterScan::None);

        // Case 2: 65 directories (64th triggers expiration, 65th pending normal) -> TimedOut.
        fs::create_dir_all(leaf.join("pending")).unwrap();
        expired.store(false, Ordering::SeqCst);
        let scan_pending_normal = has_model_filter_in_trees_with(
            std::slice::from_ref(&exact.0),
            &h_exact,
            Some(deadline),
            || panic!("worker_count must not run after warmup deadline"),
            || {
                if expired.load(Ordering::SeqCst) {
                    after
                } else {
                    base
                }
            },
        );
        assert_eq!(scan_pending_normal, TreeFilterScan::TimedOut);

        // Case 3: 64 visited dirs with only a deferred child remaining at deadline -> TimedOut.
        let deferred_case = Scratch::new();
        fs::create_dir(deferred_case.0.join(".git")).unwrap();
        let cfg = deferred_case.write(
            "user.toml",
            "[[project]]\npath = \"{git_root}/**/component\"\nmodels = [\"gpt-5\"]\n",
        );
        let mut parent = deferred_case.0.clone();
        for i in 0..61 {
            parent = parent.join(format!("d{i}"));
        }
        let cache = parent.join("a_cache");
        fs::create_dir_all(cache.join("component")).unwrap();
        fs::write(
            cache.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        let trigger_sibling = parent.join("z_leaf");
        fs::create_dir_all(&trigger_sibling).unwrap();
        fs::write(
            trigger_sibling.join(PROJECT_FILE),
            "[env]\nTRIGGER = \"${EXPIRE_NOW}\"\n",
        )
        .unwrap();
        let expired_def = std::sync::Arc::new(AtomicBool::new(false));
        let h_def = make_trigger_host(&expired_def, Some(&cfg));
        let scan_pending_deferred = has_model_filter_in_trees_with(
            std::slice::from_ref(&deferred_case.0),
            &h_def,
            Some(deadline),
            || panic!("worker_count must not run after warmup deadline"),
            || {
                if expired_def.load(Ordering::SeqCst) {
                    after
                } else {
                    base
                }
            },
        );
        assert_eq!(scan_pending_deferred, TreeFilterScan::TimedOut);
    }

    #[test]
    fn scan_level_env_override_and_cwd_less_global_filter_detection() {
        // Arrange
        let unrestricted = Scratch::new();
        let restricted = Scratch::new();
        restricted.write("nested/.hookah.toml", "models = [\"gpt-5\"]\n");
        let empty_section_cfg = unrestricted.write(
            "user-empty-list.toml",
            "[[project]]\npath = \"/some/project\"\nmodels = []\n",
        );
        let star_section_cfg = unrestricted.write(
            "user-star-list.toml",
            "[[project]]\npath = \"/some/project\"\nmodels = [\"*\"]\n",
        );

        // Act & Assert: blank HOOKAH_MODELS is ignored; "*" masks nested restriction.
        assert_eq!(
            has_model_filter_in_trees_until(
                std::slice::from_ref(&unrestricted.0),
                &host(&[(MODELS_VAR, " ,, ")], false),
                None,
            ),
            TreeFilterScan::None
        );
        assert_eq!(
            has_model_filter_in_trees_until(
                std::slice::from_ref(&restricted.0),
                &host(&[(MODELS_VAR, "*")], false),
                None,
            ),
            TreeFilterScan::None
        );
        assert_eq!(
            has_model_filter_in_trees_until(
                std::slice::from_ref(&unrestricted.0),
                &host(&[(MODELS_VAR, "gpt-5")], false),
                None,
            ),
            TreeFilterScan::Found
        );

        // Act & Assert: cwd-less global detection with section-only user config.
        assert!(has_global_model_filter(&host(
            &[(CONFIG_VAR, &empty_section_cfg.to_string_lossy())],
            false,
        )));
        assert!(!has_global_model_filter(&host(
            &[(CONFIG_VAR, &star_section_cfg.to_string_lossy())],
            false,
        )));
    }

    #[test]
    fn project_priority_inside_generated_subtree_with_independent_git_root() {
        // Arrange
        let t = Scratch::new();
        fs::create_dir(t.0.join(".git")).unwrap();
        let tools = t.0.join("tools");
        t.write("tools/.hookah.toml", "");
        t.write(
            "tools/cache/CACHEDIR.TAG",
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        );
        let checkout = t.0.join("tools/cache/checkout");
        fs::create_dir_all(checkout.join(".git")).unwrap();
        let tools_slash = tools.to_string_lossy().replace('\\', "/");
        let cfg = t.write(
            "user.toml",
            &format!(
                "[[project]]\npath = {tools_slash:?}\nmodels = [\"gpt-5\"]\n\
                 [[project]]\npath = \"{{git_root}}/tools\"\nmodels = [\"*\"]\n"
            ),
        );
        let h = host(&[(CONFIG_VAR, &cfg.to_string_lossy())], cfg!(windows));

        // Act
        let tools_env = resolve(&tools, &h);
        let checkout_env = resolve(&checkout, &h);
        let dynamic_scan = has_model_filter_in_trees_until(std::slice::from_ref(&tools), &h, None);

        // Assert
        assert!(tools_env.models.filter.is_all());
        assert!(!checkout_env.models.filter.is_all());
        assert_eq!(dynamic_scan, TreeFilterScan::Found);

        // Control: when the second rule is also static `tools_slash`, the whole subtree is All.
        fs::write(
            &cfg,
            format!(
                "[[project]]\npath = {tools_slash:?}\nmodels = [\"gpt-5\"]\n\
                 [[project]]\npath = {tools_slash:?}\nmodels = [\"*\"]\n"
            ),
        )
        .unwrap();
        assert_eq!(
            has_model_filter_in_trees_until(std::slice::from_ref(&tools), &h, None),
            TreeFilterScan::None
        );
    }

    #[test]
    fn deferred_nested_config_found_in_warmup_and_two_worker_parallel_phase() {
        run_bounded_in_subprocess(
            "config::env::tests::deferred_nested_config_found_in_warmup_and_two_worker_parallel_phase",
            || {
                // Arrange: shallow deferred case (warmup).
                let shallow = Scratch::new();
                fs::create_dir(shallow.0.join(".git")).unwrap();
                shallow.write(
                    "cache/CACHEDIR.TAG",
                    "Signature: 8a477f597d28d172789f06886806bc55\n",
                );
                shallow.write("cache/component/.hookah.toml", "");
                let rule =
                    "[[project]]\npath = \"{git_root}/**/component\"\nmodels = [\"gpt-5\"]\n";
                let cfg_shallow = shallow.write("user.toml", rule);
                let h_shallow = host(
                    &[(CONFIG_VAR, &cfg_shallow.to_string_lossy())],
                    cfg!(windows),
                );

                // Act & Assert: shallow deferred discovery.
                let resolved_shallow = resolve(&shallow.0.join("cache/component"), &h_shallow);
                assert!(!resolved_shallow.models.filter.is_all());
                assert!(
                    resolved_shallow
                        .models
                        .source
                        .as_deref()
                        .is_some_and(|s| s.contains("[[project]]"))
                );
                assert_eq!(
                    has_model_filter_in_trees_with(
                        std::slice::from_ref(&shallow.0),
                        &h_shallow,
                        None,
                        || panic!("worker_count must not run during shallow warmup"),
                        Instant::now,
                    ),
                    TreeFilterScan::Found
                );

                // Arrange: deep deferred case beyond 64-dir warmup with 2 workers.
                let deep = Scratch::new();
                fs::create_dir(deep.0.join(".git")).unwrap();
                let mut chain = deep.0.clone();
                for i in 0..64 {
                    chain = chain.join(format!("d{i}"));
                }
                let cache = chain.join("cache");
                let component = cache.join("component");
                fs::create_dir_all(&component).unwrap();
                fs::write(
                    cache.join("CACHEDIR.TAG"),
                    "Signature: 8a477f597d28d172789f06886806bc55\n",
                )
                .unwrap();
                fs::write(component.join(PROJECT_FILE), "").unwrap();
                let cfg_deep = deep.write("user.toml", rule);
                let h_deep = host(&[(CONFIG_VAR, &cfg_deep.to_string_lossy())], cfg!(windows));

                // Act & Assert: two workers drain deferred queue and find restriction; "*" override clears.
                assert_eq!(
                    has_model_filter_in_trees_with(
                        std::slice::from_ref(&deep.0),
                        &h_deep,
                        None,
                        || 2,
                        Instant::now,
                    ),
                    TreeFilterScan::Found
                );
                let component_slash = component.to_string_lossy().replace('\\', "/");
                fs::write(
                    &cfg_deep,
                    format!("{rule}[[project]]\npath = {component_slash:?}\nmodels = [\"*\"]\n"),
                )
                .unwrap();
                assert_eq!(
                    has_model_filter_in_trees_with(
                        std::slice::from_ref(&deep.0),
                        &h_deep,
                        None,
                        || 2,
                        Instant::now,
                    ),
                    TreeFilterScan::None
                );
            },
        );
    }

    #[test]
    fn empty_first_root_does_not_starve_restricted_second_root_and_deadline_bounds_empty_root() {
        // Arrange
        let empty = Scratch::new();
        let restricted = Scratch::new();
        restricted.write("nested/.hookah.toml", "models = [\"gpt-5\"]\n");
        let h = host(&[], false);
        let base = Instant::now();
        let future = base + std::time::Duration::from_secs(60);

        // Act & Assert: empty root honors expired vs future deadline without invoking worker_count.
        assert_eq!(
            has_model_filter_in_trees_with(
                std::slice::from_ref(&empty.0),
                &h,
                Some(base),
                || panic!("worker_count must not run on expired preflight"),
                || base,
            ),
            TreeFilterScan::TimedOut
        );
        assert_eq!(
            has_model_filter_in_trees_with(
                std::slice::from_ref(&empty.0),
                &h,
                Some(future),
                || panic!("worker_count must not run on fast path"),
                || base,
            ),
            TreeFilterScan::None
        );

        // Act & Assert: empty first root advances round-robin to restricted second root.
        assert_eq!(
            has_model_filter_in_trees_until(&[empty.0.clone(), restricted.0.clone()], &h, None),
            TreeFilterScan::Found
        );
    }

    #[test]
    fn serial_and_parallel_phases_advance_roots_and_enforce_deadlines() {
        run_bounded_in_subprocess(
            "config::env::tests::serial_and_parallel_phases_advance_roots_and_enforce_deadlines",
            || {
                // Arrange: empty root + 65-deep chain with restricted leaf.
                let empty = Scratch::new();
                let chain_root = Scratch::new();
                let mut dir = chain_root.0.clone();
                for i in 0..65 {
                    dir = dir.join(format!("d{i}"));
                }
                fs::create_dir_all(&dir).unwrap();
                let h = host(&[], false);
                let base = Instant::now();
                let future = base + std::time::Duration::from_secs(60);

                // Act & Assert: unrestricted 65-deep chain drains cleanly with 2 workers.
                assert_eq!(
                    has_model_filter_in_trees_with(
                        std::slice::from_ref(&chain_root.0),
                        &h,
                        Some(future),
                        || 2,
                        || base,
                    ),
                    TreeFilterScan::None
                );

                // Add restriction at depth 65.
                fs::write(dir.join(PROJECT_FILE), "models = [\"gpt-5\"]\n").unwrap();

                let caller = std::thread::current().id();
                let used_worker_thread = AtomicBool::new(false);
                let now = || {
                    if std::thread::current().id() != caller {
                        used_worker_thread.store(true, Ordering::SeqCst);
                    }
                    base
                };

                // One worker keeps scanning on the caller and advances across roots.
                assert_eq!(
                    has_model_filter_in_trees_with(
                        &[empty.0.clone(), chain_root.0.clone()],
                        &h,
                        Some(future),
                        || 1,
                        now,
                    ),
                    TreeFilterScan::Found
                );
                assert!(!used_worker_thread.load(Ordering::SeqCst));

                // Two workers use the parallel phase to find the deep restriction.
                assert_eq!(
                    has_model_filter_in_trees_with(
                        std::slice::from_ref(&chain_root.0),
                        &h,
                        Some(future),
                        || 2,
                        now,
                    ),
                    TreeFilterScan::Found
                );
                assert!(used_worker_thread.load(Ordering::SeqCst));

                // Serial phase must not start item 66 after deadline expires during item 65.
                let serial_deadline_root = Scratch::new();
                let mut d = serial_deadline_root.0.clone();
                for i in 0..65 {
                    d = d.join(format!("s{i}"));
                }
                let next_leaf = d.join("s65");
                fs::create_dir_all(&next_leaf).unwrap();
                fs::write(d.join(PROJECT_FILE), "[env]\nTRIGGER = \"${EXPIRE_NOW}\"\n").unwrap();
                fs::write(next_leaf.join(PROJECT_FILE), "models = [\"gpt-5\"]\n").unwrap();
                let expired = std::sync::Arc::new(AtomicBool::new(false));
                let trigger = std::sync::Arc::clone(&expired);
                let h_trigger = Host {
                    var: Box::new(move |name| {
                        if name == "EXPIRE_NOW" {
                            trigger.store(true, Ordering::SeqCst);
                        }
                        None
                    }),
                    windows: false,
                };
                let after = base + std::time::Duration::from_secs(120);
                assert_eq!(
                    has_model_filter_in_trees_with(
                        std::slice::from_ref(&serial_deadline_root.0),
                        &h_trigger,
                        Some(future),
                        || 1,
                        || {
                            if expired.load(Ordering::SeqCst) {
                                after
                            } else {
                                base
                            }
                        },
                    ),
                    TreeFilterScan::TimedOut
                );
            },
        );
    }

    #[test]
    fn cachedir_tag_validation_and_depth_zero_cache_root() {
        // Arrange: wrong signature of full length does not prune.
        let bad_tag = Scratch::new();
        bad_tag.write(
            "cache/CACHEDIR.TAG",
            "Signature: 00000000000000000000000000000000_extra\n",
        );
        bad_tag.write("cache/component/.hookah.toml", "models = [\"gpt-5\"]\n");

        // Arrange: valid CACHEDIR.TAG at explicit scan root (depth 0) does not prune children.
        let root_cache = Scratch::new();
        root_cache.write(
            "CACHEDIR.TAG",
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        );
        root_cache.write("component/.hookah.toml", "models = [\"gpt-5\"]\n");
        let h = host(&[], false);

        // Act & Assert
        assert!(has_model_filter_in_tree(&bad_tag.0, &h));
        assert!(has_model_filter_in_tree(&root_cache.0, &h));
    }

    #[test]
    fn generated_and_vcs_marker_type_and_identity_table() {
        let h = host(&[], false);

        // pyvenv.cfg: directory decoy leaves filter visible; regular file prunes.
        let pyvenv_dir = Scratch::new();
        fs::create_dir_all(pyvenv_dir.0.join("env/pyvenv.cfg")).unwrap();
        pyvenv_dir.write("env/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(has_model_filter_in_tree(&pyvenv_dir.0, &h));

        // node_modules: README file decoy and src/ dir decoy leave filter visible; real markers prune.
        let nm_file_decoy = Scratch::new();
        nm_file_decoy.write("node_modules/README", "hello\n");
        nm_file_decoy.write("node_modules/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(has_model_filter_in_tree(&nm_file_decoy.0, &h));
        assert!(has_model_filter_in_tree(&nm_file_decoy.0, &host(&[], true)));

        let nm_dir_decoy = Scratch::new();
        fs::create_dir_all(nm_dir_decoy.0.join("node_modules/src")).unwrap();
        nm_dir_decoy.write("node_modules/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(has_model_filter_in_tree(&nm_dir_decoy.0, &h));

        let nm_bin_control = Scratch::new();
        fs::create_dir_all(nm_bin_control.0.join("node_modules/.bin")).unwrap();
        nm_bin_control.write("node_modules/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(!has_model_filter_in_tree(&nm_bin_control.0, &h));

        // .hg: ordinary file, unrelated dir, and regular file named `store` do not prune.
        let hg_file_decoy = Scratch::new();
        hg_file_decoy.write(".hg/notes.txt", "x\n");
        hg_file_decoy.write(".hg/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(has_model_filter_in_tree(&hg_file_decoy.0, &h));

        let hg_dir_decoy = Scratch::new();
        fs::create_dir_all(hg_dir_decoy.0.join(".hg/other")).unwrap();
        hg_dir_decoy.write(".hg/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(has_model_filter_in_tree(&hg_dir_decoy.0, &h));

        let hg_store_file_decoy = Scratch::new();
        hg_store_file_decoy.write(".hg/store", "not a dir\n");
        hg_store_file_decoy.write(".hg/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(has_model_filter_in_tree(&hg_store_file_decoy.0, &h));

        let hg_requires_control = Scratch::new();
        hg_requires_control.write(".hg/requires", "dotencode\n");
        hg_requires_control.write(".hg/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(!has_model_filter_in_tree(&hg_requires_control.0, &h));

        let hg_store_dir_control = Scratch::new();
        fs::create_dir_all(hg_store_dir_control.0.join(".hg/store")).unwrap();
        hg_store_dir_control.write(".hg/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(!has_model_filter_in_tree(&hg_store_dir_control.0, &h));

        // .svn: ordinary file does not prune; wc.db prunes.
        let svn_file_decoy = Scratch::new();
        svn_file_decoy.write(".svn/notes.txt", "x\n");
        svn_file_decoy.write(".svn/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(has_model_filter_in_tree(&svn_file_decoy.0, &h));

        let svn_control = Scratch::new();
        svn_control.write(".svn/wc.db", "");
        svn_control.write(".svn/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
        assert!(!has_model_filter_in_tree(&svn_control.0, &h));
    }

    #[test]
    fn case_variant_markers_and_path_identity() {
        // Arrange: direct path identity check independent of filesystem casing.
        let id = Scratch::new();
        let file_a = id.write("alpha.txt", "a");
        assert!(same_path_entry(&file_a, &file_a));
        assert!(!same_path_entry(&file_a, &id.0.join("missing.txt")));
        #[cfg(unix)]
        {
            let file_b = id.write("beta.txt", "b");
            assert!(!same_path_entry(&file_a, &file_b));
        }

        // Probe whether temp volume is case-sensitive.
        let probe = Scratch::new();
        let lower_probe = probe.write("case_probe", "1");
        let case_sensitive = !same_path_entry(&lower_probe, &probe.0.join("CASE_PROBE"));

        let nm_upper_marker = Scratch::new();
        nm_upper_marker.write("node_modules/.PACKAGE-LOCK.JSON", "{}");
        nm_upper_marker.write("node_modules/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");

        let nm_upper_bin = Scratch::new();
        fs::create_dir_all(nm_upper_bin.0.join("node_modules/.BIN")).unwrap();
        nm_upper_bin.write("node_modules/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");

        let hg_upper_marker = Scratch::new();
        hg_upper_marker.write(".hg/REQUIRES", "dotencode\n");
        hg_upper_marker.write(".hg/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");

        let svn_upper_marker = Scratch::new();
        svn_upper_marker.write(".svn/WC.DB", "");
        svn_upper_marker.write(".svn/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");

        let upper_nm_dir = Scratch::new();
        upper_nm_dir.write("Node_Modules/.package-lock.json", "{}");
        upper_nm_dir.write("Node_Modules/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");

        let unix_host = host(&[], false);
        let win_host = host(&[], true);

        // Windows matching always treats ASCII case variants as canonical markers.
        assert!(!has_model_filter_in_tree(&nm_upper_marker.0, &win_host));
        assert!(!has_model_filter_in_tree(&nm_upper_bin.0, &win_host));
        assert!(!has_model_filter_in_tree(&hg_upper_marker.0, &win_host));
        assert!(!has_model_filter_in_tree(&svn_upper_marker.0, &win_host));
        assert!(!has_model_filter_in_tree(&upper_nm_dir.0, &win_host));

        // Non-Windows matching depends on whether the volume actually aliases the names.
        assert_eq!(
            has_model_filter_in_tree(&nm_upper_marker.0, &unix_host),
            case_sensitive
        );
        assert_eq!(
            has_model_filter_in_tree(&nm_upper_bin.0, &unix_host),
            case_sensitive
        );
        assert_eq!(
            has_model_filter_in_tree(&hg_upper_marker.0, &unix_host),
            case_sensitive
        );
        assert_eq!(
            has_model_filter_in_tree(&svn_upper_marker.0, &unix_host),
            case_sensitive
        );
        assert_eq!(
            has_model_filter_in_tree(&upper_nm_dir.0, &unix_host),
            case_sensitive
        );

        if case_sensitive {
            // Distinct uppercase `.GIT/` is not a Git marker on a case-sensitive volume.
            let upper_git = Scratch::new();
            upper_git.write(".GIT/pkg/.hookah.toml", "models = [\"gpt-5\"]\n");
            assert!(has_model_filter_in_tree(&upper_git.0, &unix_host));

            // Lowercase config with All next to distinct uppercase directory does not hide children.
            for (lower_name, upper_name) in [
                (PROJECT_FILE, ".HOOKAH.TOML"),
                (LOCAL_FILE, ".HOOKAH.LOCAL.TOML"),
            ] {
                let both = Scratch::new();
                both.write(lower_name, "models = [\"*\"]\n");
                both.write(
                    &format!("{upper_name}/child/.hookah.toml"),
                    "models = [\"gpt-5\"]\n",
                );
                assert!(
                    has_model_filter_in_tree(&both.0, &unix_host),
                    "{lower_name} + {upper_name}"
                );
            }
        } else {
            // A case alias to a directory is not a config file; keep walking its children.
            for marker in [".HOOKAH.TOML", ".HOOKAH.LOCAL.TOML"] {
                let alias = Scratch::new();
                alias.write(
                    &format!("sub/{marker}/child/.hookah.toml"),
                    "models = [\"gpt-5\"]\n",
                );
                assert!(has_model_filter_in_tree(&alias.0, &unix_host), "{marker}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_config_and_git_markers_and_non_utf8_dir_frontier() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::os::unix::fs::symlink;

        // Dangling symlinks named `.hookah.toml`, `.hookah.local.toml`, or `.git` do not mark a
        // root, so an unmarked static rule for a child still matches.
        for marker in [PROJECT_FILE, LOCAL_FILE, ".git"] {
            let t = Scratch::new();
            let child = t.0.join("sub/child");
            fs::create_dir_all(&child).unwrap();
            symlink(t.0.join("missing-target"), t.0.join("sub").join(marker)).unwrap();
            let child_slash = child.to_string_lossy().replace('\\', "/");
            let cfg = t.write(
                "user.toml",
                &format!("[[project]]\npath = {child_slash:?}\nmodels = [\"gpt-5\"]\n"),
            );
            let h = host(&[(CONFIG_VAR, &cfg.to_string_lossy())], false);
            assert!(
                has_model_filter_in_tree(&t.0, &h),
                "dangling {marker} must not block unmarked child"
            );
        }

        // Live symlink to a config file marks a root and is discovered.
        let live_cfg = Scratch::new();
        let target_cfg = live_cfg.write("shared.toml", "models = [\"gpt-5\"]\n");
        fs::create_dir_all(live_cfg.0.join("sub")).unwrap();
        symlink(&target_cfg, live_cfg.0.join("sub").join(PROJECT_FILE)).unwrap();
        assert!(has_model_filter_in_tree(&live_cfg.0, &host(&[], false)));

        let check_live_git_marker = |marker: &str| {
            let live_git = Scratch::new();
            live_git.write(PROJECT_FILE, "models = [\"*\"]\n");
            let git_target = live_git.0.join("real-git-dir");
            fs::create_dir_all(&git_target).unwrap();
            fs::create_dir_all(live_git.0.join("sub")).unwrap();
            symlink(&git_target, live_git.0.join("sub").join(marker)).unwrap();
            let cfg_global = live_git.write("user.toml", "models = [\"gpt-5\"]\n");
            let h_global = host(&[(CONFIG_VAR, &cfg_global.to_string_lossy())], false);
            assert!(has_model_filter_in_tree(&live_git.0, &h_global), "{marker}");
        };
        check_live_git_marker(".git");

        // Case-insensitive volume: dangling `.GIT` does not mark a root; live `.GIT` symlink does.
        let probe = Scratch::new();
        let lp = probe.write("case_probe", "1");
        if same_path_entry(&lp, &probe.0.join("CASE_PROBE")) {
            let dangling_upper_git = Scratch::new();
            let child = dangling_upper_git.0.join("sub/child");
            fs::create_dir_all(&child).unwrap();
            symlink(
                dangling_upper_git.0.join("missing"),
                dangling_upper_git.0.join("sub/.GIT"),
            )
            .unwrap();
            let child_slash = child.to_string_lossy().replace('\\', "/");
            let cfg = dangling_upper_git.write(
                "user.toml",
                &format!("[[project]]\npath = {child_slash:?}\nmodels = [\"gpt-5\"]\n"),
            );
            let h = host(&[(CONFIG_VAR, &cfg.to_string_lossy())], false);
            assert!(has_model_filter_in_tree(&dangling_upper_git.0, &h));

            check_live_git_marker(".GIT");
        }

        // Non-UTF-8 directory discovery and frontier eligibility (only real dirs enqueued).
        let raw_dir = Scratch::new();
        let good_dir = raw_dir.0.join("normal_dir");
        fs::create_dir(&good_dir).unwrap();
        raw_dir.write("normal_file.txt", "plain");
        symlink(&good_dir, raw_dir.0.join("dir_link")).unwrap();

        let bad_dir_name = OsString::from_vec(vec![b'd', b'_', 0xff]);
        let bad_file_name = OsString::from_vec(vec![b'f', b'_', 0xff]);
        let bad_dir = raw_dir.0.join(&bad_dir_name);
        let mut expected = vec![good_dir];
        let h = host(&[], false);
        if fs::create_dir(&bad_dir).is_ok() {
            fs::write(bad_dir.join(PROJECT_FILE), "models = [\"gpt-5\"]\n").unwrap();
            let _ = fs::write(raw_dir.0.join(&bad_file_name), "plain");
            assert!(has_model_filter_in_tree(&raw_dir.0, &h));
            expected.push(bad_dir);
        }

        let mut out_q = Vec::new();
        let mut out_d = Vec::new();
        let found = scan_one_dir(
            ScanItem {
                root_idx: 0,
                dir: raw_dir.0.clone(),
                nested: false,
                check_unmarked: false,
                rule_only: false,
            },
            &Unpruned::default(),
            None,
            &h,
            &mut out_q,
            &mut out_d,
        );
        assert!(!found);
        assert!(out_d.is_empty());
        let mut queued: Vec<PathBuf> = out_q.into_iter().map(|i| i.dir).collect();
        queued.sort();
        expected.sort();
        assert_eq!(queued, expected);
    }

    #[test]
    fn shared_queues_readiness_and_pop_batch_contract() {
        let item = |root_idx: usize, name: &str| ScanItem {
            root_idx,
            dir: PathBuf::from(name),
            nested: true,
            check_unmarked: false,
            rule_only: false,
        };

        // Empty root list returns false without panicking.
        let mut empty_sq = SharedQueues {
            roots: Vec::new(),
            next_root: 0,
            active_workers: 0,
            draining_deferred: false,
        };
        let mut empty_out = Vec::new();
        assert!(!empty_sq.pop_batch(false, 2, &mut empty_out));
        assert!(empty_out.is_empty());

        // [empty, 3-item] normal queues, empty deferred queues.
        let mut sq = SharedQueues {
            roots: vec![
                RootQueue {
                    queue: VecDeque::new(),
                    deferred: VecDeque::new(),
                },
                RootQueue {
                    queue: VecDeque::from([item(1, "a"), item(1, "b"), item(1, "c")]),
                    deferred: VecDeque::new(),
                },
            ],
            next_root: 0,
            active_workers: 0,
            draining_deferred: false,
        };
        let mut deferred_out = Vec::new();
        assert!(!sq.pop_batch(true, 2, &mut deferred_out));
        assert!(deferred_out.is_empty());

        // Pop batch of max 2 from [empty, 3-item] returns first 2 in FIFO order, leaving 3rd.
        let mut batch = Vec::new();
        assert!(sq.pop_batch(false, 2, &mut batch));
        let names: Vec<PathBuf> = batch.into_iter().map(|i| i.dir).collect();
        assert_eq!(names, vec![PathBuf::from("a"), PathBuf::from("b")]);

        // Drain remaining normal item; subsequent normal pop returns false.
        let mut rest = Vec::new();
        assert!(sq.pop_batch(false, 2, &mut rest));
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].dir, PathBuf::from("c"));
        let mut none = Vec::new();
        assert!(!sq.pop_batch(false, 2, &mut none));
        assert!(!sq.pop_batch(true, 2, &mut none));

        sq.roots[1].deferred.push_back(item(1, "def"));
        assert!(!sq.pop_batch(false, 2, &mut none));
        assert!(sq.pop_batch(true, 2, &mut deferred_out));
        assert_eq!(deferred_out.len(), 1);
        assert_eq!(deferred_out[0].dir, PathBuf::from("def"));
    }

    #[test]
    fn preflight_deadline_aborts_before_user_config_and_root_resolution() {
        // Arrange
        let restricted = Scratch::new();
        restricted.write(PROJECT_FILE, "models = [\"gpt-5\"]\n");
        let base = Instant::now();
        let preflight_touched = std::sync::Arc::new(AtomicBool::new(false));
        let touched = std::sync::Arc::clone(&preflight_touched);
        let h = Host {
            var: Box::new(move |name| {
                if name != MODELS_VAR {
                    touched.store(true, Ordering::SeqCst);
                }
                None
            }),
            windows: false,
        };

        // Act
        let scan = has_model_filter_in_trees_with(
            std::slice::from_ref(&restricted.0),
            &h,
            Some(base),
            || panic!("worker_count must not run on expired preflight"),
            || base,
        );

        // Assert
        assert_eq!(scan, TreeFilterScan::TimedOut);
        assert!(!preflight_touched.load(Ordering::SeqCst));
    }

    #[test]
    fn direct_root_deadline_aborts_between_roots_before_later_restricted_root() {
        // Arrange
        let first = Scratch::new();
        first.write(PROJECT_FILE, "[env]\nTRIGGER = \"${EXPIRE_NOW}\"\n");
        let second = Scratch::new();
        second.write(PROJECT_FILE, "models = [\"gpt-5\"]\n");
        let base = Instant::now();
        let deadline = base + std::time::Duration::from_secs(10);
        let after = base + std::time::Duration::from_secs(20);
        let expired = std::sync::Arc::new(AtomicBool::new(false));
        let trigger = std::sync::Arc::clone(&expired);
        let h = Host {
            var: Box::new(move |name| {
                if name == "EXPIRE_NOW" {
                    trigger.store(true, Ordering::SeqCst);
                }
                None
            }),
            windows: false,
        };

        let roots = [first.0.clone(), second.0.clone()];

        // Act
        let timed_out = has_model_filter_in_trees_with(
            &roots,
            &h,
            Some(deadline),
            || panic!("worker_count must not run on direct root timeout"),
            || {
                if expired.load(Ordering::SeqCst) {
                    after
                } else {
                    base
                }
            },
        );
        let without_deadline = has_model_filter_in_trees_until(&roots, &h, None);

        // Assert
        assert_eq!(timed_out, TreeFilterScan::TimedOut);
        assert_eq!(without_deadline, TreeFilterScan::Found);
    }

    #[test]
    fn warmup_boundary_invokes_worker_count_only_past_64_directories() {
        // Arrange: 64 directories (root + 63 nested) fits in warmup; 65th spills past warmup.
        let t = Scratch::new();
        let mut leaf = t.0.clone();
        for i in 0..63 {
            leaf = leaf.join(format!("d{i}"));
        }
        fs::create_dir_all(&leaf).unwrap();
        let h = host(&[], false);

        // Act & Assert: 64 directories completes in warmup without invoking worker_count.
        let called_64 = AtomicBool::new(false);
        assert_eq!(
            has_model_filter_in_trees_with(
                std::slice::from_ref(&t.0),
                &h,
                None,
                || {
                    called_64.store(true, Ordering::SeqCst);
                    1
                },
                Instant::now,
            ),
            TreeFilterScan::None
        );
        assert!(!called_64.load(Ordering::SeqCst));

        // Act & Assert: 65th directory crosses the 64-dir warmup boundary and invokes worker_count.
        fs::create_dir_all(leaf.join("d63")).unwrap();
        let called_65 = AtomicBool::new(false);
        assert_eq!(
            has_model_filter_in_trees_with(
                std::slice::from_ref(&t.0),
                &h,
                None,
                || {
                    called_65.store(true, Ordering::SeqCst);
                    1
                },
                Instant::now,
            ),
            TreeFilterScan::None
        );
        assert!(called_65.load(Ordering::SeqCst));
    }

    fn run_bounded_in_subprocess(test_name: &str, body: impl FnOnce()) {
        if std::env::var_os("HOOKAH_TEST_IN_SUBPROCESS").is_some() {
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let watchdog = std::thread::spawn(move || {
                // The wide-tree fixture creates over two thousand directories on CI runners.
                // Keep the watchdog below cargo-mutants' minimum timeout.
                if matches!(
                    done_rx.recv_timeout(std::time::Duration::from_secs(20)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    std::process::exit(124);
                }
            });
            body();
            let _ = done_tx.send(());
            watchdog.join().unwrap();
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .env("HOOKAH_TEST_IN_SUBPROCESS", "1")
            .args(["--exact", test_name, "--nocapture"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "bounded subprocess for {test_name} failed with status {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn unmarked_directories_do_not_trigger_redundant_resolution() {
        use std::sync::atomic::AtomicUsize;

        let make_probe_host = |cfg: &Path, count: &std::sync::Arc<AtomicUsize>| {
            let cfg = cfg.to_string_lossy().into_owned();
            let count = std::sync::Arc::clone(count);
            Host {
                var: Box::new(move |name| {
                    if name == CONFIG_VAR {
                        return Some(cfg.clone());
                    }
                    if name == "RESOLVE_PROBE" {
                        count.fetch_add(1, Ordering::SeqCst);
                    }
                    None
                }),
                windows: false,
            }
        };

        // Case A: enclosing Git root prevents unmarked descendant resolution even when a dynamic
        // rule pattern matches the descendant path.
        let enclosed = Scratch::new();
        fs::create_dir_all(enclosed.0.join(".git")).unwrap();
        let scan_dir = enclosed.0.join("sub");
        fs::create_dir_all(scan_dir.join("unmarked_match")).unwrap();
        let cfg_a = enclosed.write(
            "user-a.toml",
            "[[project]]\npath = \"${RESOLVE_PROBE}\"\n\
             [[project]]\npath = \"{git_root}\"\nmodels = [\"gpt-5\"]\n\
             [[project]]\npath = \"{git_root}\"\nmodels = [\"*\"]\n",
        );
        let count_a = std::sync::Arc::new(AtomicUsize::new(0));
        let host_a = make_probe_host(&cfg_a, &count_a);
        assert_eq!(
            has_model_filter_in_trees_until(std::slice::from_ref(&scan_dir), &host_a, None),
            TreeFilterScan::None
        );
        assert_eq!(count_a.load(Ordering::SeqCst), 1);

        // Case B: unmarked root with a static rule only resolves matching unmarked children,
        // not unrelated unmarked siblings.
        let unmarked = Scratch::new();
        let target_path = unmarked.0.join("target");
        fs::create_dir_all(unmarked.0.join("other")).unwrap();
        let target_slash = target_path.to_string_lossy().replace('\\', "/");
        let cfg_b = unmarked.write(
            "user-b.toml",
            &format!(
                "[[project]]\npath = \"${{RESOLVE_PROBE}}\"\n\
                 [[project]]\npath = {target_slash:?}\nmodels = [\"gpt-5\"]\n"
            ),
        );
        let count_b = std::sync::Arc::new(AtomicUsize::new(0));
        let host_b = make_probe_host(&cfg_b, &count_b);
        assert_eq!(
            has_model_filter_in_trees_until(std::slice::from_ref(&unmarked.0), &host_b, None),
            TreeFilterScan::None
        );
        assert_eq!(count_b.load(Ordering::SeqCst), 1);

        // Case C: entering a nested Git root disables unmarked checks for its children.
        let nested_git = Scratch::new();
        let sub_repo = nested_git.0.join("sub_repo");
        fs::create_dir_all(sub_repo.join(".git")).unwrap();
        let inner = sub_repo.join("inner");
        fs::create_dir_all(&inner).unwrap();
        let inner_slash = inner.to_string_lossy().replace('\\', "/");
        let cfg_c = nested_git.write(
            "user-c.toml",
            &format!(
                "[[project]]\npath = \"${{RESOLVE_PROBE}}\"\n\
                 [[project]]\npath = {inner_slash:?}\nmodels = [\"gpt-5\"]\n"
            ),
        );
        let count_c = std::sync::Arc::new(AtomicUsize::new(0));
        let host_c = make_probe_host(&cfg_c, &count_c);
        assert_eq!(
            has_model_filter_in_trees_until(std::slice::from_ref(&nested_git.0), &host_c, None),
            TreeFilterScan::None
        );
        // Only the direct root and `sub_repo` (which marks a root) are resolved; `inner` is not.
        assert_eq!(count_c.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn parallel_scan_drains_multiple_deferred_batches_with_two_workers_and_normal_first() {
        run_bounded_in_subprocess(
            "config::env::tests::parallel_scan_drains_multiple_deferred_batches_with_two_workers_and_normal_first",
            || {
                use std::sync::Barrier;
                use std::sync::atomic::AtomicUsize;

                let make_item = |name: &str| ScanItem {
                    root_idx: 0,
                    dir: PathBuf::from(name),
                    nested: true,
                    check_unmarked: false,
                    rule_only: false,
                };

                // Part 1: >16 deferred items are drained concurrently by 2 workers (second worker
                // enters the `draining_deferred` path and accounts for its active batch).
                let deferred_items: VecDeque<ScanItem> =
                    (0..24).map(|i| make_item(&format!("d{i}"))).collect();
                let barrier = Barrier::new(2);
                let visited = AtomicUsize::new(0);
                let scan = run_parallel_scan(
                    vec![RootQueue {
                        queue: VecDeque::new(),
                        deferred: deferred_items,
                    }],
                    0,
                    2,
                    None,
                    &Instant::now,
                    &|item, _, _| {
                        visited.fetch_add(1, Ordering::SeqCst);
                        if item.dir == Path::new("d0") || item.dir == Path::new("d16") {
                            barrier.wait();
                        }
                        false
                    },
                );
                assert_eq!(scan, TreeFilterScan::None);
                assert_eq!(visited.load(Ordering::SeqCst), 24);

                // Part 2: normal work finishes before any deferred work is popped by an idle peer.
                let normal_items: VecDeque<ScanItem> =
                    (0..17).map(|i| make_item(&format!("n{i}"))).collect();
                let deferred_only = VecDeque::from([make_item("deferred_item")]);
                let normal_barrier = Barrier::new(2);
                let deferred_touched = AtomicBool::new(false);
                let scan_normal_first = run_parallel_scan(
                    vec![RootQueue {
                        queue: normal_items,
                        deferred: deferred_only,
                    }],
                    0,
                    2,
                    None,
                    &Instant::now,
                    &|item, _, _| {
                        let name = item.dir.to_string_lossy();
                        if name == "deferred_item" {
                            deferred_touched.store(true, Ordering::SeqCst);
                            return false;
                        }
                        if name == "n0" || name == "n16" {
                            normal_barrier.wait();
                            return false;
                        }
                        std::thread::yield_now();
                        name == "n15"
                    },
                );
                assert_eq!(scan_normal_first, TreeFilterScan::Found);
                assert!(!deferred_touched.load(Ordering::SeqCst));
            },
        );
    }

    #[test]
    fn parallel_scan_stops_peer_batch_after_found_or_timeout() {
        // Arrange & Act & Assert: pure stop-predicate truth table covers both cancellation flags
        // deterministically without scheduler timing assumptions.
        assert!(!scan_stopped(
            &AtomicBool::new(false),
            &AtomicBool::new(false)
        ));
        assert!(scan_stopped(
            &AtomicBool::new(true),
            &AtomicBool::new(false)
        ));
        assert!(scan_stopped(
            &AtomicBool::new(false),
            &AtomicBool::new(true)
        ));
        assert!(scan_stopped(&AtomicBool::new(true), &AtomicBool::new(true)));

        // End-to-end two-worker cancellation outcomes (Found and TimedOut) in a bounded subprocess.
        run_bounded_in_subprocess(
            "config::env::tests::parallel_scan_stops_peer_batch_after_found_or_timeout",
            || {
                use std::sync::Barrier;

                let make_normal_32 = || {
                    vec![RootQueue {
                        queue: (0..32)
                            .map(|i| ScanItem {
                                root_idx: 0,
                                dir: PathBuf::from(format!("n{i}")),
                                nested: true,
                                check_unmarked: false,
                                rule_only: false,
                            })
                            .collect(),
                        deferred: VecDeque::new(),
                    }]
                };

                let found_barrier = Barrier::new(2);
                let scan_found = run_parallel_scan(
                    make_normal_32(),
                    0,
                    2,
                    None,
                    &Instant::now,
                    &|item, _, _| {
                        let name = item.dir.to_string_lossy();
                        if name == "n0" {
                            found_barrier.wait();
                            return true;
                        }
                        if name == "n16" {
                            found_barrier.wait();
                        }
                        false
                    },
                );
                assert_eq!(scan_found, TreeFilterScan::Found);

                let base = Instant::now();
                let deadline = base + std::time::Duration::from_secs(10);
                let after = base + std::time::Duration::from_secs(20);
                let timeout_barrier = Barrier::new(2);
                let expiring_worker: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);
                let scan_timeout = run_parallel_scan(
                    make_normal_32(),
                    0,
                    2,
                    Some(deadline),
                    &|| {
                        let current = std::thread::current().id();
                        if *expiring_worker.lock().unwrap() == Some(current) {
                            after
                        } else {
                            base
                        }
                    },
                    &|item, _, _| {
                        let name = item.dir.to_string_lossy();
                        if name == "n0" {
                            *expiring_worker.lock().unwrap() = Some(std::thread::current().id());
                            timeout_barrier.wait();
                        } else if name == "n16" {
                            timeout_barrier.wait();
                        }
                        false
                    },
                );
                assert_eq!(scan_timeout, TreeFilterScan::TimedOut);
            },
        );
    }

    #[test]
    fn parallel_scan_terminates_cleanly_in_bounded_subprocess() {
        run_bounded_in_subprocess(
            "config::env::tests::parallel_scan_terminates_cleanly_in_bounded_subprocess",
            || {
                let make_items = |prefix: &str, count: usize| -> VecDeque<ScanItem> {
                    (0..count)
                        .map(|i| ScanItem {
                            root_idx: 0,
                            dir: PathBuf::from(format!("{prefix}{i}")),
                            nested: true,
                            check_unmarked: false,
                            rule_only: false,
                        })
                        .collect()
                };
                let scan = run_parallel_scan(
                    vec![RootQueue {
                        queue: make_items("n", 24),
                        deferred: make_items("d", 24),
                    }],
                    0,
                    2,
                    None,
                    &Instant::now,
                    &|_, _, _| false,
                );
                assert_eq!(scan, TreeFilterScan::None);
            },
        );
    }

    #[test]
    fn shell_guard_enabled_respects_env_overrides_and_config_precedence() {
        let d = Scratch::new();
        let empty = host(&[], false);
        assert!(shell_guard_enabled(None, &empty));
        assert!(shell_guard_enabled(Some(&d.0), &empty));

        let user = d.write("user.toml", "[shell_guard]\nenabled = false\n");
        let user_str = user.to_string_lossy().into_owned();
        let with_user = host(&[(CONFIG_VAR, &user_str)], false);
        assert!(!shell_guard_enabled(None, &with_user));
        assert!(!shell_guard_enabled(Some(&d.0), &with_user));

        // Project config overrides user config; local config overrides project config.
        let repo = d.0.join("repo");
        fs::create_dir_all(repo.join("sub")).unwrap();
        d.write("repo/.hookah.toml", "[shell_guard]\nenabled = true\n");
        assert!(shell_guard_enabled(Some(&repo.join("sub")), &with_user));
        d.write(
            "repo/.hookah.local.toml",
            "[shell_guard]\nenabled = false\n",
        );
        assert!(!shell_guard_enabled(Some(&repo.join("sub")), &with_user));

        // HOOKAH_SHELL_GUARD overrides config files for both truthy and falsy values.
        for truthy in ["on", "1", "true", " TRUE "] {
            let env_on = host(
                &[(CONFIG_VAR, &user_str), ("HOOKAH_SHELL_GUARD", truthy)],
                false,
            );
            assert!(
                shell_guard_enabled(Some(&repo), &env_on),
                "expected {truthy:?} to enable shell guard"
            );
        }
        for falsy in ["off", "0", "false", " OFF "] {
            let env_off = host(&[("HOOKAH_SHELL_GUARD", falsy)], false);
            assert!(
                !shell_guard_enabled(None, &env_off),
                "expected {falsy:?} to disable shell guard"
            );
        }

        // Unrecognized values fall through to file config.
        let invalid = host(
            &[(CONFIG_VAR, &user_str), ("HOOKAH_SHELL_GUARD", "maybe")],
            false,
        );
        assert!(!shell_guard_enabled(None, &invalid));
    }

    #[test]
    fn invalid_cpp_field_in_project_layer_preserves_strict_policy_env_models_and_slop() {
        use hookah_domain::light::PolicyMode;
        use hookah_domain::toolchain::CheckKind;

        let d = Scratch::new();
        d.write(
            ".hookah.toml",
            concat!(
                "models = [\"claude-*\"]\n",
                "[env]\n",
                "CC = \"clang\"\n",
                "[policy]\n",
                "mode = \"strict\"\n",
                "required_checks = [\"typecheck\"]\n",
                "[slop]\n",
                "mode = \"block\"\n",
                "[cpp]\n",
                "lint = 2\n",
                "typecheck = \"clang\"\n",
            ),
        );

        let resolved = resolve(&d.0, &host(&[], false));

        assert_eq!(resolved.policy.policy.mode, PolicyMode::Strict);
        assert_eq!(
            resolved.policy.policy.required_checks,
            vec![CheckKind::Typecheck]
        );
        assert_eq!(resolved.pairs(), vec![("CC".into(), "clang".into())]);
        assert!(!resolved.models.filter.is_all());
        assert_eq!(resolved.slop.config.mode, SlopMode::Block);
        assert_eq!(
            resolved.cpp.config.typecheck,
            Some(crate::config::cpp::CppTypecheckTool::Clang)
        );
        assert_eq!(resolved.cpp.config.lint, None);
        assert!(resolved.cpp.warnings.iter().any(|w| w.contains("cpp.lint")));
        assert!(resolved.warnings.iter().any(|w| w.contains("cpp.lint")));
    }

    #[test]
    fn invalid_cpp_field_in_user_project_layer_preserves_strict_policy_and_required_checks() {
        use hookah_domain::light::PolicyMode;
        use hookah_domain::toolchain::CheckKind;

        let d = Scratch::new();
        let repo = d.0.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let user = d.write(
            "user.toml",
            &format!(
                concat!(
                    "[[project]]\n",
                    "path = {:?}\n",
                    "[project.env]\n",
                    "CXX = \"clang++\"\n",
                    "[project.policy]\n",
                    "mode = \"strict\"\n",
                    "required_checks = [\"lint\", \"typecheck\"]\n",
                    "[project.cpp]\n",
                    "lint = 99\n",
                    "build_dir = \"out/debug\"\n",
                ),
                repo.display().to_string()
            ),
        );
        let user_str = user.to_string_lossy().into_owned();

        let resolved = resolve(&repo, &host(&[(CONFIG_VAR, &user_str)], false));

        assert_eq!(resolved.policy.policy.mode, PolicyMode::Strict);
        assert_eq!(
            resolved.policy.policy.required_checks,
            vec![CheckKind::Lint, CheckKind::Typecheck]
        );
        assert_eq!(resolved.pairs(), vec![("CXX".into(), "clang++".into())]);
        assert_eq!(
            resolved.cpp.config.build_dir,
            Some(PathBuf::from("out/debug"))
        );
        assert!(resolved.cpp.warnings.iter().any(|w| w.contains("cpp.lint")));
    }

    #[test]
    fn resolve_cpp_applies_local_and_matching_user_project_overrides() {
        let d = Scratch::new();
        let repo = d.0.join("repo");
        fs::create_dir_all(&repo).unwrap();
        d.write("repo/.hookah.toml", "[cpp]\nbuild_dir = \"build\"\n");
        d.write(
            "repo/.hookah.local.toml",
            "[cpp]\nbuild_dir = \"out/local\"\ntypecheck = \"clang\"\n",
        );
        let user = d.write(
            "user.toml",
            &format!(
                concat!(
                    "[[project]]\n",
                    "path = {:?}\n",
                    "[project.cpp]\n",
                    "lint = \"clang-tidy\"\n",
                ),
                repo.display().to_string()
            ),
        );
        let user_str = user.to_string_lossy().into_owned();

        let (cfg, warnings) = resolve_cpp(&repo, &host(&[(CONFIG_VAR, &user_str)], false));

        assert!(warnings.is_empty());
        assert_eq!(cfg.build_dir, Some(PathBuf::from("out/local")));
        assert_eq!(
            cfg.typecheck,
            Some(crate::config::cpp::CppTypecheckTool::Clang)
        );
        assert_eq!(cfg.lint, Some(crate::config::cpp::CppLintTool::ClangTidy));
    }

    #[test]
    fn hints_switch_follows_env_and_file_precedence() {
        let d = Scratch::new();
        let empty_host = host(&[], false);
        assert!(hints_enabled(None, &empty_host));

        // User config disables hints by default.
        let user = d.write("user.toml", "[hints]\nenabled = false\n");
        let user_str = user.to_string_lossy().into_owned();
        let with_user = host(&[(CONFIG_VAR, &user_str)], false);
        assert!(!hints_enabled(None, &with_user));
        assert!(!hints_enabled(Some(&d.0), &with_user));

        // Project config overrides user config; local config overrides project config.
        let repo = d.0.join("repo");
        fs::create_dir_all(repo.join("sub")).unwrap();
        d.write("repo/.hookah.toml", "[hints]\nenabled = true\n");
        assert!(hints_enabled(Some(&repo.join("sub")), &with_user));
        d.write("repo/.hookah.local.toml", "[hints]\nenabled = false\n");
        assert!(!hints_enabled(Some(&repo.join("sub")), &with_user));

        // HOOKAH_NO_HINTS overrides config files.
        for disable in ["1", "true", "yes", "on", " TRUE "] {
            let env_off = host(&[(NO_HINTS_VAR, disable)], false);
            assert!(
                !hints_enabled(Some(&repo), &env_off),
                "expected {disable:?} to disable hints"
            );
        }
        for enable in ["0", "false", "no", "off", " FALSE "] {
            let env_on = host(&[(CONFIG_VAR, &user_str), (NO_HINTS_VAR, enable)], false);
            assert!(
                hints_enabled(Some(&repo), &env_on),
                "expected {enable:?} to re-enable hints"
            );
        }
        // Empty HOOKAH_NO_HINTS falls through to file config.
        let empty_env = host(&[(CONFIG_VAR, &user_str), (NO_HINTS_VAR, "  ")], false);
        assert!(!hints_enabled(None, &empty_env));
    }
}
