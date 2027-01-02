//! Check root filters first, then traverse descendants fairly across workspaces.
pub(super) mod directory;
pub(super) mod parallel;
mod rules;
use super::{Host, file, model_override, resolve, text};
use directory::scan_one_dir;
use hookah_domain::model::ModelFilter;
use parallel::{SharedQueues, run_parallel_scan};
pub(super) use rules::Unpruned;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// True if global configuration (`HOOKAH_MODELS` or the user config file) currently defines any
/// model restriction, without needing a workspace directory.
///
/// Used when a model-switch event omits `cwd` so a fresh session still caches the switched model
/// when global filtering is active, while leaving default unfiltered installations untouched.
pub fn has_global_model_filter(host: &Host) -> bool {
    if let Some(filter) = model_override(host) {
        return !filter.is_all();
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

pub(super) fn has_model_filter_in_trees_with(
    roots: &[PathBuf],
    host: &Host,
    deadline: Option<Instant>,
    worker_count: impl FnOnce() -> usize,
    now: impl Fn() -> Instant + Sync,
) -> TreeFilterScan {
    if let Some(filter) = model_override(host) {
        return if filter.is_all() {
            TreeFilterScan::None
        } else {
            TreeFilterScan::Found
        };
    }
    if roots.is_empty() {
        return TreeFilterScan::None;
    }
    if expired(deadline, &now) {
        return TreeFilterScan::TimedOut;
    }
    let user = host.user_config().as_deref().and_then(|path| {
        let content = std::fs::read_to_string(path).ok()?;
        Some((text(path), file::parse(&content).ok()?))
    });
    let home = host.home();
    let mut queues = Vec::with_capacity(roots.len());
    let mut unpruned_list = Vec::with_capacity(roots.len());
    for (root_idx, root) in roots.iter().enumerate() {
        if expired(deadline, &now) {
            return TreeFilterScan::TimedOut;
        }
        let dir = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let resolved = resolve(&dir, host);
        if !resolved.models.filter.is_all() {
            return TreeFilterScan::Found;
        }

        let unpruned = user
            .as_ref()
            .map(|(path, parsed)| {
                Unpruned::for_root(&dir, &resolved, host, home.as_deref(), parsed, path)
            })
            .unwrap_or_default();
        // Without an enclosing config or Git root, unmarked directories can match user project
        // rules under their own paths when at least one relevant static or dynamic
        // rule can actually match inside `dir`. Once a root is established, only a new root
        // can change the filter.
        let check_unmarked = resolved.root == dir && !unpruned.is_empty();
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
        deadline,
        worker_count,
        now,
        &|item, normal, deferred| {
            let rules = &unpruned_list[item.root_idx];
            scan_one_dir(item, rules, home.as_deref(), host, normal, deferred)
        },
    )
}

pub(super) struct ScanItem {
    pub(super) root_idx: usize,
    pub(super) dir: PathBuf,
    pub(super) nested: bool,
    pub(super) check_unmarked: bool,
    pub(super) rule_only: bool,
}

pub(super) struct RootQueue {
    pub(super) queue: VecDeque<ScanItem>,
    pub(super) deferred: VecDeque<ScanItem>,
}

fn scan_nested_model_filters(
    queues: Vec<RootQueue>,
    deadline: Option<Instant>,
    worker_count: impl FnOnce() -> usize,
    now: impl Fn() -> Instant + Sync,
    scan_item: &(impl Fn(ScanItem, &mut Vec<ScanItem>, &mut Vec<ScanItem>) -> bool + Sync),
) -> TreeFilterScan {
    // Run a short single-threaded round-robin BFS warmup so typical small workspaces and
    // shallow multi-root filters finish with zero thread-spawn overhead.
    const WARMUP_DIRS: usize = 64;

    let mut out_queue = Vec::new();
    let mut out_deferred = Vec::new();

    let mut work = SharedQueues::new(queues, 0);
    let mut step = |work: &mut SharedQueues| {
        let deferred = work.roots.iter().all(|r| r.queue.is_empty());
        let Some(item) = work.pop(deferred) else {
            return Some(TreeFilterScan::None);
        };
        if expired(deadline, &now) {
            return Some(TreeFilterScan::TimedOut);
        }
        if scan_item(item, &mut out_queue, &mut out_deferred) {
            return Some(TreeFilterScan::Found);
        }
        work.push_all(&mut out_queue, &mut out_deferred);

        None
    };
    for _ in 0..WARMUP_DIRS {
        if let Some(result) = step(&mut work) {
            return result;
        }
    }
    if work
        .roots
        .iter()
        .all(|r| r.queue.is_empty() && r.deferred.is_empty())
    {
        return TreeFilterScan::None;
    }
    if expired(deadline, &now) {
        return TreeFilterScan::TimedOut;
    }
    let workers = worker_count();
    if workers > 1 {
        return run_parallel_scan(
            work.roots,
            work.next_root,
            workers,
            deadline,
            &now,
            scan_item,
        );
    }
    loop {
        if let Some(result) = step(&mut work) {
            return result;
        }
    }
}

fn expired(deadline: Option<Instant>, now: &impl Fn() -> Instant) -> bool {
    deadline.is_some_and(|limit| now() >= limit)
}
