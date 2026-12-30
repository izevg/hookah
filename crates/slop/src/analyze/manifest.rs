//! Claim-bound pre-edit manifest capture and SHA-256 content verification.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use hookah_application::error::PortError;
use hookah_application::ports::{BaselineClaim, FileDigest, PreEditManifest};
use hookah_domain::slop::{ProjectSlop, SlopConfig, SlopMode};

use super::sha256::{Sha256Hasher, sha256};
#[cfg(test)]
use crate::discover;
use crate::evidence::{Language, SlopEvidence};
use crate::{SourceFile, analyze, discover_bounded, discover_with_roles, io_error, read};

/// Upper bounds for synchronous pre-edit manifest capture at session start.
const MAX_MANIFEST_FILES: usize = 10_000;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
const STREAM_BUFFER_BYTES: usize = 16_384; // 16 KiB

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EntryStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    dev: u64,
}

impl EntryStamp {
    fn file(meta: &Metadata) -> Option<Self> {
        meta.is_file().then(|| Self::from_meta(meta, meta.len()))?
    }

    fn dir(meta: &Metadata) -> Option<Self> {
        meta.is_dir().then(|| Self::from_meta(meta, 0))?
    }

    fn from_meta(meta: &Metadata, len: u64) -> Option<Self> {
        let modified = meta.modified().ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                len,
                modified,
                ctime: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
                ino: meta.ino(),
                dev: meta.dev(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self { len, modified })
        }
    }

    fn not_after(&self, claim_time: SystemTime) -> bool {
        let modified_in_time = self.modified <= claim_time;
        #[cfg(unix)]
        {
            modified_in_time
                && ctime_as_system_time(self.ctime, self.ctime_nsec)
                    .is_some_and(|ctime| ctime <= claim_time)
        }
        #[cfg(not(unix))]
        {
            modified_in_time
        }
    }

    fn matches_after_read(&self, opened: Self, path: Self) -> bool {
        opened == *self && path == *self
    }
}

fn dir_metadata(root: &Path, rel: &Path) -> Option<Metadata> {
    if rel.as_os_str().is_empty() {
        fs::metadata(root).ok()
    } else {
        fs::symlink_metadata(root.join(rel)).ok()
    }
}

#[cfg(unix)]
fn ctime_as_system_time(secs: i64, nsec: i64) -> Option<SystemTime> {
    use std::time::{Duration, UNIX_EPOCH};
    let nsec = u32::try_from(nsec).ok()?;
    if secs >= 0 {
        UNIX_EPOCH.checked_add(Duration::new(secs as u64, nsec))
    } else {
        UNIX_EPOCH
            .checked_sub(Duration::from_secs(secs.unsigned_abs()))?
            .checked_add(Duration::from_nanos(u64::from(nsec)))
    }
}

/// Opaque filesystem identity for a project root directory, bound before acquiring a session lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectoryIdentity(EntryStamp);

/// Captures the current directory identity of `root`, returning `None` if `root` is not a readable
/// directory.
pub fn directory_identity(root: &Path) -> Option<DirectoryIdentity> {
    EntryStamp::dir(&dir_metadata(root, Path::new(""))?).map(DirectoryIdentity)
}

/// Captures exact pre-edit byte lengths and SHA-256 digests for all eligible non-UI files under
/// `root` as of `SystemTime::now()`.
pub fn capture_pre_edit_manifest(root: &Path) -> Option<PreEditManifest> {
    capture_pre_edit_manifest_at(root, SystemTime::now())
}

/// Captures exact pre-edit byte lengths and SHA-256 digests for all eligible non-UI files under
/// `root`, verifying that every file's timestamps, inode identity, length, and directory
/// membership stayed coherent with `claim_time` throughout capture. Returns `None` if `root`
/// cannot be read, any file changes during capture, or the capture budget is exceeded.
pub fn capture_pre_edit_manifest_at(
    root: &Path,
    claim_time: SystemTime,
) -> Option<PreEditManifest> {
    let root_identity = directory_identity(root)?;
    capture_pre_edit_manifest_with_identity(root, claim_time, root_identity)
}

/// Captures exact pre-edit byte lengths and SHA-256 digests for all eligible non-UI files under
/// `root`, additionally verifying that `root` retains the exact `root_identity` observed before
/// waiting for the session lock, both before and after capture.
pub fn capture_pre_edit_manifest_with_identity(
    root: &Path,
    claim_time: SystemTime,
    root_identity: DirectoryIdentity,
) -> Option<PreEditManifest> {
    capture_with_limits(
        root,
        claim_time,
        root_identity,
        MAX_MANIFEST_FILES,
        MAX_MANIFEST_BYTES,
    )
}

fn capture_with_limits(
    root: &Path,
    claim_time: SystemTime,
    expected_root: DirectoryIdentity,
    max_files: usize,
    max_bytes: u64,
) -> Option<PreEditManifest> {
    if !expected_root.0.not_after(claim_time) {
        return None;
    }
    let root_stamp = EntryStamp::dir(&dir_metadata(root, Path::new(""))?)?;
    if root_stamp != expected_root.0 {
        return None;
    }
    let config = SlopConfig::default();
    let discovery = discover_bounded(root, &config, max_files).ok()??;
    let dir_stamps = stamp_directories(root, &discovery.dirs, expected_root.0, claim_time)?;
    let initial_stamps = stamp_files(root, &discovery.files, claim_time)?;
    let mut files = BTreeMap::new();
    let mut stamps = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    let mut buf = [0u8; STREAM_BUFFER_BYTES];
    for entry in discovery.files {
        if entry.language == Language::Ui {
            continue;
        }
        let expected_stamp = *initial_stamps.get(&entry.path)?;
        let remaining = max_bytes.checked_sub(total_bytes)?;
        let (digest, stamp) = read_verified_file(
            &root.join(&entry.path),
            claim_time,
            expected_stamp,
            remaining,
            &mut buf,
        )?;
        total_bytes = total_bytes.checked_add(digest.len)?;
        files.insert(entry.path.clone(), digest);
        stamps.insert(entry.path, stamp);
    }
    verify_capture_window(root, &config, claim_time, max_files, &dir_stamps, &stamps)?;
    let final_root = EntryStamp::dir(&dir_metadata(root, Path::new(""))?)?;
    if final_root != expected_root.0 {
        return None;
    }
    Some(PreEditManifest { files })
}

fn stamp_directories(
    root: &Path,
    dirs: &[PathBuf],
    root_stamp: EntryStamp,
    claim_time: SystemTime,
) -> Option<BTreeMap<PathBuf, EntryStamp>> {
    let mut dir_stamps = BTreeMap::new();
    for dir in dirs {
        let stamp = EntryStamp::dir(&dir_metadata(root, dir)?)?;
        if !stamp.not_after(claim_time) || (dir.as_os_str().is_empty() && stamp != root_stamp) {
            return None;
        }
        dir_stamps.insert(dir.clone(), stamp);
    }
    dir_stamps.contains_key(Path::new("")).then_some(dir_stamps)
}

fn stamp_files(
    root: &Path,
    files: &[SourceFile],
    claim_time: SystemTime,
) -> Option<BTreeMap<PathBuf, EntryStamp>> {
    let mut stamps = BTreeMap::new();
    for entry in files {
        if entry.language == Language::Ui {
            continue;
        }
        let stamp = EntryStamp::file(&fs::symlink_metadata(root.join(&entry.path)).ok()?)?;
        if !stamp.not_after(claim_time) {
            return None;
        }
        stamps.insert(entry.path.clone(), stamp);
    }
    Some(stamps)
}

fn read_verified_file(
    absolute: &Path,
    claim_time: SystemTime,
    expected_stamp: EntryStamp,
    remaining: u64,
    buf: &mut [u8; STREAM_BUFFER_BYTES],
) -> Option<(FileDigest, EntryStamp)> {
    let stamp_before = EntryStamp::file(&fs::symlink_metadata(absolute).ok()?)?;
    if stamp_before != expected_stamp
        || !stamp_before.not_after(claim_time)
        || stamp_before.len > remaining
    {
        return None;
    }
    let file = File::open(absolute).ok()?;
    if EntryStamp::file(&file.metadata().ok()?)? != stamp_before {
        return None;
    }
    let digest = stream_digest(&file, stamp_before.len, remaining, buf)?;
    let fd_after = EntryStamp::file(&file.metadata().ok()?)?;
    let path_after = EntryStamp::file(&fs::symlink_metadata(absolute).ok()?)?;
    if !stamp_before.matches_after_read(fd_after, path_after) {
        return None;
    }
    Some((digest, stamp_before))
}

fn stream_digest(
    file: &File,
    expected_len: u64,
    remaining: u64,
    buf: &mut [u8; STREAM_BUFFER_BYTES],
) -> Option<FileDigest> {
    let mut hasher = Sha256Hasher::new();
    let mut reader = file.take(remaining.saturating_add(1));
    let mut bytes_read: u64 = 0;
    loop {
        let count = reader.read(buf).ok()?;
        if count == 0 {
            break;
        }
        bytes_read = bytes_read.checked_add(count as u64)?;
        if bytes_read > remaining || bytes_read > expected_len {
            return None;
        }
        hasher.update(&buf[..count]);
    }
    (bytes_read == expected_len).then(|| FileDigest {
        len: bytes_read,
        sha256: hasher.finalize(),
    })
}

fn verify_capture_window(
    root: &Path,
    config: &SlopConfig,
    claim_time: SystemTime,
    max_files: usize,
    dir_stamps: &BTreeMap<PathBuf, EntryStamp>,
    stamps: &BTreeMap<PathBuf, EntryStamp>,
) -> Option<()> {
    let recheck = discover_bounded(root, config, max_files).ok()??;
    verify_directories(root, &recheck.dirs, dir_stamps, claim_time)?;
    verify_files(root, &recheck.files, stamps, claim_time)
}

fn verify_directories(
    root: &Path,
    dirs: &[PathBuf],
    expected: &BTreeMap<PathBuf, EntryStamp>,
    claim_time: SystemTime,
) -> Option<()> {
    let mut seen = BTreeSet::new();
    for dir in dirs {
        if !expected.contains_key(dir) {
            return None;
        }
        seen.insert(dir);
    }
    if seen.len() != expected.len() {
        return None;
    }
    for (dir, stamp) in expected {
        let current = EntryStamp::dir(&dir_metadata(root, dir)?)?;
        if current != *stamp || !current.not_after(claim_time) {
            return None;
        }
    }
    Some(())
}

fn verify_files(
    root: &Path,
    files: &[SourceFile],
    expected: &BTreeMap<PathBuf, EntryStamp>,
    claim_time: SystemTime,
) -> Option<()> {
    let mut seen = 0usize;
    for entry in files {
        if entry.language == Language::Ui {
            continue;
        }
        if !expected.contains_key(&entry.path) {
            return None;
        }
        seen += 1;
    }
    if seen != expected.len() {
        return None;
    }
    for (path, stamp) in expected {
        let current = EntryStamp::file(&fs::symlink_metadata(root.join(path)).ok()?)?;
        if current != *stamp || !current.not_after(claim_time) {
            return None;
        }
    }
    Some(())
}

/// Scans `root` and verifies that the exact set of non-UI files AND the actual bytes analyzed
/// match the claim-bound pre-edit manifest.
pub(crate) fn analyze_baseline(
    root: &Path,
    config: &SlopConfig,
    claim: Option<&BaselineClaim>,
) -> Result<(ProjectSlop, SlopEvidence, bool), PortError> {
    analyze_baseline_with_roles(root, config, claim, None)
}

/// Like [`analyze_baseline`], honoring caller-supplied explicit test-role overrides.
pub(crate) fn analyze_baseline_with_roles(
    root: &Path,
    config: &SlopConfig,
    claim: Option<&BaselineClaim>,
    is_test_override: Option<&dyn Fn(&Path) -> bool>,
) -> Result<(ProjectSlop, SlopEvidence, bool), PortError> {
    if config.mode == SlopMode::Off {
        return Ok((ProjectSlop::default(), SlopEvidence::default(), false));
    }
    let discovery = discover_with_roles(root, config, is_test_override)?;
    let Some(manifest) = claim
        .filter(|claim| claim.pre_edit_at.is_some())
        .and_then(|claim| claim.pre_edit_manifest.as_ref())
    else {
        let (report, evidence) =
            analyze::scan(discovery.files, config, |path| read(&root.join(path)));
        return Ok((report, evidence, false));
    };
    let membership_matches = membership_equals(&discovery.files, &manifest.files);
    let bytes_coherent = Cell::new(membership_matches);
    let (report, evidence) = analyze::scan(discovery.files, config, |path| {
        let absolute = root.join(path);
        let bytes = match fs::read(&absolute) {
            Ok(bytes) => bytes,
            Err(error) => {
                if manifest.files.contains_key(path) {
                    bytes_coherent.set(false);
                }
                return Err(io_error(&absolute, &error));
            }
        };
        if let Some(expected) = manifest.files.get(path) {
            let actual = FileDigest {
                len: bytes.len() as u64,
                sha256: sha256(&bytes),
            };
            if actual != *expected {
                bytes_coherent.set(false);
            }
        }
        String::from_utf8(bytes).map_err(|error| {
            if manifest.files.contains_key(path) {
                bytes_coherent.set(false);
            }
            PortError::new(format!("Could not read {}: {error}", absolute.display()))
        })
    });
    Ok((report, evidence, bytes_coherent.get()))
}

fn membership_equals(files: &[SourceFile], expected: &BTreeMap<PathBuf, FileDigest>) -> bool {
    let mut non_ui_count = 0usize;
    for file in files {
        if file.language == Language::Ui {
            continue;
        }
        if !expected.contains_key(&file.path) {
            return false;
        }
        non_ui_count += 1;
    }
    non_ui_count == expected.len()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-manifest-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn clean_pre_edit_files_are_captured_at_claim_time() {
        let dir = TempDir::new("clean");
        fs::write(dir.0.join("src.js"), "export function f() { return 1; }\n").unwrap();
        let claim_time = SystemTime::now();

        let manifest = capture_pre_edit_manifest_at(&dir.0, claim_time);

        let manifest = manifest.expect("clean pre-edit manifest");
        assert_eq!(manifest.files.len(), 1);
        assert!(manifest.files.contains_key(Path::new("src.js")));
    }

    #[test]
    fn capture_now_records_source_bytes() {
        let dir = TempDir::new("capture-now");
        fs::write(dir.0.join("calc.js"), "const n = 2;\n").unwrap();

        let manifest = capture_pre_edit_manifest(&dir.0).unwrap();

        assert_eq!(manifest.files[Path::new("calc.js")].len, 13);
    }

    #[test]
    fn capture_accepts_a_source_that_spans_multiple_mebibytes() {
        let dir = TempDir::new("multi-mib-source");
        let source = File::create(dir.0.join("data.js")).unwrap();
        source.set_len(2_097_152).unwrap();
        drop(source);

        let manifest = capture_pre_edit_manifest(&dir.0).unwrap();

        assert_eq!(manifest.files[Path::new("data.js")].len, 2_097_152);
    }

    #[test]
    fn verifying_after_read_rejects_a_replaced_path() {
        let dir = TempDir::new("replaced-file");
        let path = dir.0.join("calc.js");
        fs::write(&path, b"abc").unwrap();
        let original = EntryStamp::file(&fs::metadata(&path).unwrap()).unwrap();
        let different_path = EntryStamp { len: 6, ..original };

        assert!(!original.matches_after_read(original, different_path));
    }

    #[test]
    fn verifying_after_read_rejects_a_changed_open_file() {
        let dir = TempDir::new("changed-open-file");
        let path = dir.0.join("calc.js");
        fs::write(&path, b"abc").unwrap();
        let original = EntryStamp::file(&fs::metadata(&path).unwrap()).unwrap();
        let different_file = EntryStamp { len: 6, ..original };

        assert!(!original.matches_after_read(different_file, original));
    }

    #[cfg(unix)]
    #[test]
    fn ctime_at_claim_is_allowed_even_with_subsecond_precision() {
        let claim = SystemTime::UNIX_EPOCH + Duration::from_nanos(45);
        let stamp = EntryStamp {
            modified: claim,
            ..timestamped_file_stamp(45)
        };

        assert!(stamp.not_after(claim));
    }

    #[cfg(unix)]
    fn timestamped_file_stamp(ctime_nsec: i64) -> EntryStamp {
        EntryStamp {
            len: 3,
            modified: SystemTime::UNIX_EPOCH,
            ctime: 0,
            ctime_nsec,
            ino: 1,
            dev: 1,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_newer_ctime_rejects_a_file_even_with_an_older_mtime() {
        let claim = SystemTime::UNIX_EPOCH + Duration::from_nanos(45);
        let stamp = timestamped_file_stamp(46);

        assert!(!stamp.not_after(claim));
    }

    #[cfg(unix)]
    #[test]
    fn ctime_before_epoch_preserves_subsecond_precision() {
        let converted = ctime_as_system_time(-1, 250_000_000);

        assert_eq!(
            converted,
            Some(SystemTime::UNIX_EPOCH - Duration::from_millis(750))
        );
    }

    #[test]
    fn directory_stamping_requires_the_original_root_identity() {
        let dir = TempDir::new("stamp-root-identity");
        let mut prior = directory_identity(&dir.0).unwrap().0;
        prior.modified -= Duration::from_secs(2);

        let stamps = stamp_directories(&dir.0, &[PathBuf::new()], prior, SystemTime::now());

        assert_eq!(stamps, None);
    }

    #[test]
    fn verified_file_accepts_the_exact_remaining_budget() {
        let dir = TempDir::new("exact-budget");
        let path = dir.0.join("calc.js");
        fs::write(&path, b"abc").unwrap();
        let stamp = EntryStamp::file(&fs::metadata(&path).unwrap()).unwrap();

        let verified = read_verified_file(
            &path,
            SystemTime::now(),
            stamp,
            3,
            &mut [0; STREAM_BUFFER_BYTES],
        );

        assert_eq!(verified.map(|(digest, _)| digest.len), Some(3));
    }

    #[test]
    fn verified_file_rejects_a_changed_stamp_within_budget() {
        let dir = TempDir::new("changed-stamp");
        let path = dir.0.join("calc.js");
        fs::write(&path, b"abc").unwrap();
        let mut stamp = EntryStamp::file(&fs::metadata(&path).unwrap()).unwrap();
        stamp.modified -= Duration::from_secs(2);

        let verified = read_verified_file(
            &path,
            SystemTime::now(),
            stamp,
            10,
            &mut [0; STREAM_BUFFER_BYTES],
        );

        assert_eq!(verified, None);
    }

    #[test]
    fn verified_file_rejects_a_stamp_newer_than_claim() {
        let dir = TempDir::new("late-stamp");
        let path = dir.0.join("calc.js");
        fs::write(&path, b"abc").unwrap();
        let stamp = EntryStamp::file(&fs::metadata(&path).unwrap()).unwrap();
        let claim = stamp.modified - Duration::from_secs(1);

        let verified = read_verified_file(&path, claim, stamp, 10, &mut [0; STREAM_BUFFER_BYTES]);

        assert_eq!(verified, None);
    }

    #[test]
    fn stream_rejects_growth_past_remaining_budget() {
        let dir = TempDir::new("growth-budget");
        let path = dir.0.join("calc.js");
        fs::write(&path, b"abc").unwrap();
        let file = File::open(path).unwrap();

        let digest = stream_digest(&file, 3, 2, &mut [0; STREAM_BUFFER_BYTES]);

        assert_eq!(digest, None);
    }

    #[test]
    fn capture_window_rejects_a_file_added_after_the_initial_discovery() {
        let dir = TempDir::new("added-source");
        let config = SlopConfig::default();
        fs::write(dir.0.join("calc.js"), b"abc").unwrap();
        let claim = SystemTime::now();
        let directories = BTreeMap::from([(PathBuf::new(), directory_identity(&dir.0).unwrap().0)]);

        let verified =
            verify_capture_window(&dir.0, &config, claim, 1, &directories, &BTreeMap::new());

        assert_eq!(verified, None);
    }

    #[test]
    fn verification_rejects_a_changed_root_stamp_before_the_time_bound() {
        let dir = TempDir::new("root-recheck");
        let mut stamp = directory_identity(&dir.0).unwrap().0;
        stamp.modified -= Duration::from_secs(2);
        let expected = BTreeMap::from([(PathBuf::new(), stamp)]);

        let verified = verify_directories(&dir.0, &[PathBuf::new()], &expected, SystemTime::now());

        assert_eq!(verified, None);
    }

    #[test]
    fn verification_rejects_a_changed_file_stamp_before_the_time_bound() {
        let dir = TempDir::new("file-recheck");
        let path = dir.0.join("calc.js");
        fs::write(&path, b"abc").unwrap();
        let claim = SystemTime::now();
        let mut stamp = EntryStamp::file(&fs::metadata(path).unwrap()).unwrap();
        stamp.modified -= Duration::from_secs(2);
        let files = discover(&dir.0, &SlopConfig::default()).unwrap().files;
        let expected = BTreeMap::from([("calc.js".into(), stamp)]);

        let verified = verify_files(&dir.0, &files, &expected, claim);

        assert_eq!(verified, None);
    }

    fn capture_claim(root: &Path) -> BaselineClaim {
        let claim_time = SystemTime::now();
        BaselineClaim {
            generation: "visit-1".into(),
            pre_edit_at: Some(claim_time),
            pre_edit_manifest: Some(capture_pre_edit_manifest_at(root, claim_time).unwrap()),
        }
    }

    #[test]
    fn matching_baseline_excludes_ui_files_from_membership() {
        let dir = TempDir::new("baseline-membership");
        fs::write(dir.0.join("calc.js"), "const n = 2;\n").unwrap();
        fs::write(dir.0.join("view.css"), "div { color: red; }\n").unwrap();
        let claim = capture_claim(&dir.0);
        let mut config = SlopConfig::default();
        config.rules.ui_a11y = true;

        let (_, _, coherent) = analyze_baseline(&dir.0, &config, Some(&claim)).unwrap();

        assert!(coherent);
    }

    #[test]
    fn changed_bytes_of_equal_length_make_baseline_incoherent() {
        let dir = TempDir::new("baseline-changed-bytes");
        let path = dir.0.join("calc.js");
        fs::write(&path, "const n = 2;\n").unwrap();
        let claim = capture_claim(&dir.0);
        fs::write(&path, "const n = 3;\n").unwrap();

        let (_, _, coherent) =
            analyze_baseline(&dir.0, &SlopConfig::default(), Some(&claim)).unwrap();

        assert!(!coherent);
    }

    #[test]
    fn newly_discovered_file_makes_baseline_incoherent() {
        let dir = TempDir::new("baseline-added-source");
        fs::write(dir.0.join("calc.js"), "const n = 2;\n").unwrap();
        let claim = capture_claim(&dir.0);
        fs::write(dir.0.join("more.js"), "const m = 7;\n").unwrap();

        let (_, _, coherent) =
            analyze_baseline(&dir.0, &SlopConfig::default(), Some(&claim)).unwrap();

        assert!(!coherent);
    }

    #[test]
    fn file_modified_after_claim_time_omits_manifest() {
        let dir = TempDir::new("post-claim-normal");
        let path = dir.0.join("src.js");
        fs::write(&path, "export function f() { return 1; }\n").unwrap();
        let claim_time = SystemTime::now() - Duration::from_secs(5);

        let manifest = capture_pre_edit_manifest_at(&dir.0, claim_time);

        assert_eq!(manifest, None);
    }

    #[cfg(unix)]
    #[test]
    fn file_with_restored_mtime_after_claim_time_omits_manifest_via_ctime() {
        let dir = TempDir::new("post-claim-utime");
        let path = dir.0.join("src.js");
        fs::write(&path, "export function f() { return 1; }\n").unwrap();
        let old_mtime = SystemTime::now() - Duration::from_secs(60);
        let claim_time = SystemTime::now() - Duration::from_secs(1);
        // Restoring mtime to before claim_time still advances ctime to now (> claim_time).
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old_mtime)
            .unwrap();

        let manifest = capture_pre_edit_manifest_at(&dir.0, claim_time);

        assert_eq!(manifest, None);
    }

    #[test]
    fn oversized_sparse_file_is_rejected_before_reading() {
        let dir = TempDir::new("sparse-80m");
        let path = dir.0.join("huge.js");
        let file = File::create(&path).unwrap();
        file.set_len(80 * 1024 * 1024).unwrap();
        drop(file);
        let claim_time = SystemTime::now();

        let manifest = capture_pre_edit_manifest_at(&dir.0, claim_time);

        assert_eq!(manifest, None);
    }

    #[test]
    fn file_count_limit_stops_discovery_early() {
        let dir = TempDir::new("count-limit");
        fs::write(dir.0.join("a.js"), "const a = 1;\n").unwrap();
        fs::write(dir.0.join("b.js"), "const b = 2;\n").unwrap();
        fs::write(dir.0.join("c.js"), "const c = 3;\n").unwrap();
        let root_identity = directory_identity(&dir.0).unwrap();
        let claim_time = SystemTime::now();

        let rejected =
            capture_with_limits(&dir.0, claim_time, root_identity, 2, MAX_MANIFEST_BYTES);
        let accepted =
            capture_with_limits(&dir.0, claim_time, root_identity, 3, MAX_MANIFEST_BYTES);

        assert_eq!(rejected, None);
        assert_eq!(accepted.map(|m| m.files.len()), Some(3));
    }

    #[test]
    fn directory_swap_after_claim_time_omits_manifest_even_with_older_descendant_file() {
        let dir = TempDir::new("dir-swap");
        fs::create_dir_all(dir.0.join("src")).unwrap();
        fs::create_dir_all(dir.0.join(".staged")).unwrap();
        fs::write(
            dir.0.join("src/calc.js"),
            "export function calc() { return 20; }\n",
        )
        .unwrap();
        fs::write(
            dir.0.join(".staged/calc.js"),
            "export function calc() { return 1; }\n",
        )
        .unwrap();
        let staged_file_stamp =
            EntryStamp::file(&fs::symlink_metadata(dir.0.join(".staged/calc.js")).unwrap())
                .unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let claim_time = SystemTime::now();
        std::thread::sleep(Duration::from_millis(20));
        fs::rename(dir.0.join("src"), dir.0.join(".old")).unwrap();
        fs::rename(dir.0.join(".staged"), dir.0.join("src")).unwrap();

        let manifest = capture_pre_edit_manifest_at(&dir.0, claim_time);

        assert!(staged_file_stamp.not_after(claim_time));
        assert_eq!(manifest, None);
    }

    #[cfg(unix)]
    #[test]
    fn parent_directory_swap_after_root_identity_capture_omits_manifest() {
        let dir = TempDir::new("parent-dir-swap");
        let current = dir.0.join("apps/current/backend");
        let staged = dir.0.join("apps/.staged/backend");
        fs::create_dir_all(current.join("src")).unwrap();
        fs::create_dir_all(staged.join("src")).unwrap();
        fs::write(
            current.join("src/calc.js"),
            "export function calc() { return 20; }\n",
        )
        .unwrap();
        fs::write(
            staged.join("src/calc.js"),
            "export function calc() { return 1; }\n",
        )
        .unwrap();
        let staged_root_stamp = EntryStamp::dir(&fs::metadata(&staged).unwrap()).unwrap();
        let staged_file_stamp =
            EntryStamp::file(&fs::symlink_metadata(staged.join("src/calc.js")).unwrap()).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let root_identity = directory_identity(&current).unwrap();
        let claim_time = SystemTime::now();
        std::thread::sleep(Duration::from_millis(20));
        fs::rename(dir.0.join("apps/current"), dir.0.join("apps/.old")).unwrap();
        fs::rename(dir.0.join("apps/.staged"), dir.0.join("apps/current")).unwrap();

        let manifest = capture_pre_edit_manifest_with_identity(&current, claim_time, root_identity);

        assert!(staged_root_stamp.not_after(claim_time));
        assert!(staged_file_stamp.not_after(claim_time));
        assert_eq!(manifest, None);
    }
}
