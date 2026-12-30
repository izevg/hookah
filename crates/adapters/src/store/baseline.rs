//! `BaselineStore` on disk.
//!
//! One JSON file per (project, session): `<project cache dir>/baselines/sha-<sha256>.json`, where
//! the project cache dir is [`project_cache_dir`] and `sha-<sha256>` is derived from the exact
//! raw UTF-8 bytes of the session ID so case-distinct IDs never collide on case-insensitive
//! filesystems.
//!
//! - A per-session lock (`sha-<sha256>.lock`) fences claims and publications so distinct sessions
//!   never block each other and an expired worker cannot replace a new claim. Held lock files are
//!   never unlinked during pruning.
//! - Every record carries ownership provenance (`root`, `session`, and `generation`), verified on
//!   read so records can never bleed across sessions or roots and numeric slop snapshots require
//!   non-empty publication generation provenance.
//! - Pre-edit claims capture a capture-window-verified content-digest manifest of eligible files
//!   so delayed workers verify the exact bytes analyzed rather than trusting filesystem timestamps.
//! - Results are written to a temporary file and renamed over the record, so a reader never sees
//!   half a file. Publication contention writes a generation-bound failure marker so a session
//!   never stays silently `in_progress` after a worker exits.
//! - A file that cannot be read or parsed counts as absent (and may be claimed again).
//! - An `in_progress` record older than [`STALE_AFTER`] belongs to a job that died; it reads as
//!   failed.
//! - Unheld records older than [`MAX_AGE`] are deleted whenever a baseline is claimed.

mod io;
mod record;
mod snapshot;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hookah_application::error::PortError;
use hookah_application::ports::{BaselineClaim, BaselineState, BaselineStore};
use hookah_domain::finding::baseline::Baseline;
use hookah_domain::finding::fingerprint::Fingerprint;
use hookah_domain::light::parse_check_kind;

use super::cache_dir::project_cache_dir;
use io::{clear_failure_markers, lock, prune_in, write_failure_marker, write_record};
use record::{
    CURRENT_VERSION, ReadRecord, Record, RecordOwner, StoredClaim, canonical_root, encode_manifest,
    failed_name, file_name, lock_name, read_failure_marker, read_record,
};
use snapshot::StoredSlopSnapshot;

/// Records older than this are pruned.
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// An `in_progress` record older than this is a dead job.
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 60);
const LOCK_ATTEMPTS: usize = 40;

/// Stores baselines as files in the project cache directory.
#[derive(Debug, Clone, Default)]
pub struct FileBaselineStore {
    /// Use this directory for every project instead of the cache directory (tests).
    fixed: Option<PathBuf>,
    /// Override lock retry count (tests).
    lock_attempts: Option<usize>,
}

impl FileBaselineStore {
    /// A store under [`project_cache_dir`].
    pub fn new() -> Self {
        Self::default()
    }

    /// A store that keeps its files directly in `dir`, whatever the project root.
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            fixed: Some(dir.into()),
            lock_attempts: None,
        }
    }

    /// Overrides the bounded lock retry count (useful for contention tests).
    #[must_use]
    pub fn with_lock_attempts(mut self, attempts: usize) -> Self {
        self.lock_attempts = Some(attempts.max(1));
        self
    }

    /// Case-independent record filename (`sha-<hex>.json`) for `session`.
    pub fn record_file_name(session: &str) -> String {
        file_name(session)
    }

    /// Case-independent lock filename (`sha-<hex>.lock`) for `session`.
    pub fn lock_file_name(session: &str) -> String {
        lock_name(session)
    }

    fn dir(&self, root: &Path) -> Result<PathBuf, PortError> {
        match &self.fixed {
            Some(dir) => Ok(dir.clone()),
            None => Ok(project_cache_dir(root)?.join("baselines")),
        }
    }

    fn lock_attempts(&self) -> usize {
        self.lock_attempts.unwrap_or(LOCK_ATTEMPTS)
    }
}

impl BaselineStore for FileBaselineStore {
    fn state(&self, root: &Path, session: &str) -> BaselineState {
        match self.dir(root) {
            Ok(dir) => state_in(&dir, root, session, SystemTime::now()),
            Err(_) => BaselineState::Absent,
        }
    }

    fn begin(&self, root: &Path, session: &str) -> Result<bool, PortError> {
        begin_in(&self.dir(root)?, root, session, true, self.lock_attempts())
    }

    fn begin_after_edit(&self, root: &Path, session: &str) -> Result<bool, PortError> {
        begin_in(&self.dir(root)?, root, session, false, self.lock_attempts())
    }

    fn claim(&self, root: &Path, session: &str) -> Result<Option<BaselineClaim>, PortError> {
        let dir = self.dir(root)?;
        Ok(active_claim(&dir, &canonical_root(root), session))
    }

    fn publish(
        &self,
        root: &Path,
        session: &str,
        claim: Option<&BaselineClaim>,
        result: &Result<Baseline, String>,
    ) -> Result<(), PortError> {
        if claim.is_none() && result.as_ref().is_ok_and(|b| b.slop().is_some()) {
            return Err(PortError::new(
                "numeric slop snapshot requires a claimed generation",
            ));
        }
        let dir = self.dir(root)?;
        let owner_root = canonical_root(root);
        let Some(_lock) = lock(&dir, session, self.lock_attempts())? else {
            record_publish_busy(&dir, session, &owner_root, claim);
            return Err(PortError::new("baseline publication is busy"));
        };
        if !claim_owns_slot(&dir, &owner_root, session, claim) {
            return Err(PortError::new("baseline claim is no longer current"));
        }
        let owner = RecordOwner {
            root: owner_root,
            session: session.to_string(),
            generation: claim.map(|claim| claim.generation.clone()),
        };
        write_outcome(&dir, session, owner, result)
    }

    fn save(&self, root: &Path, session: &str, baseline: &Baseline) -> Result<(), PortError> {
        self.write_unclaimed(root, session, &Ok(baseline.clone()))
    }

    fn fail(&self, root: &Path, session: &str, reason: &str) -> Result<(), PortError> {
        self.write_unclaimed(root, session, &Err(reason.to_string()))
    }
}

impl FileBaselineStore {
    fn write_unclaimed(
        &self,
        root: &Path,
        session: &str,
        result: &Result<Baseline, String>,
    ) -> Result<(), PortError> {
        if result.as_ref().is_ok_and(|b| b.slop().is_some()) {
            return Err(PortError::new(
                "numeric slop snapshot requires a claimed generation",
            ));
        }
        let dir = self.dir(root)?;
        let owner_root = canonical_root(root);
        let Some(_lock) = lock(&dir, session, self.lock_attempts())? else {
            return Err(PortError::new("baseline publication is busy"));
        };
        if !unclaimed_can_write(&dir, &owner_root, session) {
            return Err(PortError::new("baseline claim is no longer current"));
        }
        let owner = RecordOwner {
            root: owner_root,
            session: session.to_string(),
            generation: None,
        };
        write_outcome(&dir, session, owner, result)
    }
}

fn unclaimed_can_write(dir: &Path, owner_root: &Path, session: &str) -> bool {
    match read_record(&dir.join(file_name(session))) {
        None => true,
        Some(ReadRecord::Schema) => false,
        Some(ReadRecord::Current(record, _)) => {
            if !record.owns(owner_root, session) {
                return true;
            }
            match *record {
                Record::InProgress { .. } => false,
                Record::Ready { owner, .. } | Record::Failed { owner, .. } => !owner
                    .as_ref()
                    .is_some_and(RecordOwner::has_valid_generation),
            }
        }
    }
}

fn record_publish_busy(
    dir: &Path,
    session: &str,
    owner_root: &Path,
    claim: Option<&BaselineClaim>,
) {
    if let Some(claim) = claim {
        let _ = write_failure_marker(
            dir,
            session,
            owner_root,
            &claim.generation,
            "baseline publication is busy",
        );
    }
}

fn claim_owns_slot(
    dir: &Path,
    owner_root: &Path,
    session: &str,
    claim: Option<&BaselineClaim>,
) -> bool {
    match claim {
        Some(claim) => active_claim(dir, owner_root, session).as_ref() == Some(claim),
        None => match read_record(&dir.join(file_name(session))) {
            None => true,
            Some(ReadRecord::Current(record, _)) => !record.owns(owner_root, session),
            Some(ReadRecord::Schema) => false,
        },
    }
}

fn write_outcome(
    dir: &Path,
    session: &str,
    owner: RecordOwner,
    result: &Result<Baseline, String>,
) -> Result<(), PortError> {
    let record = match result {
        Ok(baseline) => Record::Ready {
            v: CURRENT_VERSION,
            owner: Some(owner),
            counts: baseline
                .counts()
                .map(|(f, c)| (f.as_str().to_string(), c))
                .collect(),
            slop: baseline
                .slop()
                .map(|s| Box::new(StoredSlopSnapshot::from(s))),
            uncovered_kinds: baseline
                .uncovered_kinds()
                .map(|kind| kind.name().to_owned())
                .collect(),
        },
        Err(reason) => Record::Failed {
            v: CURRENT_VERSION,
            owner: Some(owner),
            reason: reason.clone(),
        },
    };
    write_record(dir, session, &record)?;
    clear_failure_markers(dir, session);
    Ok(())
}

fn state_in(dir: &Path, root: &Path, session: &str, now: SystemTime) -> BaselineState {
    let owner_root = canonical_root(root);
    let (record, modified) = match read_record(&dir.join(file_name(session))) {
        Some(ReadRecord::Current(record, modified)) => (record, modified),
        Some(ReadRecord::Schema) => return BaselineState::Schema,
        None => return BaselineState::Absent,
    };
    if !record.owns(&owner_root, session) {
        return BaselineState::Absent;
    }
    if let Record::Ready {
        owner,
        slop: Some(_),
        ..
    } = record.as_ref()
        && !owner
            .as_ref()
            .is_some_and(RecordOwner::has_valid_generation)
    {
        return BaselineState::Schema;
    }
    decode_record(dir, &owner_root, session, *record, modified, now)
}

fn decode_record(
    dir: &Path,
    owner_root: &Path,
    session: &str,
    record: Record,
    modified: SystemTime,
    now: SystemTime,
) -> BaselineState {
    match record {
        Record::InProgress { claim, .. } => {
            if let Some(claim) = claim
                && let Some(reason) = read_failure_marker(
                    &dir.join(failed_name(session, &claim.generation)),
                    owner_root,
                    session,
                    &claim.generation,
                )
            {
                return BaselineState::Failed(reason);
            }
            if now.duration_since(modified).unwrap_or_default() > STALE_AFTER {
                BaselineState::Failed("the baseline job did not finish".into())
            } else {
                BaselineState::InProgress
            }
        }
        Record::Failed { reason, .. } => BaselineState::Failed(reason),
        Record::Ready {
            counts,
            slop,
            uncovered_kinds,
            ..
        } => {
            let baseline = Baseline::from_counts(
                counts
                    .into_iter()
                    .map(|(f, c)| (Fingerprint::from_stored(f), c)),
            )
            .with_uncovered_kinds(
                uncovered_kinds
                    .iter()
                    .filter_map(|name| parse_check_kind(name)),
            );
            BaselineState::Ready(match slop {
                Some(slop) => baseline.with_slop((*slop).into()),
                None => baseline,
            })
        }
    }
}

fn active_claim(dir: &Path, owner_root: &Path, session: &str) -> Option<BaselineClaim> {
    let ReadRecord::Current(record, modified) = read_record(&dir.join(file_name(session)))? else {
        return None;
    };
    match *record {
        Record::InProgress {
            claim: Some(claim), ..
        } if claim.owns(owner_root, session)
            && SystemTime::now()
                .duration_since(modified)
                .unwrap_or_default()
                <= STALE_AFTER =>
        {
            Some(claim.read())
        }
        _ => None,
    }
}

fn begin_in(
    dir: &Path,
    root: &Path,
    session: &str,
    pre_edit: bool,
    attempts: usize,
) -> Result<bool, PortError> {
    let owner_root = canonical_root(root);
    let root_id = pre_edit.then(|| hookah_slop::directory_identity(&owner_root));
    let claim_time = SystemTime::now();
    let capture = root_id.map(|id| (claim_time, id));
    let Some(_lock) = lock(dir, session, attempts)? else {
        return Err(PortError::new("baseline lock is busy"));
    };
    let now = SystemTime::now();
    prune_in(dir, now, MAX_AGE, Some(session));
    let Some((pre_edit_ns, pre_edit_manifest)) =
        next_pre_edit_payload(dir, &owner_root, session, now, capture)
    else {
        return Ok(false);
    };
    let elapsed = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let claim = StoredClaim {
        root: owner_root,
        session: session.into(),
        generation: format!("{}-{}", std::process::id(), elapsed.as_nanos()),
        pre_edit_ns,
        pre_edit_manifest,
    };
    let record = Record::InProgress {
        v: CURRENT_VERSION,
        claim: Some(claim),
    };
    write_record(dir, session, &record)?;
    clear_failure_markers(dir, session);
    Ok(true)
}

type PreEditAnchor = (SystemTime, Option<hookah_slop::DirectoryIdentity>);
type PreEditPayload = (
    Option<u64>,
    Option<std::collections::BTreeMap<String, record::StoredFileDigest>>,
);

fn next_pre_edit_payload(
    dir: &Path,
    owner_root: &Path,
    session: &str,
    now: SystemTime,
    capture: Option<PreEditAnchor>,
) -> Option<PreEditPayload> {
    match read_record(&dir.join(file_name(session))) {
        Some(ReadRecord::Current(record, modified)) => {
            if !record.owns(owner_root, session) {
                return Some(capture_pre_edit(owner_root, capture));
            }
            let Record::InProgress {
                claim: Some(claim), ..
            } = *record
            else {
                return None;
            };
            let expired = now.duration_since(modified).unwrap_or_default() > STALE_AFTER;
            let failed = read_failure_marker(
                &dir.join(failed_name(session, &claim.generation)),
                owner_root,
                session,
                &claim.generation,
            )
            .is_some();
            (expired || failed).then_some((claim.pre_edit_ns, claim.pre_edit_manifest))
        }
        Some(ReadRecord::Schema) => None,
        None => Some(capture_pre_edit(owner_root, capture)),
    }
}

fn capture_pre_edit(root: &Path, capture: Option<PreEditAnchor>) -> PreEditPayload {
    let Some((at, root_identity)) = capture else {
        return (None, None);
    };
    let timestamp = at
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok());
    let manifest = root_identity
        .and_then(|id| hookah_slop::capture_pre_edit_manifest_with_identity(root, at, id))
        .map(|m| encode_manifest(&m));
    (timestamp, manifest)
}
