//! Claim-bound pre-edit manifest capture and SHA-256 content verification.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::{BaselineClaim, FileDigest, PreEditManifest};
use hookah_domain::slop::{ProjectSlop, SlopConfig, SlopMode};

use crate::evidence::{Language, SlopEvidence};
use crate::{SourceFile, analyze, discover, io_error, read};

/// Upper bounds for synchronous pre-edit manifest capture at session start.
const MAX_MANIFEST_FILES: usize = 10_000;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;

/// Captures exact pre-edit byte lengths and SHA-256 digests for all eligible non-UI files under
/// `root`. Returns `None` if `root` cannot be read, any file fails to read, or the capture budget
/// is exceeded so baseline comparison visibly abstains instead of guessing from mtime.
pub fn capture_pre_edit_manifest(root: &Path) -> Option<PreEditManifest> {
    let config = SlopConfig::default();
    let discovery = discover(root, &config).ok()?;
    let mut files = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    for entry in discovery.files {
        if entry.language == Language::Ui {
            continue;
        }
        if files.len() >= MAX_MANIFEST_FILES {
            return None;
        }
        let bytes = fs::read(root.join(&entry.path)).ok()?;
        let len = bytes.len() as u64;
        total_bytes = total_bytes.checked_add(len)?;
        if total_bytes > MAX_MANIFEST_BYTES {
            return None;
        }
        files.insert(
            entry.path,
            FileDigest {
                len,
                sha256: sha256(&bytes),
            },
        );
    }
    Some(PreEditManifest { files })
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

/// Pure-Rust FIPS 180-4 SHA-256 digest over `data`.
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let (blocks, remainder) = data.as_chunks::<64>();
    for block in blocks {
        compress(&mut state, block, &K);
    }
    let mut tail = [0u8; 128];
    tail[..remainder.len()].copy_from_slice(remainder);
    tail[remainder.len()] = 0x80;
    let total_tail = if remainder.len() < 56 { 64 } else { 128 };
    tail[total_tail - 8..total_tail].copy_from_slice(&bit_len.to_be_bytes());
    let (tail_blocks, _) = tail[..total_tail].as_chunks::<64>();
    for block in tail_blocks {
        compress(&mut state, block, &K);
    }
    let mut out = [0u8; 32];
    let (out_words, _) = out.as_chunks_mut::<4>();
    for (chunk, word) in out_words.iter_mut().zip(state) {
        *chunk = word.to_be_bytes();
    }
    out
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
mod tests {
    use super::*;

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
}
