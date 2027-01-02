//! Round-robin root queues and cooperative cancellation for large workspace scans.
use super::{RootQueue, ScanItem, TreeFilterScan};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

pub(in crate::config::env) struct SharedQueues {
    pub(in crate::config::env) roots: Vec<RootQueue>,
    pub(in crate::config::env) next_root: usize,
    pub(in crate::config::env) active_workers: usize,
    pub(in crate::config::env) draining_deferred: bool,
}

impl SharedQueues {
    pub(super) fn new(roots: Vec<RootQueue>, next_root: usize) -> Self {
        Self {
            roots,
            next_root,
            active_workers: 0,
            draining_deferred: false,
        }
    }

    pub(super) fn pop(&mut self, from_deferred: bool) -> Option<ScanItem> {
        let len = self.roots.len();
        (0..len).find_map(|_| {
            let idx = self.next_root;
            self.next_root = (idx + 1) % len;
            let root = &mut self.roots[idx];
            if from_deferred {
                root.deferred.pop_front()
            } else {
                root.queue.pop_front()
            }
        })
    }

    pub(in crate::config::env) fn pop_batch(
        &mut self,
        from_deferred: bool,
        max: usize,
        out: &mut Vec<ScanItem>,
    ) -> bool {
        let start = out.len();
        for _ in start..max {
            let Some(item) = self.pop(from_deferred) else {
                break;
            };
            out.push(item);
        }
        out.len() != start
    }

    pub(super) fn push_all(&mut self, normal: &mut Vec<ScanItem>, deferred: &mut Vec<ScanItem>) {
        for item in normal.drain(..) {
            self.roots[item.root_idx].queue.push_back(item);
        }
        for item in deferred.drain(..) {
            self.roots[item.root_idx].deferred.push_back(item);
        }
    }
}

const PARALLEL_BATCH_SIZE: usize = 16;

pub(in crate::config::env) fn scan_stopped(found: &AtomicBool, timed_out: &AtomicBool) -> bool {
    found.load(Ordering::Relaxed) || timed_out.load(Ordering::Relaxed)
}

struct Pool {
    shared: Mutex<SharedQueues>,
    cv: Condvar,
    found: AtomicBool,
    timed_out: AtomicBool,
}

impl Pool {
    fn take_batch(&self, batch: &mut Vec<ScanItem>) -> bool {
        let mut guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if scan_stopped(&self.found, &self.timed_out) {
                return false;
            }
            if guard.pop_batch(false, PARALLEL_BATCH_SIZE, batch) {
                guard.draining_deferred = false;
                break;
            }
            if guard.draining_deferred && guard.pop_batch(true, PARALLEL_BATCH_SIZE, batch) {
                break;
            }
            if guard.active_workers == 0 {
                self.cv.notify_all();
                if !guard.pop_batch(true, PARALLEL_BATCH_SIZE, batch) {
                    return false;
                }
                guard.draining_deferred = true;
                break;
            }
            guard = self
                .cv
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        guard.active_workers += 1;
        true
    }

    fn work(
        &self,
        deadline: Option<Instant>,
        now: &impl Fn() -> Instant,
        scan_item: &impl Fn(ScanItem, &mut Vec<ScanItem>, &mut Vec<ScanItem>) -> bool,
    ) {
        let Self {
            shared,
            cv,
            found,
            timed_out,
        } = self;
        let mut batch = Vec::with_capacity(PARALLEL_BATCH_SIZE);
        let mut local_queue = Vec::new();
        let mut local_deferred = Vec::new();

        while self.take_batch(&mut batch) {
            let mut hit_found = false;
            let mut hit_timeout = false;
            for item in batch.drain(..) {
                if scan_stopped(found, timed_out) {
                    break;
                }
                if super::expired(deadline, now) {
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
    }
}

pub(in crate::config::env) fn run_parallel_scan(
    queues: Vec<RootQueue>,
    next_root: usize,
    workers: usize,
    deadline: Option<Instant>,
    now: &(impl Fn() -> Instant + Sync),
    scan_item: &(impl Fn(ScanItem, &mut Vec<ScanItem>, &mut Vec<ScanItem>) -> bool + Sync),
) -> TreeFilterScan {
    let pool = Pool {
        shared: Mutex::new(SharedQueues::new(queues, next_root)),
        cv: Condvar::new(),
        found: AtomicBool::new(false),
        timed_out: AtomicBool::new(false),
    };
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| pool.work(deadline, now, scan_item));
        }
    });
    if pool.found.load(Ordering::Relaxed) {
        TreeFilterScan::Found
    } else if pool.timed_out.load(Ordering::Relaxed) {
        TreeFilterScan::TimedOut
    } else {
        TreeFilterScan::None
    }
}
