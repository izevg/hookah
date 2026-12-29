//! `BaselineStore` on disk.
//!
//! One JSON file per (project, session): `<project cache dir>/baselines/<stem>.json`, where
//! the project cache dir is [`project_cache_dir`] and `<stem>` separates safe literal ids
//! (`id-<session>`) from hashed ids (`sha-<sha256>`).
//!
//! - A per-session lock (`<stem>.lock`) fences claims and publications so distinct sessions never
//!   block each other and an expired worker cannot replace a new claim.
//! - Every record carries ownership provenance (`root`, `session`, and `generation`), verified on
//!   read so records can never bleed across sessions or roots.
//! - Pre-edit claims capture a content-digest manifest of eligible files so delayed workers verify
//!   the exact bytes analyzed rather than trusting filesystem timestamps.
//! - Results are written to a temporary file and renamed over the record, so a reader never sees
//!   half a file.
//! - A file that cannot be read or parsed counts as absent (and may be claimed again).
//! - An `in_progress` record older than [`STALE_AFTER`] belongs to a job that died; it reads as
//!   failed.
//! - Records older than [`MAX_AGE`] are deleted whenever a baseline is claimed.

mod record;
mod snapshot;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hookah_application::error::PortError;
use hookah_application::ports::{BaselineClaim, BaselineState, BaselineStore};
use hookah_domain::finding::baseline::Baseline;
use hookah_domain::finding::fingerprint::Fingerprint;

use super::cache_dir::project_cache_dir;
use record::{
    CURRENT_VERSION, ReadRecord, Record, RecordOwner, StoredClaim, canonical_root, encode_manifest,
    file_name, lock_name, read_record,
};
use snapshot::StoredSlopSnapshot;

/// Records older than this are pruned.
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// An `in_progress` record older than this is a dead job.
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 60);
const BEGIN_LOCK_ATTEMPTS: usize = 20;
const PUBLISH_LOCK_ATTEMPTS: usize = 40;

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

    fn dir(&self, root: &Path) -> Result<PathBuf, PortError> {
        match &self.fixed {
            Some(dir) => Ok(dir.clone()),
            None => Ok(project_cache_dir(root)?.join("baselines")),
        }
    }

    fn begin_attempts(&self) -> usize {
        self.lock_attempts.unwrap_or(BEGIN_LOCK_ATTEMPTS)
    }

    fn publish_attempts(&self) -> usize {
        self.lock_attempts.unwrap_or(PUBLISH_LOCK_ATTEMPTS)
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
        begin_in(&self.dir(root)?, root, session, true, self.begin_attempts())
    }

    fn begin_after_edit(&self, root: &Path, session: &str) -> Result<bool, PortError> {
        begin_in(
            &self.dir(root)?,
            root,
            session,
            false,
            self.begin_attempts(),
        )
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
        let dir = self.dir(root)?;
        let owner_root = canonical_root(root);
        let _lock = lock(&dir, session, self.publish_attempts())?
            .ok_or_else(|| PortError::new("baseline publication is busy"))?;
        let current = active_claim(&dir, &owner_root, session);
        let path = dir.join(file_name(session));
        let owns_slot = match claim {
            Some(claim) => current.as_ref() == Some(claim),
            None => match read_record(&path) {
                None => true,
                Some(ReadRecord::Current(record, _)) => !record.owns(&owner_root, session),
                Some(ReadRecord::Schema) => false,
            },
        };
        if !owns_slot {
            return Err(PortError::new("baseline claim is no longer current"));
        }
        let owner = RecordOwner {
            root: owner_root,
            session: session.to_string(),
            generation: claim.map(|claim| claim.generation.clone()),
        };
        match result {
            Ok(baseline) => write_ready(&dir, session, owner, baseline),
            Err(reason) => write_failed(&dir, session, owner, reason),
        }
    }

    fn save(&self, root: &Path, session: &str, baseline: &Baseline) -> Result<(), PortError> {
        let owner = RecordOwner {
            root: canonical_root(root),
            session: session.to_string(),
            generation: None,
        };
        write_ready(&self.dir(root)?, session, owner, baseline)
    }

    fn fail(&self, root: &Path, session: &str, reason: &str) -> Result<(), PortError> {
        let owner = RecordOwner {
            root: canonical_root(root),
            session: session.to_string(),
            generation: None,
        };
        write_failed(&self.dir(root)?, session, owner, reason)
    }
}

fn write_ready(
    dir: &Path,
    session: &str,
    owner: RecordOwner,
    baseline: &Baseline,
) -> Result<(), PortError> {
    let counts = baseline
        .counts()
        .map(|(f, c)| (f.as_str().to_string(), c))
        .collect();
    write_in(
        dir,
        session,
        &Record::Ready {
            v: CURRENT_VERSION,
            owner: Some(owner),
            counts,
            slop: baseline.slop().map(StoredSlopSnapshot::from),
        },
    )
}

fn write_failed(
    dir: &Path,
    session: &str,
    owner: RecordOwner,
    reason: &str,
) -> Result<(), PortError> {
    write_in(
        dir,
        session,
        &Record::Failed {
            v: CURRENT_VERSION,
            owner: Some(owner),
            reason: reason.to_string(),
        },
    )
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
    decode_record(*record, modified, now)
}

fn decode_record(record: Record, modified: SystemTime, now: SystemTime) -> BaselineState {
    match record {
        Record::InProgress { .. } => {
            if now.duration_since(modified).unwrap_or_default() > STALE_AFTER {
                BaselineState::Failed("the baseline job did not finish".into())
            } else {
                BaselineState::InProgress
            }
        }
        Record::Failed { reason, .. } => BaselineState::Failed(reason),
        Record::Ready { counts, slop, .. } => {
            let baseline = Baseline::from_counts(
                counts
                    .into_iter()
                    .map(|(f, c)| (Fingerprint::from_stored(f), c)),
            );
            BaselineState::Ready(match slop {
                Some(slop) => baseline.with_slop(slop.into()),
                None => baseline,
            })
        }
    }
}

fn create_dir(dir: &Path) -> Result<(), PortError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(dir)
        .map_err(|e| PortError::new(format!("cannot create {}: {e}", dir.display())))
}

fn lock(dir: &Path, session: &str, attempts: usize) -> Result<Option<File>, PortError> {
    create_dir(dir)?;
    let path = dir.join(lock_name(session));
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| PortError::new(format!("cannot open {}: {e}", path.display())))?;
    for attempt in 0..attempts {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if attempt + 1 < attempts => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => {
                return Err(PortError::new(format!(
                    "cannot lock {}: {e}",
                    path.display()
                )));
            }
        }
    }
    Ok(None)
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

/// Serializes claim replacement and publication. An expired claim keeps its original pre-edit
/// epoch and manifest. Lock contention returns an error rather than pretending a record exists.
fn begin_in(
    dir: &Path,
    root: &Path,
    session: &str,
    pre_edit: bool,
    attempts: usize,
) -> Result<bool, PortError> {
    let now = SystemTime::now();
    let owner_root = canonical_root(root);
    let Some(_lock) = lock(dir, session, attempts)? else {
        return Err(PortError::new("baseline lock is busy"));
    };
    prune_in(dir, now, MAX_AGE);
    let elapsed = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let timestamp = u64::try_from(elapsed.as_nanos()).ok();
    let (pre_edit_ns, pre_edit_manifest) = match read_record(&dir.join(file_name(session))) {
        Some(ReadRecord::Current(record, modified)) => {
            if !record.owns(&owner_root, session) {
                capture_pre_edit(&owner_root, timestamp, pre_edit)
            } else if let Record::InProgress {
                claim: Some(claim), ..
            } = *record
                && now.duration_since(modified).unwrap_or_default() > STALE_AFTER
            {
                (claim.pre_edit_ns, claim.pre_edit_manifest)
            } else {
                return Ok(false);
            }
        }
        Some(ReadRecord::Schema) => return Ok(false),
        None => capture_pre_edit(&owner_root, timestamp, pre_edit),
    };
    let generation = format!("{}-{}", std::process::id(), elapsed.as_nanos());
    let claim = StoredClaim {
        root: owner_root,
        session: session.into(),
        generation,
        pre_edit_ns,
        pre_edit_manifest,
    };
    write_in(
        dir,
        session,
        &Record::InProgress {
            v: CURRENT_VERSION,
            claim: Some(claim),
        },
    )?;
    Ok(true)
}

fn capture_pre_edit(
    root: &Path,
    timestamp: Option<u64>,
    pre_edit: bool,
) -> (
    Option<u64>,
    Option<std::collections::BTreeMap<String, record::StoredFileDigest>>,
) {
    if !pre_edit {
        return (None, None);
    }
    let manifest = hookah_slop::capture_pre_edit_manifest(root).map(|m| encode_manifest(&m));
    (timestamp, manifest)
}

fn encode(record: &Record) -> Result<String, PortError> {
    serde_json::to_string(record).map_err(|e| PortError::new(format!("cannot encode: {e}")))
}

/// Writes the record to a fresh temporary file next to its final place; returns its path.
fn write_tmp(dir: &Path, session: &str, record: &Record) -> Result<PathBuf, PortError> {
    create_dir(dir)?;
    let tmp = dir.join(format!("{}.{}.tmp", file_name(session), std::process::id()));
    let text = encode(record)?;
    File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            PortError::new(format!("cannot write {}: {e}", tmp.display()))
        })?;
    Ok(tmp)
}

/// Writes the record atomically: temporary file in the same directory, then rename.
fn write_in(dir: &Path, session: &str, record: &Record) -> Result<(), PortError> {
    let tmp = write_tmp(dir, session, record)?;
    let target = dir.join(file_name(session));
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        PortError::new(format!("cannot write {}: {e}", target.display()))
    })
}

/// Deletes the files in `dir` last modified more than `max_age` before `now`.
fn prune_in(dir: &Path, now: SystemTime, max_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_prunable = entry
            .path()
            .extension()
            .is_some_and(|ext| ext == "json" || ext == "lock");
        if !is_prunable {
            continue;
        }
        let old = entry
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > max_age);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}
