use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use hookah_application::error::PortError;

use super::record::{
    CURRENT_VERSION, FailureMarker, Record, RecordOwner, failed_name, file_name, file_stem,
    lock_name,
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

#[cfg(unix)]
fn same_lock_inode(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(fd_meta) = file.metadata() else {
        return false;
    };
    let Ok(path_meta) = fs::metadata(path) else {
        return false;
    };
    fd_meta.dev() == path_meta.dev() && fd_meta.ino() == path_meta.ino()
}

#[cfg(not(unix))]
fn same_lock_inode(_file: &File, path: &Path) -> bool {
    path.is_file()
}

pub(super) fn lock(dir: &Path, session: &str, attempts: usize) -> Result<Option<File>, PortError> {
    create_dir(dir)?;
    let path = dir.join(lock_name(session));
    for attempt in 0..attempts {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| PortError::new(format!("cannot open {}: {e}", path.display())))?;
        match file.try_lock() {
            Ok(()) if same_lock_inode(&file, &path) => return Ok(Some(file)),
            Ok(()) | Err(TryLockError::WouldBlock) if attempt + 1 < attempts => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(()) | Err(TryLockError::WouldBlock) => return Ok(None),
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
    write_atomic_json(dir, &failed_name(session), &text)
}

pub(super) fn clear_failure_marker(dir: &Path, session: &str) {
    let _ = fs::remove_file(dir.join(failed_name(session)));
}

fn try_lock_existing(path: &Path) -> Option<File> {
    let file = OpenOptions::new().write(true).open(path).ok()?;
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

/// Deletes unheld records in `dir` last modified more than `max_age` before `now`.
/// Never unlinks a `.lock` file that is currently held or still paired with a live record.
pub(super) fn prune_in(dir: &Path, now: SystemTime, max_age: Duration, keep_session: Option<&str>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let keep_stem = keep_session.map(file_stem);
    let mut locks: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if keep_stem
            .as_deref()
            .is_some_and(|stem| path.file_stem().and_then(|s| s.to_str()) == Some(stem))
        {
            continue;
        }
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("json" | "failed") => prune_record_file(&path, now, max_age),
            Some("lock") => locks.push(path),
            _ => {}
        }
    }
    for lock_path in locks {
        prune_lock_file(&lock_path, now, max_age);
    }
}

fn prune_record_file(path: &Path, now: SystemTime, max_age: Duration) {
    if !is_expired_file(path, now, max_age) {
        return;
    }
    let lock_path = path.with_extension("lock");
    if lock_path.exists() {
        let Some(_held) = try_lock_existing(&lock_path) else {
            return;
        };
        let _ = fs::remove_file(path);
    } else {
        let _ = fs::remove_file(path);
    }
}

fn prune_lock_file(lock_path: &Path, now: SystemTime, max_age: Duration) {
    if !is_expired_file(lock_path, now, max_age) {
        return;
    }
    if lock_path.with_extension("json").exists() || lock_path.with_extension("failed").exists() {
        return;
    }
    let Some(_held) = try_lock_existing(lock_path) else {
        return;
    };
    if !lock_path.with_extension("json").exists() && !lock_path.with_extension("failed").exists() {
        let _ = fs::remove_file(lock_path);
    }
}
