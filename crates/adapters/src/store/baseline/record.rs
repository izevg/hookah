use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hookah_application::ports::{BaselineClaim, FileDigest, PreEditManifest};
use hookah_domain::path::slashed;
use hookah_domain::slop::SCHEMA_VERSION;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::snapshot::StoredSlopSnapshot;

pub(super) const CURRENT_VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Record {
    InProgress {
        v: u32,
        #[serde(default)]
        claim: Option<StoredClaim>,
    },
    Failed {
        v: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<RecordOwner>,
        reason: String,
    },
    Ready {
        v: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<RecordOwner>,
        counts: BTreeMap<String, u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slop: Option<Box<StoredSlopSnapshot>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        uncovered_kinds: Vec<String>,
    },
}

impl Record {
    pub(super) fn owns(&self, root: &Path, session: &str) -> bool {
        match self {
            Self::InProgress { claim, .. } => claim
                .as_ref()
                .is_some_and(|claim| claim.owns(root, session)),
            Self::Failed { owner, .. } | Self::Ready { owner, .. } => owner
                .as_ref()
                .is_some_and(|owner| owner.owns(root, session)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RecordOwner {
    pub(super) root: PathBuf,
    pub(super) session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) generation: Option<String>,
}

impl RecordOwner {
    pub(super) fn owns(&self, root: &Path, session: &str) -> bool {
        self.root == root && self.session == session
    }

    pub(super) fn has_valid_generation(&self) -> bool {
        self.generation
            .as_deref()
            .is_some_and(|generation| !generation.trim().is_empty())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct FailureMarker {
    pub(super) v: u32,
    pub(super) owner: RecordOwner,
    pub(super) reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredFileDigest {
    len: u64,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredClaim {
    pub(super) root: PathBuf,
    pub(super) session: String,
    pub(super) generation: String,
    pub(super) pre_edit_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pre_edit_manifest: Option<BTreeMap<String, StoredFileDigest>>,
}

impl StoredClaim {
    pub(super) fn owns(&self, root: &Path, session: &str) -> bool {
        self.root == root && self.session == session && !self.generation.trim().is_empty()
    }

    pub(super) fn read(&self) -> BaselineClaim {
        BaselineClaim {
            generation: self.generation.clone(),
            pre_edit_at: self
                .pre_edit_ns
                .and_then(|ns| UNIX_EPOCH.checked_add(Duration::from_nanos(ns))),
            pre_edit_manifest: self.pre_edit_manifest.as_ref().and_then(decode_manifest),
        }
    }
}

pub(super) fn canonical_root(root: &Path) -> PathBuf {
    dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

pub(super) fn encode_manifest(manifest: &PreEditManifest) -> BTreeMap<String, StoredFileDigest> {
    manifest
        .files
        .iter()
        .map(|(path, digest)| {
            (
                slashed(path),
                StoredFileDigest {
                    len: digest.len,
                    sha256: to_hex(&digest.sha256),
                },
            )
        })
        .collect()
}

fn decode_manifest(stored: &BTreeMap<String, StoredFileDigest>) -> Option<PreEditManifest> {
    let mut files = BTreeMap::new();
    for (path, digest) in stored {
        let sha256 = from_hex(&digest.sha256)?;
        files.insert(
            PathBuf::from(path),
            FileDigest {
                len: digest.len,
                sha256,
            },
        );
    }
    Some(PreEditManifest { files })
}

fn to_hex(bytes: &[u8; 32]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn from_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        let text = std::str::from_utf8(pair).ok()?;
        *slot = u8::from_str_radix(text, 16).ok()?;
    }
    Some(out)
}

/// Case-independent file stem for a session id, derived from the SHA-256 digest of its exact
/// raw UTF-8 bytes so distinct or case-differing IDs never collide on any filesystem.
pub(super) fn file_stem(session: &str) -> String {
    let digest: [u8; 32] = Sha256::digest(session.as_bytes()).into();
    format!("sha-{}", to_hex(&digest))
}

/// The record file name for a session id.
pub(super) fn file_name(session: &str) -> String {
    format!("{}.json", file_stem(session))
}

/// The per-session lock file name for a session id.
pub(super) fn lock_name(session: &str) -> String {
    format!("{}.lock", file_stem(session))
}

/// The generation-isolated publication failure sidecar file name for a session id and generation.
pub(super) fn failed_name(session: &str, generation: &str) -> String {
    let gen_digest: [u8; 32] = Sha256::digest(generation.as_bytes()).into();
    format!("{}.{}.failed", file_stem(session), to_hex(&gen_digest))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionFileKind {
    Record,
    FailureMarker,
    Lock,
}

/// Extracts `(session_stem, kind)` from a tracked file name in the baseline directory.
pub(super) fn session_stem_of(file_name: &str) -> Option<(&str, SessionFileKind)> {
    if let Some(stem) = file_name.strip_suffix(".json") {
        return Some((stem, SessionFileKind::Record));
    }
    if let Some(stem) = file_name.strip_suffix(".lock") {
        return Some((stem, SessionFileKind::Lock));
    }
    if let Some(rest) = file_name.strip_suffix(".failed") {
        let stem = rest.split_once('.').map_or(rest, |(stem, _)| stem);
        return Some((stem, SessionFileKind::FailureMarker));
    }
    None
}

pub(super) fn read_failure_marker(
    path: &Path,
    root: &Path,
    session: &str,
    generation: &str,
) -> Option<String> {
    if generation.trim().is_empty() {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let marker: FailureMarker = serde_json::from_str(&text).ok()?;
    (marker.v == CURRENT_VERSION
        && marker.owner.owns(root, session)
        && marker.owner.generation.as_deref() == Some(generation))
    .then_some(marker.reason)
}

pub(super) enum ReadRecord {
    Schema,
    Current(Box<Record>, SystemTime),
}

pub(super) fn read_record(path: &Path) -> Option<ReadRecord> {
    let mut file = File::open(path).ok()?;
    let modified = file.metadata().ok()?.modified().ok()?;
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    let envelope: serde_json::Value = serde_json::from_str(&text).ok()?;
    let Some(v_value) = envelope.get("v") else {
        return if envelope.get("slop").is_some() || envelope.get("counts").is_some() {
            Some(ReadRecord::Schema)
        } else {
            None
        };
    };
    let Some(v) = v_value.as_u64() else {
        return Some(ReadRecord::Schema);
    };
    if v != u64::from(CURRENT_VERSION) {
        return Some(ReadRecord::Schema);
    }
    if let Some(slop) = envelope.get("slop").filter(|slop| !slop.is_null())
        && slop
            .get("schema_version")
            .and_then(serde_json::Value::as_str)
            != Some(SCHEMA_VERSION)
    {
        return Some(ReadRecord::Schema);
    }
    let record = serde_json::from_value(envelope).ok()?;
    if let Record::Ready {
        slop: Some(slop), ..
    } = &record
        && !slop.is_consistent()
    {
        return Some(ReadRecord::Schema);
    }
    Some(ReadRecord::Current(Box::new(record), modified))
}
