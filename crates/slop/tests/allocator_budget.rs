//! Real counting-allocator integration tests verifying live peak heap bytes never exceed
//! precharged clone byte allowances on admission, rejection, growth, and BTreeMap node splits.

#![allow(unsafe_code, clippy::unwrap_used, clippy::expect_used)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use hookah_slop::budget_probe::{
    CoverageFixture, DisplayFixture, PostingFixture, exact_posting_first_entry_allowance,
    exact_single_pair_coverage_allowance, exact_single_pair_display_allowance,
};
use hookah_slop::evidence::CloneTruncation;

struct CountingAlloc;

thread_local! {
    static TRACK_THREAD: Cell<bool> = const { Cell::new(false) };
}

static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static SERIAL: Mutex<()> = Mutex::new(());

fn tracking_current_thread() -> bool {
    TRACK_THREAD.try_with(Cell::get).unwrap_or(false)
}

fn record_alloc(size: usize) {
    if !tracking_current_thread() {
        return;
    }
    let after = LIVE.fetch_add(size as isize, Ordering::Relaxed) + size as isize;
    if after > 0 {
        PEAK.fetch_max(after as usize, Ordering::Relaxed);
    }
}

fn record_dealloc(size: usize) {
    if !tracking_current_thread() {
        return;
    }
    LIVE.fetch_sub(size as isize, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record_dealloc(layout.size());
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() && tracking_current_thread() {
            let live_before = LIVE.load(Ordering::Relaxed);
            let transient = live_before + new_size as isize;
            if transient > 0 {
                PEAK.fetch_max(transient as usize, Ordering::Relaxed);
            }
            let delta = new_size as isize - layout.size() as isize;
            let after = LIVE.fetch_add(delta, Ordering::Relaxed) + delta;
            if after > 0 {
                PEAK.fetch_max(after as usize, Ordering::Relaxed);
            }
        }
        new_ptr
    }
}

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

struct Measurement<T> {
    value: T,
    peak_bytes: usize,
    residual_bytes: isize,
}

fn measure<T>(work: impl FnOnce() -> T) -> Measurement<T> {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    LIVE.store(0, Ordering::SeqCst);
    PEAK.store(0, Ordering::SeqCst);
    TRACK_THREAD.with(|flag| flag.set(true));
    let value = work();
    TRACK_THREAD.with(|flag| flag.set(false));
    let peak_bytes = PEAK.load(Ordering::SeqCst);
    let residual_bytes = LIVE.load(Ordering::SeqCst);
    Measurement {
        value,
        peak_bytes,
        residual_bytes,
    }
}

#[test]
fn coverage_exact_admission_stays_within_allowance_with_zero_residual() {
    let fixture = CoverageFixture::new();
    let allowance = exact_single_pair_coverage_allowance();

    let m = measure(|| fixture.run(allowance, 1));

    assert_eq!(m.value.0, Ok(()));
    assert_eq!(m.value.1, allowance);
    assert!(
        m.peak_bytes <= allowance,
        "peak {} exceeded allowance {}",
        m.peak_bytes,
        allowance
    );
    assert_eq!(m.residual_bytes, 0);
}

#[test]
fn coverage_one_byte_short_rejection_never_exceeds_allowance() {
    let fixture = CoverageFixture::new();
    let allowance = exact_single_pair_coverage_allowance() - 1;

    let m = measure(|| fixture.run(allowance, 1));

    assert_eq!(m.value.0, Err(CloneTruncation::Memory));
    assert!(
        m.peak_bytes <= allowance,
        "rejected peak {} exceeded allowance {}",
        m.peak_bytes,
        allowance
    );
    assert_eq!(m.residual_bytes, 0);
}

#[test]
fn coverage_repeated_growth_stays_within_charged_allowance() {
    let fixture = CoverageFixture::new();
    let allowance = 64 * 1024;

    let m = measure(|| fixture.run(allowance, 12));

    assert_eq!(m.value.0, Ok(()));
    assert!(
        m.peak_bytes <= m.value.1,
        "growth peak {} exceeded charged {}",
        m.peak_bytes,
        m.value.1
    );
    assert_eq!(m.residual_bytes, 0);
}

#[test]
fn posting_index_exact_admission_stays_within_allowance() {
    let fixture = PostingFixture::new(1);
    let allowance = exact_posting_first_entry_allowance();

    let m = fixture.run_measured(allowance, |work| measure(work));

    assert_eq!(m.value.0, None);
    assert_eq!(m.value.1, allowance);
    assert!(
        m.peak_bytes <= allowance,
        "posting peak {} exceeded allowance {}",
        m.peak_bytes,
        allowance
    );
    assert_eq!(m.residual_bytes, 0);
}

#[test]
fn posting_index_one_byte_short_rejects_within_allowance() {
    let fixture = PostingFixture::new(1);
    let allowance = exact_posting_first_entry_allowance() - 1;

    let m = fixture.run_measured(allowance, |work| measure(work));

    assert_eq!(m.value.0, Some(CloneTruncation::Memory));
    assert!(
        m.peak_bytes <= allowance,
        "rejected posting peak {} exceeded allowance {}",
        m.peak_bytes,
        allowance
    );
    assert_eq!(m.residual_bytes, 0);
}

#[test]
fn posting_index_btree_splits_stay_within_charged_allowance() {
    let fixture = PostingFixture::new(24);
    let allowance = 128 * 1024;

    let m = fixture.run_measured(allowance, |work| measure(work));

    assert_eq!(m.value.0, None);
    assert!(
        m.peak_bytes <= m.value.1,
        "split peak {} exceeded charged {}",
        m.peak_bytes,
        m.value.1
    );
    assert_eq!(m.residual_bytes, 0);
}

fn assert_display_admitted(pairs: usize, allowance: usize, expect_exact_charge: bool) {
    let fixture = DisplayFixture::new(pairs);
    let m = fixture.run_measured(allowance, |work| measure(work));
    assert_eq!(m.value.0, Ok(pairs));
    if expect_exact_charge {
        assert_eq!(m.value.1, allowance);
    }
    assert!(
        m.peak_bytes <= m.value.1 && m.peak_bytes <= allowance,
        "{pairs}-pair display peak {} exceeded charged {} / allowance {}",
        m.peak_bytes,
        m.value.1,
        allowance
    );
    assert_eq!(m.residual_bytes, 0);
}

fn assert_display_rejected(pairs: usize, allowance: usize) {
    let fixture = DisplayFixture::new(pairs);
    let m = fixture.run_measured(allowance, |work| measure(work));
    assert_eq!(m.value.0, Err(CloneTruncation::Memory));
    assert!(
        m.peak_bytes <= allowance,
        "{pairs}-pair rejected display peak {} exceeded allowance {}",
        m.peak_bytes,
        allowance
    );
    assert_eq!(m.residual_bytes, 0);
}

#[test]
fn display_exact_single_pair_admission_stays_within_allowance() {
    assert_display_admitted(1, exact_single_pair_display_allowance(), true);
}

#[test]
fn display_one_byte_short_rejection_never_exceeds_allowance() {
    assert_display_rejected(1, exact_single_pair_display_allowance() - 1);
}

#[test]
fn display_single_pair_rejects_at_224_bytes_without_exceeding_allowance() {
    assert_display_rejected(1, 224);
}

#[test]
fn display_twelve_pairs_admission_stays_within_charged_allowance() {
    assert_display_admitted(12, 64 * 1024, false);
}

#[test]
fn display_twelve_pairs_tight_rejection_never_exceeds_allowance() {
    assert_display_rejected(12, 2_688);
}

#[test]
fn display_128_pairs_admission_stays_within_charged_allowance() {
    assert_display_admitted(128, 512 * 1024, false);
}

#[test]
fn display_128_pairs_tight_rejection_never_exceeds_allowance() {
    assert_display_rejected(128, 28_672);
}
