use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};

use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::slop::{FunctionSnapshot, SCHEMA_VERSION, SlopSnapshot};
use hookah_domain::toolchain::CheckKind;

use super::io::{collect_stems, prune_stem, prune_stem_with_hook, write_failure_marker};
use super::record::{failed_name, file_name, file_stem, lock_name};
use super::*;

struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "hookah-baseline-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample() -> Baseline {
    let f = |line| {
        Finding::new(
            CheckKind::Lint,
            Severity::Error,
            Location::line("a.rs", line),
            "m",
        )
    };
    Baseline::from_findings([&f(1), &f(2)])
}

fn valid_slop_snapshot() -> SlopSnapshot {
    let file = PathBuf::from("src/a.rs");
    SlopSnapshot {
        schema_version: SCHEMA_VERSION.into(),
        rule_version: hookah_domain::slop::RULE_VERSION.into(),
        scope: "project:production".into(),
        policy: "configured limits".into(),
        ambiguous: BTreeSet::from([(file.clone(), "overload".into())]),
        incomplete_files: BTreeSet::from(["src/partial.rs".into()]),
        test_files: BTreeSet::from(["tests/dispatch.rs".into()]),
        population_complete: true,
        functions: BTreeMap::from([(
            (file.clone(), "parse".into()),
            FunctionSnapshot {
                cc: 14,
                max_nesting: 3,
                sloc: 80,
                param_count: 6,
            },
        )]),
        file_sloc: BTreeMap::from([(file, 450)]),
    }
}

fn root() -> &'static Path {
    Path::new("/any/root")
}

fn age(path: &Path, by: Duration) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - by).unwrap();
}

fn set_modified(path: &Path, at: SystemTime) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(at)
        .unwrap();
}

fn publish_claimed(store: &FileBaselineStore, root: &Path, session: &str, baseline: &Baseline) {
    store.begin(root, session).unwrap();
    let claim = store.claim(root, session).unwrap().unwrap();
    store
        .publish(root, session, Some(&claim), &Ok(baseline.clone()))
        .unwrap();
}

fn attempt_takeover(
    store: &FileBaselineStore,
    root: &Path,
    session: &str,
) -> Result<bool, PortError> {
    let started = store.begin(root, session)?;
    let claim = store.claim(root, session)?;
    store.publish(root, session, claim.as_ref(), &Ok(sample()))?;
    Ok(started)
}

fn setup_stale_takeover(
    store: &FileBaselineStore,
    dir: &Path,
    session: &str,
) -> (BaselineClaim, bool, BaselineClaim) {
    store.begin(root(), session).unwrap();
    let old_claim = store.claim(root(), session).unwrap().unwrap();
    age(
        &dir.join(file_name(session)),
        STALE_AFTER + Duration::from_secs(60),
    );
    let took_over = store.begin(root(), session).unwrap();
    let new_claim = store.claim(root(), session).unwrap().unwrap();
    (old_claim, took_over, new_claim)
}

fn saved_record_json(store: &FileBaselineStore, dir: &Path, session: &str) -> serde_json::Value {
    let baseline = sample().with_slop(valid_slop_snapshot());
    publish_claimed(store, root(), session, &baseline);
    serde_json::from_slice(&fs::read(dir.join(file_name(session))).unwrap()).unwrap()
}

#[test]
fn slop_snapshot_round_trips_with_matching_owner_and_generation() {
    let t = Temp::new("slop-roundtrip");
    let store = FileBaselineStore::in_dir(&t.0);
    let baseline = sample().with_slop(valid_slop_snapshot());
    publish_claimed(&store, root(), "new", &baseline);

    let state = store.state(root(), "new");

    assert_eq!(state, BaselineState::Ready(baseline));
}

#[test]
fn numeric_ready_snapshot_without_generation_is_rejected_as_schema() {
    let t = Temp::new("no-gen");
    let store = FileBaselineStore::in_dir(&t.0);
    let mut record = saved_record_json(&store, &t.0, "src");
    record["owner"]
        .as_object_mut()
        .unwrap()
        .remove("generation");
    record["owner"]["session"] = serde_json::json!("missing-gen");
    fs::write(
        t.0.join(file_name("missing-gen")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let state = store.state(root(), "missing-gen");

    assert_eq!(state, BaselineState::Schema);
}

#[test]
fn numeric_ready_snapshot_with_empty_generation_is_rejected_as_schema() {
    let t = Temp::new("empty-gen");
    let store = FileBaselineStore::in_dir(&t.0);
    let mut record = saved_record_json(&store, &t.0, "src");
    record["owner"]["generation"] = serde_json::json!("");
    record["owner"]["session"] = serde_json::json!("empty-gen");
    fs::write(
        t.0.join(file_name("empty-gen")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let state = store.state(root(), "empty-gen");

    assert_eq!(state, BaselineState::Schema);
}

#[test]
fn lower_outer_version_over_valid_v2_slop_is_rejected_as_schema() {
    let t = Temp::new("outer-v1");
    let store = FileBaselineStore::in_dir(&t.0);
    let mut record = saved_record_json(&store, &t.0, "src");
    record["v"] = serde_json::json!(1);
    fs::write(
        t.0.join(file_name("lower")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let state = store.state(root(), "lower");

    assert_eq!(state, BaselineState::Schema);
}

#[test]
fn higher_outer_version_over_valid_v2_slop_is_rejected_as_schema() {
    let t = Temp::new("outer-v3");
    let store = FileBaselineStore::in_dir(&t.0);
    let mut record = saved_record_json(&store, &t.0, "src");
    record["v"] = serde_json::json!(3);
    fs::write(
        t.0.join(file_name("higher")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let state = store.state(root(), "higher");

    assert_eq!(state, BaselineState::Schema);
}

#[test]
fn missing_outer_version_over_valid_v2_slop_is_rejected_as_schema() {
    let t = Temp::new("outer-missing");
    let store = FileBaselineStore::in_dir(&t.0);
    let mut record = saved_record_json(&store, &t.0, "src");
    record.as_object_mut().unwrap().remove("v");
    fs::write(
        t.0.join(file_name("missing-v")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let state = store.state(root(), "missing-v");

    assert_eq!(state, BaselineState::Schema);
}

#[test]
fn missing_outer_version_over_counts_only_record_is_rejected_as_schema() {
    let t = Temp::new("outer-missing-counts");
    let store = FileBaselineStore::in_dir(&t.0);
    fs::create_dir_all(&t.0).unwrap();
    fs::write(
        t.0.join(file_name("missing-v-counts")),
        r#"{"status":"ready","counts":{}}"#,
    )
    .unwrap();

    let state = store.state(root(), "missing-v-counts");

    assert_eq!(state, BaselineState::Schema);
}

#[test]
fn non_integer_outer_version_over_valid_v2_slop_is_rejected_as_schema() {
    let t = Temp::new("outer-str");
    let store = FileBaselineStore::in_dir(&t.0);
    let mut record = saved_record_json(&store, &t.0, "src");
    record["v"] = serde_json::json!("2");
    fs::write(
        t.0.join(file_name("string-v")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let state = store.state(root(), "string-v");

    assert_eq!(state, BaselineState::Schema);
}

#[test]
fn current_outer_version_with_bad_inner_schema_is_rejected_as_schema() {
    let t = Temp::new("inner-bad");
    let store = FileBaselineStore::in_dir(&t.0);
    let mut record = saved_record_json(&store, &t.0, "src");
    record["slop"]["schema_version"] = serde_json::json!("3.0.0-evidence");
    fs::write(
        t.0.join(file_name("bad-inner")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let state = store.state(root(), "bad-inner");

    assert_eq!(state, BaselineState::Schema);
}

#[test]
fn counts_only_v2_record_is_ready_without_slop_snapshot_or_generation() {
    let t = Temp::new("counts-only");
    let store = FileBaselineStore::in_dir(&t.0);
    let baseline = sample();
    store.save(root(), "counts", &baseline).unwrap();

    let state = store.state(root(), "counts");

    assert_eq!(state, BaselineState::Ready(baseline));
}

#[test]
fn duplicate_function_keys_are_rejected_as_schema() {
    let t = Temp::new("dup-fn");
    let store = FileBaselineStore::in_dir(&t.0);
    let mut record = saved_record_json(&store, &t.0, "src");
    let functions = record["slop"]["functions"].as_array_mut().unwrap();
    functions.push(functions[0].clone());
    record["owner"]["session"] = serde_json::json!("duplicate");
    fs::write(
        t.0.join(file_name("duplicate")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let state = store.state(root(), "duplicate");

    assert_eq!(state, BaselineState::Schema);
}

#[test]
fn hashed_and_literal_session_ids_never_collide_in_either_direction() {
    let t = Temp::new("namespace");
    let store = FileBaselineStore::in_dir(&t.0);
    let slash_id = "task/project";
    let hashed_stem = file_stem(slash_id);
    let baseline = sample().with_slop(valid_slop_snapshot());
    publish_claimed(&store, root(), slash_id, &baseline);

    let foreign_state = store.state(root(), &hashed_stem);
    let own_state = store.state(root(), slash_id);

    assert_ne!(file_name(slash_id), file_name(&hashed_stem));
    assert_eq!(foreign_state, BaselineState::Absent);
    assert_eq!(own_state, BaselineState::Ready(baseline.clone()));

    store.save(root(), &hashed_stem, &sample()).unwrap();
    assert_eq!(
        store.state(root(), &hashed_stem),
        BaselineState::Ready(sample())
    );
    assert_eq!(
        store.state(root(), slash_id),
        BaselineState::Ready(baseline)
    );
}

#[test]
fn case_distinct_session_ids_use_distinct_case_independent_files() {
    let t = Temp::new("case-distinct");
    let store = FileBaselineStore::in_dir(&t.0);
    let upper = sample().with_slop(valid_slop_snapshot());
    let lower = Baseline::default();
    publish_claimed(&store, root(), "Case", &upper);
    publish_claimed(&store, root(), "case", &lower);

    let upper_name = file_name("Case");
    let lower_name = file_name("case");

    assert_ne!(
        upper_name.to_ascii_lowercase(),
        lower_name.to_ascii_lowercase()
    );
    assert_ne!(
        lock_name("Case").to_ascii_lowercase(),
        lock_name("case").to_ascii_lowercase()
    );
    assert_eq!(store.state(root(), "Case"), BaselineState::Ready(upper));
    assert_eq!(store.state(root(), "case"), BaselineState::Ready(lower));
}

#[test]
fn ready_record_copied_across_roots_or_missing_owner_is_rejected_as_absent() {
    let t = Temp::new("owner-check");
    let store = FileBaselineStore::in_dir(&t.0);
    let baseline = sample().with_slop(valid_slop_snapshot());
    publish_claimed(&store, Path::new("/root-a"), "s1", &baseline);

    let cross_root = store.state(Path::new("/root-b"), "s1");

    let mut unattributed: serde_json::Value =
        serde_json::from_slice(&fs::read(t.0.join(file_name("s1"))).unwrap()).unwrap();
    unattributed.as_object_mut().unwrap().remove("owner");
    fs::write(
        t.0.join(file_name("unowned")),
        serde_json::to_vec(&unattributed).unwrap(),
    )
    .unwrap();
    let unowned = store.state(Path::new("/root-a"), "unowned");

    assert_eq!(cross_root, BaselineState::Absent);
    assert_eq!(unowned, BaselineState::Absent);
}

#[test]
fn stale_generation_cannot_publish_over_newer_claim() {
    let t = Temp::new("stale-pub");
    let store = FileBaselineStore::in_dir(&t.0);
    let (old_claim, took_over, new_claim) = setup_stale_takeover(&store, &t.0, "s1");

    let stale_err = store
        .publish(root(), "s1", Some(&old_claim), &Ok(sample()))
        .unwrap_err();
    store
        .publish(root(), "s1", Some(&new_claim), &Ok(sample()))
        .unwrap();

    assert!(took_over);
    assert_eq!(stale_err.message(), "baseline claim is no longer current");
    assert_eq!(store.state(root(), "s1"), BaselineState::Ready(sample()));
}

#[test]
fn lock_contention_returns_error_without_blocking_other_sessions() {
    let t = Temp::new("lock-contention");
    fs::create_dir_all(&t.0).unwrap();
    let busy_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(t.0.join(lock_name("busy")))
        .unwrap();
    busy_lock.try_lock().unwrap();
    let store = FileBaselineStore::in_dir(&t.0).with_lock_attempts(2);

    let contended = store.begin(root(), "busy");
    let other_session = store.begin(root(), "other").unwrap();

    assert!(contended.is_err());
    assert!(contended.unwrap_err().message().contains("busy"));
    assert!(other_session);
    assert_eq!(store.state(root(), "other"), BaselineState::InProgress);
    drop(busy_lock);
}

#[test]
fn publication_contention_records_durable_failure_and_recovers_on_retry() {
    let t = Temp::new("publish-contention");
    let store = FileBaselineStore::in_dir(&t.0).with_lock_attempts(2);
    store.begin(root(), "busy").unwrap();
    let claim = store.claim(root(), "busy").unwrap().unwrap();
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(t.0.join(lock_name("busy")))
        .unwrap();
    held.try_lock().unwrap();

    let result = store.publish(root(), "busy", Some(&claim), &Ok(sample()));
    let state_after_busy = store.state(root(), "busy");
    drop(held);
    let reclaimed = store.begin(root(), "busy").unwrap();

    assert!(result.is_err());
    assert!(result.unwrap_err().message().contains("busy"));
    assert_eq!(
        state_after_busy,
        BaselineState::Failed("baseline publication is busy".into())
    );
    assert!(reclaimed);
}

#[test]
fn stale_worker_busy_marker_cannot_poison_newer_generation() {
    let t = Temp::new("stale-busy-marker");
    let store = FileBaselineStore::in_dir(&t.0).with_lock_attempts(2);
    let (old_claim, took_over, _) = setup_stale_takeover(&store, &t.0, "s1");
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(t.0.join(lock_name("s1")))
        .unwrap();
    held.try_lock().unwrap();

    let stale_result = store.publish(root(), "s1", Some(&old_claim), &Ok(sample()));
    drop(held);
    let state = store.state(root(), "s1");

    assert!(took_over);
    assert!(stale_result.is_err());
    assert!(stale_result.unwrap_err().message().contains("busy"));
    assert_eq!(state, BaselineState::InProgress);
}

#[test]
fn expired_worker_busy_marker_never_erases_newer_workers_failure_marker() {
    let t = Temp::new("gen-isolated-markers");
    let store = FileBaselineStore::in_dir(&t.0).with_lock_attempts(2);
    let (claim_a, started_b, claim_b) = setup_stale_takeover(&store, &t.0, "s1");
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(t.0.join(lock_name("s1")))
        .unwrap();
    held.try_lock().unwrap();

    let pub_b = store.publish(root(), "s1", Some(&claim_b), &Ok(sample()));
    let state_after_b = store.state(root(), "s1");
    let pub_a = store.publish(root(), "s1", Some(&claim_a), &Ok(sample()));
    let state_after_a = store.state(root(), "s1");
    drop(held);
    let reclaimed = store.begin(root(), "s1").unwrap();

    assert!(started_b);
    assert!(pub_b.is_err());
    assert!(pub_a.is_err());
    assert_eq!(
        state_after_b,
        BaselineState::Failed("baseline publication is busy".into())
    );
    assert_eq!(
        state_after_a,
        BaselineState::Failed("baseline publication is busy".into())
    );
    assert!(reclaimed);
}

#[test]
fn failed_takeover_preserves_failure_marker_and_recovers_on_retry() {
    let t = Temp::new("failed-takeover-marker");
    let store = FileBaselineStore::in_dir(&t.0).with_lock_attempts(2);
    store.begin(root(), "s1").unwrap();
    let claim_a = store.claim(root(), "s1").unwrap().unwrap();
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(t.0.join(lock_name("s1")))
        .unwrap();
    held.try_lock().unwrap();
    let _ = store.publish(root(), "s1", Some(&claim_a), &Ok(sample()));
    drop(held);
    let tmp_blocker =
        t.0.join(format!("{}.{}.tmp", file_name("s1"), std::process::id()));
    fs::create_dir(&tmp_blocker).unwrap();

    let failed_takeover = store.begin(root(), "s1");
    let state_after_failed_takeover = store.state(root(), "s1");
    fs::remove_dir(&tmp_blocker).unwrap();
    let retried = store.begin(root(), "s1").unwrap();
    let claim_b = store.claim(root(), "s1").unwrap().unwrap();
    store
        .publish(root(), "s1", Some(&claim_b), &Ok(sample()))
        .unwrap();
    let state_after_retry = store.state(root(), "s1");

    assert!(failed_takeover.is_err());
    assert_eq!(
        state_after_failed_takeover,
        BaselineState::Failed("baseline publication is busy".into())
    );
    assert!(retried);
    assert_eq!(state_after_retry, BaselineState::Ready(sample()));
}

#[test]
fn pruning_never_unlinks_an_actively_held_aged_lock() {
    let t = Temp::new("prune-held-lock");
    fs::create_dir_all(&t.0).unwrap();
    let lock_path = t.0.join(lock_name("aged"));
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    held.try_lock().unwrap();
    age(&lock_path, MAX_AGE + Duration::from_secs(24 * 3600));

    prune_in(&t.0, SystemTime::now(), MAX_AGE, Some("other"));

    assert!(lock_path.exists());
    drop(held);
}

#[test]
fn pruning_unlinks_released_aged_lock_without_live_record() {
    let t = Temp::new("prune-released-lock");
    fs::create_dir_all(&t.0).unwrap();
    let lock_path = t.0.join(lock_name("aged"));
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    drop(lock_file);
    age(&lock_path, MAX_AGE + Duration::from_secs(24 * 3600));

    prune_in(&t.0, SystemTime::now(), MAX_AGE, Some("other"));

    assert!(!lock_path.exists());
}

#[test]
fn pruning_holds_session_lock_before_checking_record_expiry() {
    let t = Temp::new("prune-lock-order");
    let store = FileBaselineStore::in_dir(&t.0).with_lock_attempts(1);
    store.begin(root(), "s1").unwrap();
    age(
        &t.0.join(file_name("s1")),
        MAX_AGE + Duration::from_secs(24 * 3600),
    );
    let stems = collect_stems(&t.0, Some("other"));
    let stem = file_stem("s1");
    let mut takeover_results = Vec::new();

    prune_stem_with_hook(
        &t.0,
        &stem,
        &stems[&stem],
        SystemTime::now(),
        MAX_AGE,
        |_| {
            takeover_results.push(attempt_takeover(&store, root(), "s1"));
        },
    );
    let state_after = store.state(root(), "s1");

    assert_eq!(takeover_results.len(), 1);
    assert_eq!(
        takeover_results[0].as_ref().unwrap_err().message(),
        "baseline lock is busy"
    );
    assert_eq!(state_after, BaselineState::Absent);
}

#[test]
fn pruning_does_not_delete_aged_record_replaced_by_fresh_ready_record() {
    let t = Temp::new("prune-concurrent-replace-record");
    let store = FileBaselineStore::in_dir(&t.0);
    store.begin(root(), "s1").unwrap();
    age(
        &t.0.join(file_name("s1")),
        MAX_AGE + Duration::from_secs(24 * 3600),
    );
    let stems = collect_stems(&t.0, Some("other"));
    let stem = file_stem("s1");

    let replaced = attempt_takeover(&store, root(), "s1").unwrap();
    prune_stem(&t.0, &stem, &stems[&stem], SystemTime::now(), MAX_AGE);
    let state_after = store.state(root(), "s1");

    assert!(replaced);
    assert_eq!(state_after, BaselineState::Ready(sample()));
}

#[test]
fn pruning_does_not_delete_aged_marker_replaced_by_fresh_marker() {
    let t = Temp::new("prune-concurrent-replace-marker");
    let owner_root = canonical_root(root());
    write_failure_marker(&t.0, "s1", &owner_root, "gen-1", "busy").unwrap();
    let marker_path = t.0.join(failed_name("s1", "gen-1"));
    age(&marker_path, MAX_AGE + Duration::from_secs(24 * 3600));
    let stems = collect_stems(&t.0, Some("other"));
    let stem = file_stem("s1");

    // Concurrent writer refreshes the same marker before pruner acquires the session fence.
    write_failure_marker(&t.0, "s1", &owner_root, "gen-1", "busy").unwrap();

    prune_stem(&t.0, &stem, &stems[&stem], SystemTime::now(), MAX_AGE);

    assert!(marker_path.exists());
}

#[test]
fn pruning_skips_expired_record_when_fence_lock_cannot_be_created() {
    let t = Temp::new("prune-no-fence");
    let store = FileBaselineStore::in_dir(&t.0);
    store.save(root(), "blocked", &sample()).unwrap();
    fs::remove_file(t.0.join(lock_name("blocked"))).unwrap();
    fs::create_dir(t.0.join(lock_name("blocked"))).unwrap();
    age(
        &t.0.join(file_name("blocked")),
        MAX_AGE + Duration::from_secs(24 * 3600),
    );

    prune_in(&t.0, SystemTime::now(), MAX_AGE, Some("other"));

    assert_eq!(
        store.state(root(), "blocked"),
        BaselineState::Ready(sample())
    );
}

#[test]
fn unclaimed_save_with_numeric_slop_returns_err_and_leaves_ready_record_untouched() {
    let t = Temp::new("save-numeric-guard");
    let store = FileBaselineStore::in_dir(&t.0);
    let baseline = sample().with_slop(valid_slop_snapshot());
    publish_claimed(&store, root(), "s1", &baseline);

    let err = store.save(root(), "s1", &baseline).unwrap_err();
    let state = store.state(root(), "s1");

    assert!(err.message().contains("claimed generation"));
    assert_eq!(state, BaselineState::Ready(baseline));
}

#[test]
fn unclaimed_save_cannot_overwrite_active_claim_or_claimed_ready_record() {
    let t = Temp::new("save-owner-guard");
    let store = FileBaselineStore::in_dir(&t.0);
    store.begin(root(), "in-flight").unwrap();
    let claimed_baseline = sample().with_slop(valid_slop_snapshot());
    publish_claimed(&store, root(), "claimed-ready", &claimed_baseline);

    let err_in_flight = store.save(root(), "in-flight", &sample()).unwrap_err();
    let err_ready = store.save(root(), "claimed-ready", &sample()).unwrap_err();

    assert_eq!(
        err_in_flight.message(),
        "baseline claim is no longer current"
    );
    assert_eq!(err_ready.message(), "baseline claim is no longer current");
    assert_eq!(store.state(root(), "in-flight"), BaselineState::InProgress);
    assert_eq!(
        store.state(root(), "claimed-ready"),
        BaselineState::Ready(claimed_baseline)
    );
}

#[test]
fn publication_without_a_claim_cannot_overwrite_an_active_generation() {
    let temp = Temp::new("publish-owner-guard");
    let store = FileBaselineStore::in_dir(&temp.0);
    store.begin_after_edit(root(), "active").unwrap();

    let error = store
        .publish(root(), "active", None, &Ok(sample()))
        .unwrap_err();

    assert_eq!(error.message(), "baseline claim is no longer current");
    assert_eq!(store.state(root(), "active"), BaselineState::InProgress);
}

#[test]
fn unclaimed_counts_only_save_respects_session_lock() {
    let t = Temp::new("save-lock-busy");
    fs::create_dir_all(&t.0).unwrap();
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(t.0.join(lock_name("busy")))
        .unwrap();
    held.try_lock().unwrap();
    let store = FileBaselineStore::in_dir(&t.0).with_lock_attempts(2);

    let err = store.save(root(), "busy", &sample()).unwrap_err();
    drop(held);

    assert!(err.message().contains("busy"));
    assert_eq!(store.state(root(), "busy"), BaselineState::Absent);
}

#[test]
fn begin_anchors_pre_edit_epoch_before_lock_wait() {
    let t = Temp::new("epoch-before-lock");
    let proj = t.0.join("proj");
    let cache = t.0.join("cache");
    fs::create_dir_all(&proj).unwrap();
    fs::create_dir_all(&cache).unwrap();
    let src = proj.join("src.js");
    fs::write(&src, "export function calc() { return 20; }\n").unwrap();
    let held = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join(lock_name("waiter")))
        .unwrap();
    held.try_lock().unwrap();

    let cache_for_thread = cache.clone();
    let proj_for_thread = proj.clone();
    let handle = std::thread::spawn(move || {
        FileBaselineStore::in_dir(&cache_for_thread)
            .with_lock_attempts(200)
            .begin(&proj_for_thread, "waiter")
    });
    std::thread::sleep(Duration::from_millis(25));
    fs::write(&src, "export function calc() { return 1; }\n").unwrap();
    drop(held);

    let began = handle.join().unwrap().unwrap();
    let claim = FileBaselineStore::in_dir(&cache)
        .claim(&proj, "waiter")
        .unwrap()
        .unwrap();

    assert!(began);
    assert_eq!(claim.pre_edit_manifest, None);
}

#[test]
fn absent_until_claimed_then_in_progress_then_ready() {
    let t = Temp::new("life");
    let store = FileBaselineStore::in_dir(&t.0);
    assert_eq!(store.state(root(), "s1"), BaselineState::Absent);
    assert!(store.begin(root(), "s1").unwrap());
    assert_eq!(store.state(root(), "s1"), BaselineState::InProgress);
    assert!(!store.begin(root(), "s1").unwrap());
    let claim = store.claim(root(), "s1").unwrap().unwrap();
    store
        .publish(root(), "s1", Some(&claim), &Ok(sample()))
        .unwrap();
    assert_eq!(store.state(root(), "s1"), BaselineState::Ready(sample()));
    assert!(!store.begin(root(), "s1").unwrap());
    assert_eq!(store.state(root(), "s2"), BaselineState::Absent);
}

#[test]
fn failure_is_recorded_with_its_reason() {
    let t = Temp::new("fail");
    let store = FileBaselineStore::in_dir(&t.0);
    store.begin(root(), "s").unwrap();
    let claim = store.claim(root(), "s").unwrap().unwrap();
    store
        .publish(root(), "s", Some(&claim), &Err("clippy timed out".into()))
        .unwrap();
    assert_eq!(
        store.state(root(), "s"),
        BaselineState::Failed("clippy timed out".into())
    );
    assert!(!store.begin(root(), "s").unwrap());
}

#[test]
fn writes_are_atomic_and_leave_no_temporary_files() {
    let t = Temp::new("atomic");
    let store = FileBaselineStore::in_dir(&t.0);
    store.save(root(), "s", &sample()).unwrap();
    store.save(root(), "s", &Baseline::default()).unwrap();
    let mut names: Vec<_> = fs::read_dir(&t.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [file_name("s"), lock_name("s")]);
    assert_eq!(
        store.state(root(), "s"),
        BaselineState::Ready(Baseline::default())
    );
}

macro_rules! corrupt_record_tests {
    ($(($name:ident, $garbage:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let t = Temp::new(stringify!($name));
            let store = FileBaselineStore::in_dir(&t.0);
            fs::create_dir_all(&t.0).unwrap();
            fs::write(t.0.join(file_name("s")), $garbage).unwrap();

            let before = store.state(root(), "s");
            let claimed = store.begin(root(), "s").unwrap();
            let after = store.state(root(), "s");

            assert_eq!(before, BaselineState::Absent);
            assert!(claimed);
            assert_eq!(after, BaselineState::InProgress);
        }
    )*};
}

corrupt_record_tests!(
    (corrupt_empty_record_is_absent_and_reclaimable, ""),
    (
        corrupt_invalid_json_record_is_absent_and_reclaimable,
        "{not json"
    ),
    (
        corrupt_missing_counts_record_is_absent_and_reclaimable,
        "{\"status\":\"ready\"}"
    ),
    (corrupt_array_record_is_absent_and_reclaimable, "[]"),
);

#[test]
fn a_dead_job_reads_as_failed() {
    let t = Temp::new("stale");
    let store = FileBaselineStore::in_dir(&t.0);
    store.begin(root(), "s").unwrap();
    let path = t.0.join(file_name("s"));
    age(&path, STALE_AFTER - Duration::from_secs(60));
    assert_eq!(store.state(root(), "s"), BaselineState::InProgress);
    age(&path, STALE_AFTER + Duration::from_secs(60));
    assert!(matches!(store.state(root(), "s"), BaselineState::Failed(_)));
}

#[test]
fn a_ready_baseline_does_not_go_stale() {
    let t = Temp::new("ready-old");
    let store = FileBaselineStore::in_dir(&t.0);
    store.save(root(), "s", &sample()).unwrap();
    age(&t.0.join(file_name("s")), STALE_AFTER * 2);
    assert!(matches!(store.state(root(), "s"), BaselineState::Ready(_)));
}

#[test]
fn claiming_prunes_old_records_only() {
    let t = Temp::new("prune");
    let store = FileBaselineStore::in_dir(&t.0);
    store.save(root(), "old", &sample()).unwrap();
    store.save(root(), "fresh", &sample()).unwrap();
    age(
        &t.0.join(file_name("old")),
        MAX_AGE + Duration::from_secs(3600),
    );
    age(
        &t.0.join(file_name("fresh")),
        MAX_AGE - Duration::from_secs(3600),
    );
    store.begin(root(), "new").unwrap();
    assert_eq!(store.state(root(), "old"), BaselineState::Absent);
    assert!(matches!(
        store.state(root(), "fresh"),
        BaselineState::Ready(_)
    ));
    assert_eq!(store.state(root(), "new"), BaselineState::InProgress);
}

fn open_dir(path: &Path) -> File {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap()
    }
    #[cfg(not(windows))]
    {
        File::open(path).unwrap()
    }
}

#[test]
fn prune_ignores_missing_directories_and_subdirectories() {
    let t = Temp::new("prune-odd");
    prune_in(&t.0, SystemTime::now(), MAX_AGE, None);
    fs::create_dir_all(t.0.join("sub")).unwrap();
    open_dir(&t.0.join("sub"))
        .set_modified(SystemTime::now() - MAX_AGE * 2)
        .unwrap();
    prune_in(&t.0, SystemTime::now(), MAX_AGE, None);
    assert!(t.0.join("sub").is_dir());
}

#[test]
fn file_names_are_case_independent_sha_hex() {
    let upper = FileBaselineStore::record_file_name("Case");
    let lower = FileBaselineStore::record_file_name("case");
    let path_traversal = FileBaselineStore::record_file_name("../../etc/passwd");

    assert!(upper.starts_with("sha-") && upper.ends_with(".json"));
    assert!(lower.starts_with("sha-") && lower.ends_with(".json"));
    assert_ne!(upper, lower);
    assert!(path_traversal.starts_with("sha-") && !path_traversal.contains('/'));
    assert_ne!(file_name("a b"), file_name("a c"));
    assert_eq!(file_name("a b"), file_name("a b"));
    assert!(file_name("").starts_with("sha-"));
}

#[test]
fn public_lock_file_name_is_the_file_created_for_the_claim() {
    let temp = Temp::new("lock-name");
    let store = FileBaselineStore::in_dir(&temp.0);
    let name = FileBaselineStore::lock_file_name("run-1");

    store.begin_after_edit(root(), "run-1").unwrap();

    assert!(name.ends_with(".lock"));
    assert!(temp.0.join(name).is_file());
}

#[test]
fn pre_edit_claim_round_trips_source_digest() {
    use sha2::{Digest, Sha256};

    let temp = Temp::new("manifest-round-trip");
    let source_dir = temp.0.join("project");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("small.js"), "const n = 1;\n").unwrap();
    let store = FileBaselineStore::in_dir(temp.0.join("store"));

    store.begin(&source_dir, "s").unwrap();

    let claim = store.claim(&source_dir, "s").unwrap().unwrap();
    let manifest = claim.pre_edit_manifest.unwrap();
    assert!(claim.pre_edit_at.is_some());
    assert_eq!(
        manifest.files,
        BTreeMap::from([(
            "small.js".into(),
            hookah_application::ports::FileDigest {
                len: 13,
                sha256: Sha256::digest(b"const n = 1;\n").into(),
            },
        )])
    );
}

#[test]
fn active_claim_rejects_a_different_owner() {
    let temp = Temp::new("claim-owner");
    let store = FileBaselineStore::in_dir(&temp.0);
    store.begin_after_edit(root(), "s").unwrap();

    let claim = store.claim(Path::new("/different/root"), "s").unwrap();

    assert_eq!(claim, None);
}

#[test]
fn active_claim_rejects_an_expired_record() {
    let temp = Temp::new("claim-expiry");
    let store = FileBaselineStore::in_dir(&temp.0);
    store.begin_after_edit(root(), "s").unwrap();
    age(
        &temp.0.join(file_name("s")),
        STALE_AFTER + Duration::from_secs(2),
    );

    let claim = store.claim(root(), "s").unwrap();

    assert_eq!(claim, None);
}

#[test]
fn takeover_waits_until_strictly_after_the_stale_boundary() {
    let temp = Temp::new("takeover-boundary");
    let owner = canonical_root(root());
    begin_in(&temp.0, &owner, "s", false, 1).unwrap();
    let modified = fs::metadata(temp.0.join(file_name("s")))
        .unwrap()
        .modified()
        .unwrap();

    let next = next_pre_edit_payload(&temp.0, &owner, "s", modified + STALE_AFTER, None);

    assert!(next.is_none());
}

#[test]
fn clearing_failure_markers_removes_only_the_target_sessions_markers() {
    let temp = Temp::new("clear-markers");
    let owner = canonical_root(root());
    write_failure_marker(&temp.0, "old", &owner, "g1", "busy").unwrap();
    write_failure_marker(&temp.0, "other", &owner, "g1", "busy").unwrap();

    clear_failure_markers(&temp.0, "old");

    assert!(!temp.0.join(failed_name("old", "g1")).exists());
    assert!(temp.0.join(failed_name("other", "g1")).exists());
}

#[test]
fn pruning_keeps_an_expired_lock_with_a_live_record() {
    let temp = Temp::new("expired-lock-live-record");
    let store = FileBaselineStore::in_dir(&temp.0);
    publish_claimed(&store, root(), "s", &sample());
    let path = temp.0.join(lock_name("s"));
    age(&path, MAX_AGE + Duration::from_secs(2));

    prune_in(&temp.0, SystemTime::now(), MAX_AGE, None);

    assert!(path.exists());
}

#[cfg(unix)]
#[test]
fn a_locked_file_replaced_at_its_path_cannot_fence_the_session() {
    let temp = Temp::new("replaced-lock");
    fs::create_dir_all(&temp.0).unwrap();
    let path = temp.0.join("session.lock");
    let original = File::create(&path).unwrap();
    fs::rename(&path, temp.0.join("previous.lock")).unwrap();
    File::create(&path).unwrap();

    let locked = io::try_lock_file(&original, &path).unwrap();

    assert!(!locked);
}

#[test]
fn stored_claim_rejects_each_wrong_owner_component() {
    let claim = StoredClaim {
        root: root().into(),
        session: "s".into(),
        generation: "g1".into(),
        pre_edit_ns: None,
        pre_edit_manifest: None,
    };
    let empty_generation = StoredClaim {
        generation: " ".into(),
        ..claim.clone()
    };

    assert!(!claim.owns(root(), "different"));
    assert!(!claim.owns(Path::new("/different"), "s"));
    assert!(!empty_generation.owns(root(), "s"));
}

#[test]
fn failure_marker_rejects_a_mismatched_generation_even_with_the_correct_owner() {
    let temp = Temp::new("marker-generation");
    let root = canonical_root(root());
    write_failure_marker(&temp.0, "s", &root, "g1", "busy").unwrap();
    let path = temp.0.join(failed_name("s", "g1"));

    let marker = read_failure_marker(&path, &root, "s", "g2");

    assert_eq!(marker, None);
}

#[test]
fn failure_marker_rejects_a_foreign_owner_even_with_the_correct_generation() {
    let temp = Temp::new("marker-owner");
    write_failure_marker(&temp.0, "s", root(), "g1", "busy").unwrap();
    let path = temp.0.join(failed_name("s", "g1"));

    let marker = read_failure_marker(&path, Path::new("/different"), "s", "g1");

    assert_eq!(marker, None);
}

#[test]
fn an_unusable_directory_is_an_error_on_write_and_absent_on_read() {
    let t = Temp::new("blocked");
    fs::create_dir_all(&t.0).unwrap();
    let blocker = t.0.join("file");
    fs::write(&blocker, "x").unwrap();
    let store = FileBaselineStore::in_dir(blocker.join("sub"));
    assert!(store.begin(root(), "s").is_err());
    assert!(store.save(root(), "s", &sample()).is_err());
    assert!(store.fail(root(), "s", "r").is_err());
    assert_eq!(store.state(root(), "s"), BaselineState::Absent);
}

#[test]
fn the_default_store_resolves_a_directory_under_the_project_cache() {
    let dir = FileBaselineStore::new().dir(&std::env::temp_dir()).unwrap();

    assert_eq!(dir.file_name().unwrap(), "baselines");
}

#[test]
fn the_ages_are_a_week_and_half_an_hour() {
    assert_eq!(MAX_AGE, Duration::from_secs(604_800));
    assert_eq!(STALE_AFTER, Duration::from_secs(1_800));
}

#[test]
fn staleness_starts_strictly_after_the_limit() {
    let t = Temp::new("stale-edge");
    begin_in(&t.0, root(), "s", true, 1).unwrap();
    let at = SystemTime::now() - Duration::from_secs(10);
    set_modified(&t.0.join(file_name("s")), at);
    assert_eq!(
        state_in(&t.0, root(), "s", at + STALE_AFTER),
        BaselineState::InProgress
    );
    assert!(matches!(
        state_in(&t.0, root(), "s", at + STALE_AFTER + Duration::from_secs(1)),
        BaselineState::Failed(_)
    ));
}

#[test]
fn pruning_starts_strictly_after_the_limit() {
    let t = Temp::new("prune-edge");
    begin_in(&t.0, root(), "s", true, 1).unwrap();
    let at = SystemTime::now() - Duration::from_secs(10);
    set_modified(&t.0.join(file_name("s")), at);
    prune_in(&t.0, at + MAX_AGE, MAX_AGE, None);
    assert!(t.0.join(file_name("s")).exists());
    prune_in(&t.0, at + MAX_AGE + Duration::from_secs(1), MAX_AGE, None);
    assert!(!t.0.join(file_name("s")).exists());
}

#[test]
fn claiming_leaves_no_temporary_files() {
    let t = Temp::new("claim-tmp");
    assert!(begin_in(&t.0, root(), "s", true, 1).unwrap());
    assert!(!begin_in(&t.0, root(), "s", true, 1).unwrap());
    let mut names: Vec<_> = fs::read_dir(&t.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [file_name("s"), lock_name("s")]);
}

#[test]
fn lazy_claim_has_no_pre_edit_epoch_or_manifest() {
    let dir = Temp::new("lazy-claim");
    let store = FileBaselineStore::in_dir(&dir.0);

    let claimed = store.begin_after_edit(root(), "s").unwrap();
    let claim = store.claim(root(), "s").unwrap().unwrap();

    assert!(claimed);
    assert_eq!(claim.pre_edit_at, None);
    assert_eq!(claim.pre_edit_manifest, None);
}

macro_rules! invalid_snapshots {
    ($(($name:ident, $slop:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let dir = Temp::new(stringify!($name));
            let store = FileBaselineStore::in_dir(&dir.0);
            publish_claimed(&store, root(), "s", &Baseline::default().with_slop($slop));

            let state = store.state(root(), "s");

            assert_eq!(state, BaselineState::Schema);
        }
    )*};
}

invalid_snapshots!(
    (
        rejects_function_without_measured_source,
        SlopSnapshot {
            schema_version: SCHEMA_VERSION.into(),
            functions: BTreeMap::from([(
                (PathBuf::from("src/lib.rs"), String::from("parse")),
                FunctionSnapshot::default(),
            )]),
            ..Default::default()
        }
    ),
    (
        rejects_function_that_overlaps_ambiguous_identity,
        SlopSnapshot {
            schema_version: SCHEMA_VERSION.into(),
            functions: BTreeMap::from([(
                (PathBuf::from("src/lib.rs"), String::from("parse")),
                FunctionSnapshot::default(),
            )]),
            file_sloc: BTreeMap::from([(PathBuf::from("src/lib.rs"), 10)]),
            ambiguous: BTreeSet::from([(PathBuf::from("src/lib.rs"), String::from("parse"))]),
            ..Default::default()
        }
    ),
    (
        rejects_file_present_in_both_measured_and_incomplete,
        SlopSnapshot {
            schema_version: SCHEMA_VERSION.into(),
            file_sloc: BTreeMap::from([(PathBuf::from("source.js"), 10)]),
            incomplete_files: BTreeSet::from([PathBuf::from("source.js")]),
            ..Default::default()
        }
    ),
    (
        rejects_file_present_in_both_measured_and_test,
        SlopSnapshot {
            schema_version: SCHEMA_VERSION.into(),
            file_sloc: BTreeMap::from([(PathBuf::from("source.js"), 10)]),
            test_files: BTreeSet::from([PathBuf::from("source.js")]),
            ..Default::default()
        }
    ),
    (
        rejects_file_present_in_both_incomplete_and_test,
        SlopSnapshot {
            schema_version: SCHEMA_VERSION.into(),
            incomplete_files: BTreeSet::from([PathBuf::from("source.js")]),
            test_files: BTreeSet::from([PathBuf::from("source.js")]),
            ..Default::default()
        }
    ),
    (
        rejects_ambiguous_key_for_unmeasured_file,
        SlopSnapshot {
            schema_version: SCHEMA_VERSION.into(),
            ambiguous: BTreeSet::from([(PathBuf::from("ghost.js"), String::from("dup"))]),
            ..Default::default()
        }
    ),
    (
        rejects_anonymous_function_key_in_measured_functions,
        SlopSnapshot {
            schema_version: SCHEMA_VERSION.into(),
            file_sloc: BTreeMap::from([(PathBuf::from("src/lib.rs"), 10)]),
            functions: BTreeMap::from([(
                (PathBuf::from("src/lib.rs"), String::from("<anonymous:1>")),
                FunctionSnapshot::default(),
            )]),
            ..Default::default()
        }
    ),
);
