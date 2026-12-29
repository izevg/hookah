use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use hookah_application::error::PortError;

use super::record::{
    CURRENT_VERSION, FailureMarker, Record, RecordOwner, SessionFileKind, failed_name, file_name,
    file_stem, lock_name, session_stem_of,
};

pub(super) fn create_dir(dir: &Path) -> Result<(), PortError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(dir)
        .map_err(|e| PortError::new(format!("cannot create {}: {e}", dir.display())))
}

fn same_lock_inode(file: &File, path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(fd_meta) = file.metadata() else {
            return false;
        };
        let Ok(path_meta) = fs::metadata(path) else {
            return false;
        };
        (fd_meta.dev(), fd_meta.ino()) == (path_meta.dev(), path_meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        path.is_file()
    }
}

pub(super) fn lock(dir: &Path, session: &str, attempts: usize) -> Result<Option<File>, PortError> {
    create_dir(dir)?;
    let path = dir.join(lock_name(session));
    for remaining in (0..attempts).rev() {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| PortError::new(format!("cannot open {}: {e}", path.display())))?;
        match try_lock_file(&file, &path) {
            Ok(true) => return Ok(Some(file)),
            Ok(false) | Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => {
                return Err(PortError::new(format!(
                    "cannot lock {}: {e}",
                    path.display()
                )));
            }
        }
        if remaining != 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(None)
}

pub(super) fn try_lock_file(file: &File, path: &Path) -> Result<bool, TryLockError> {
    file.try_lock()?;
    Ok(same_lock_inode(file, path))
}

fn write_atomic_json(dir: &Path, name: &str, text: &str) -> Result<(), PortError> {
    create_dir(dir)?;
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            PortError::new(format!("cannot write {}: {e}", tmp.display()))
        })?;
    let target = dir.join(name);
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        PortError::new(format!("cannot write {}: {e}", target.display()))
    })
}

pub(super) fn write_record(dir: &Path, session: &str, record: &Record) -> Result<(), PortError> {
    let text =
        serde_json::to_string(record).map_err(|e| PortError::new(format!("cannot encode: {e}")))?;
    write_atomic_json(dir, &file_name(session), &text)
}

pub(super) fn write_failure_marker(
    dir: &Path,
    session: &str,
    owner_root: &Path,
    generation: &str,
    reason: &str,
) -> Result<(), PortError> {
    if generation.trim().is_empty() {
        return Ok(());
    }
    let marker = FailureMarker {
        v: CURRENT_VERSION,
        owner: RecordOwner {
            root: owner_root.to_path_buf(),
            session: session.to_string(),
            generation: Some(generation.to_string()),
        },
        reason: reason.to_string(),
    };
    let text = serde_json::to_string(&marker)
        .map_err(|e| PortError::new(format!("cannot encode: {e}")))?;
    write_atomic_json(dir, &failed_name(session, generation), &text)
}

pub(super) fn clear_failure_markers(dir: &Path, session: &str) {
    let stem = file_stem(session);
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if session_stem_of(name) == Some((stem.as_str(), SessionFileKind::FailureMarker)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn try_lock_existing(path: &Path) -> Option<File> {
    let file = OpenOptions::new().write(true).open(path).ok()?;
    file.try_lock().ok()?;
    same_lock_inode(&file, path).then_some(file)
}

fn try_lock_fence(path: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    same_lock_inode(&file, path).then_some(file)
}

fn is_expired_file(path: &Path, now: SystemTime, max_age: Duration) -> bool {
    fs::metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .and_then(|m| m.modified().ok())
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age > max_age)
}

#[derive(Default)]
pub(super) struct StemFiles {
    data: Vec<PathBuf>,
    has_lock: bool,
}

pub(super) fn collect_stems(dir: &Path, keep_session: Option<&str>) -> BTreeMap<String, StemFiles> {
    let mut by_stem: BTreeMap<String, StemFiles> = BTreeMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return by_stem;
    };
    let keep_stem = keep_session.map(file_stem);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((stem, kind)) = session_stem_of(name) else {
            continue;
        };
        if keep_stem.as_deref() == Some(stem) {
            continue;
        }
        let slot = by_stem.entry(stem.to_string()).or_default();
        match kind {
            SessionFileKind::Record | SessionFileKind::FailureMarker => {
                slot.data.push(entry.path())
            }
            SessionFileKind::Lock => slot.has_lock = true,
        }
    }
    by_stem
}

/// Deletes unheld records and markers in `dir` last modified more than `max_age` before `now`.
/// Always acquires the session's exclusive lock BEFORE checking expiry so a concurrent takeover
/// or fresh replacement can never be deleted. Never unlinks a held or referenced `.lock` file.
pub(super) fn prune_in(dir: &Path, now: SystemTime, max_age: Duration, keep_session: Option<&str>) {
    for (stem, files) in collect_stems(dir, keep_session) {
        prune_stem(dir, &stem, &files, now, max_age);
    }
}

pub(super) fn prune_stem(
    dir: &Path,
    stem: &str,
    files: &StemFiles,
    now: SystemTime,
    max_age: Duration,
) {
    prune_stem_inner(dir, stem, files, now, max_age, |_| {});
}

#[cfg(test)]
pub(super) fn prune_stem_with_hook<F>(
    dir: &Path,
    stem: &str,
    files: &StemFiles,
    now: SystemTime,
    max_age: Duration,
    on_expired: F,
) where
    F: FnMut(&Path),
{
    prune_stem_inner(dir, stem, files, now, max_age, on_expired);
}

fn prune_stem_inner<F>(
    dir: &Path,
    stem: &str,
    files: &StemFiles,
    now: SystemTime,
    max_age: Duration,
    mut on_expired: F,
) where
    F: FnMut(&Path),
{
    let lock_path = dir.join(format!("{stem}.lock"));
    let Some(_held) = (if files.data.is_empty() {
        try_lock_existing(&lock_path)
    } else {
        try_lock_fence(&lock_path)
    }) else {
        return;
    };
    for path in &files.data {
        if is_expired_file(path, now, max_age) {
            on_expired(path);
            let _ = fs::remove_file(path);
        }
    }
    if files.has_lock
        && is_expired_file(&lock_path, now, max_age)
        && !session_has_live_files(dir, stem)
    {
        let _ = fs::remove_file(&lock_path);
    }
}

fn session_has_live_files(dir: &Path, stem: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return true;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if matches!(
            session_stem_of(name),
            Some((
                found,
                SessionFileKind::Record | SessionFileKind::FailureMarker
            )) if found == stem
        ) {
            return true;
        }
    }
    false
}
