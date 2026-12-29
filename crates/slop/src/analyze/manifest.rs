//! Claim-bound pre-edit manifest capture and SHA-256 content verification.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hookah_application::error::PortError;
use hookah_application::ports::{BaselineClaim, FileDigest, PreEditManifest};
use hookah_domain::slop::{ProjectSlop, SlopConfig, SlopMode};

use crate::evidence::{Language, SlopEvidence};
use crate::{SourceFile, analyze, discover, discover_bounded, io_error, read};

/// Upper bounds for synchronous pre-edit manifest capture at session start.
const MAX_MANIFEST_FILES: usize = 10_000;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
const STREAM_BUFFER_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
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

impl FileStamp {
    fn from_metadata(meta: &Metadata) -> Option<Self> {
        if !meta.is_file() {
            return None;
        }
        let modified = meta.modified().ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                len: meta.len(),
                modified,
                ctime: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
                ino: meta.ino(),
                dev: meta.dev(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                len: meta.len(),
                modified,
            })
        }
    }

    fn not_after(&self, claim_time: SystemTime) -> bool {
        if self.modified > claim_time {
            return false;
        }
        #[cfg(unix)]
        {
            let Some(ctime) = ctime_as_system_time(self.ctime, self.ctime_nsec) else {
                return false;
            };
            if ctime > claim_time {
                return false;
            }
        }
        true
    }
}

#[cfg(unix)]
fn ctime_as_system_time(secs: i64, nsec: i64) -> Option<SystemTime> {
    let nsec = u32::try_from(nsec).ok()?;
    if secs >= 0 {
        UNIX_EPOCH.checked_add(Duration::new(secs as u64, nsec))
    } else {
        UNIX_EPOCH
            .checked_sub(Duration::from_secs(secs.unsigned_abs()))?
            .checked_add(Duration::from_nanos(u64::from(nsec)))
    }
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
    capture_with_limits(root, claim_time, MAX_MANIFEST_FILES, MAX_MANIFEST_BYTES)
}

fn capture_with_limits(
    root: &Path,
    claim_time: SystemTime,
    max_files: usize,
    max_bytes: u64,
) -> Option<PreEditManifest> {
    let config = SlopConfig::default();
    let discovery = discover_bounded(root, &config, max_files).ok()??;
    let mut files = BTreeMap::new();
    let mut stamps = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    let mut buf = [0u8; STREAM_BUFFER_BYTES];
    for entry in discovery.files {
        if entry.language == Language::Ui {
            continue;
        }
        let remaining = max_bytes.checked_sub(total_bytes)?;
        let (digest, stamp) =
            read_verified_file(&root.join(&entry.path), claim_time, remaining, &mut buf)?;
        total_bytes = total_bytes.checked_add(digest.len)?;
        files.insert(entry.path.clone(), digest);
        stamps.insert(entry.path, stamp);
    }
    verify_capture_window(root, &config, claim_time, max_files, &stamps)?;
    Some(PreEditManifest { files })
}

fn read_verified_file(
    absolute: &Path,
    claim_time: SystemTime,
    remaining: u64,
    buf: &mut [u8; STREAM_BUFFER_BYTES],
) -> Option<(FileDigest, FileStamp)> {
    let stamp_before = FileStamp::from_metadata(&fs::symlink_metadata(absolute).ok()?)?;
    if !stamp_before.not_after(claim_time) || stamp_before.len > remaining {
        return None;
    }
    let file = File::open(absolute).ok()?;
    let fd_before = FileStamp::from_metadata(&file.metadata().ok()?)?;
    if fd_before != stamp_before {
        return None;
    }
    let digest = stream_digest(&file, stamp_before.len, remaining, buf)?;
    let fd_after = FileStamp::from_metadata(&file.metadata().ok()?)?;
    let path_after = FileStamp::from_metadata(&fs::symlink_metadata(absolute).ok()?)?;
    if fd_after != stamp_before || path_after != stamp_before || !path_after.not_after(claim_time) {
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
    stamps: &BTreeMap<PathBuf, FileStamp>,
) -> Option<()> {
    let recheck = discover_bounded(root, config, max_files).ok()??;
    let mut seen = 0usize;
    for entry in recheck.files {
        if entry.language == Language::Ui {
            continue;
        }
        if !stamps.contains_key(&entry.path) {
            return None;
        }
        seen += 1;
    }
    if seen != stamps.len() {
        return None;
    }
    for (path, expected) in stamps {
        let current = FileStamp::from_metadata(&fs::symlink_metadata(root.join(path)).ok()?)?;
        if current != *expected || !current.not_after(claim_time) {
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
    if config.mode == SlopMode::Off {
        return Ok((ProjectSlop::default(), SlopEvidence::default(), false));
    }
    let discovery = discover(root, config)?;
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

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming pure-Rust FIPS 180-4 SHA-256 hasher with O(1) memory footprint.
struct Sha256Hasher {
    state: [u32; 8],
    pending: [u8; 64],
    pending_len: usize,
    total_bytes: u64,
}

impl Sha256Hasher {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            pending: [0u8; 64],
            pending_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.pending_len > 0 {
            let need = 64 - self.pending_len;
            if data.len() < need {
                self.pending[self.pending_len..self.pending_len + data.len()].copy_from_slice(data);
                self.pending_len += data.len();
                return;
            }
            self.pending[self.pending_len..64].copy_from_slice(&data[..need]);
            compress(&mut self.state, &self.pending, &SHA256_K);
            self.pending_len = 0;
            data = &data[need..];
        }
        let (blocks, remainder) = data.as_chunks::<64>();
        for block in blocks {
            compress(&mut self.state, block, &SHA256_K);
        }
        if !remainder.is_empty() {
            self.pending[..remainder.len()].copy_from_slice(remainder);
            self.pending_len = remainder.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_bytes.wrapping_mul(8);
        let mut tail = [0u8; 128];
        tail[..self.pending_len].copy_from_slice(&self.pending[..self.pending_len]);
        tail[self.pending_len] = 0x80;
        let total_tail = if self.pending_len < 56 { 64 } else { 128 };
        tail[total_tail - 8..total_tail].copy_from_slice(&bit_len.to_be_bytes());
        let (tail_blocks, _) = tail[..total_tail].as_chunks::<64>();
        for block in tail_blocks {
            compress(&mut self.state, block, &SHA256_K);
        }
        let mut out = [0u8; 32];
        let (out_words, _) = out.as_chunks_mut::<4>();
        for (chunk, word) in out_words.iter_mut().zip(self.state) {
            *chunk = word.to_be_bytes();
        }
        out
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 digest over `data`.
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

fn compress(state: &mut [u32; 8], block: &[u8; 64], k: &[u32; 64]) {
    let mut w = [0u32; 64];
    let (words, _) = block.as_chunks::<4>();
    for (slot, chunk) in w[..16].iter_mut().zip(words) {
        *slot = u32::from_be_bytes(*chunk);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(k[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }
    for (slot, delta) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *slot = slot.wrapping_add(delta);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

    fn hex(bytes: [u8; 32]) -> String {
        let mut out = String::with_capacity(64);
        for byte in bytes {
            use std::fmt::Write;
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    #[test]
    fn sha256_matches_fips_180_4_test_vectors() {
        assert_eq!(
            hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn streaming_sha256_matches_chunked_updates() {
        let payload = b"0123456789abcdef".repeat(17);
        let mut hasher = Sha256Hasher::new();
        hasher.update(&payload[..13]);
        hasher.update(&payload[13..90]);
        hasher.update(&payload[90..]);

        assert_eq!(hasher.finalize(), sha256(&payload));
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
        let claim_time = SystemTime::now();

        let rejected = capture_with_limits(&dir.0, claim_time, 2, MAX_MANIFEST_BYTES);
        let accepted = capture_with_limits(&dir.0, claim_time, 3, MAX_MANIFEST_BYTES);

        assert_eq!(rejected, None);
        assert_eq!(accepted.map(|m| m.files.len()), Some(3));
    }
}
