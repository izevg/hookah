use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hookah_application::PortError;
use hookah_domain::session::LineRange;

use super::super::git::{git_ok, path_from_git};
use super::super::hunk::parse_hunks;
use super::contents::Blob;

pub(super) struct Side {
    pub path: PathBuf,
    pub blob: Blob,
}

pub(super) struct Change {
    pub before: Option<Side>,
    pub after: Option<Side>,
}

pub(super) struct Diff {
    pub changes: Vec<Change>,
    pub lines: BTreeMap<PathBuf, Vec<LineRange>>,
    pub lines_partial: bool,
}

impl Diff {
    pub fn read(root: &Path, merge_base: &str, head: Option<&str>) -> Result<Self, PortError> {
        let mut patch_args = vec![
            "diff",
            "--raw",
            "-z",
            "--patch",
            "--no-abbrev",
            "--relative",
            "--find-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=none",
            "--submodule=short",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--output-indicator-new=+",
            "--output-indicator-old=-",
            "--output-indicator-context= ",
            "--inter-hunk-context=0",
            "-U0",
            merge_base,
        ];
        patch_args.extend(head);
        patch_args.extend(["--", "."]);
        match git_ok(root, &patch_args) {
            Ok(bytes) => Self::parse_patch(&bytes),
            Err(patch_error) => {
                // Git can list paths and object IDs even when it cannot open a file for its patch.
                let mut raw_args = vec![
                    "diff",
                    "--raw",
                    "-z",
                    "--no-abbrev",
                    "--relative",
                    "--no-renames",
                    "--ignore-submodules=none",
                    merge_base,
                ];
                raw_args.extend(head);
                raw_args.extend(["--", "."]);
                let bytes = git_ok(root, &raw_args).map_err(|_| patch_error)?;
                let raw = bytes.strip_suffix(b"\0").unwrap_or(&bytes);
                Ok(Self {
                    changes: read_changes(raw)?,
                    lines: BTreeMap::new(),
                    lines_partial: true,
                })
            }
        }
    }

    fn parse_patch(bytes: &[u8]) -> Result<Self, PortError> {
        if bytes.is_empty() {
            return Ok(Self {
                changes: Vec::new(),
                lines: BTreeMap::new(),
                lines_partial: false,
            });
        }
        let boundary = bytes
            .windows(2)
            .position(|pair| pair == b"\0\0")
            .ok_or_else(invalid_diff)?;
        Ok(Self {
            changes: read_changes(&bytes[..boundary])?,
            lines: changed_lines(&bytes[boundary + 2..]),
            lines_partial: false,
        })
    }
}

fn read_changes(raw: &[u8]) -> Result<Vec<Change>, PortError> {
    let mut fields = raw
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    let mut changes = Vec::new();
    while let Some(header) = fields.next() {
        let header = std::str::from_utf8(header).map_err(|_| invalid_diff())?;
        let mut fields_header = header
            .strip_prefix(':')
            .ok_or_else(invalid_diff)?
            .split_whitespace();
        let before_mode = fields_header.next().ok_or_else(invalid_diff)?;
        let after_mode = fields_header.next().ok_or_else(invalid_diff)?;
        let before_id = fields_header.next().ok_or_else(invalid_diff)?;
        let after_id = fields_header.next().ok_or_else(invalid_diff)?;
        let status = fields_header.next().ok_or_else(invalid_diff)?;
        let old = path_from_git(fields.next().ok_or_else(invalid_diff)?);
        let new = if status.starts_with('R') || status.starts_with('C') {
            path_from_git(fields.next().ok_or_else(invalid_diff)?)
        } else {
            old.clone()
        };
        changes.push(Change {
            before: side(old, before_mode, before_id),
            after: side(new, after_mode, after_id),
        });
    }
    Ok(changes)
}

fn invalid_diff() -> PortError {
    PortError::new("Unexpected Git branch diff output")
}

fn side(path: PathBuf, mode: &str, oid: &str) -> Option<Side> {
    (mode != "000000").then(|| Side {
        path,
        blob: Blob {
            mode: mode.into(),
            oid: oid.into(),
        },
    })
}

fn changed_lines(patch: &[u8]) -> BTreeMap<PathBuf, Vec<LineRange>> {
    let mut ranges = BTreeMap::<_, Vec<_>>::new();
    let mut path = None;
    let mut in_header = false;
    for line in patch.split(|byte| *byte == b'\n') {
        if line.starts_with(b"diff --git ") {
            path = None;
            in_header = true;
        } else if let Some(name) = line.strip_prefix(b"+++ ").filter(|_| in_header) {
            path = target_path(name);
        } else if line.starts_with(b"@@ ") {
            in_header = false;
            if let Some(path) = &path {
                let found = parse_hunks(&String::from_utf8_lossy(line));
                if !found.is_empty() {
                    ranges.entry(path.clone()).or_default().extend(found);
                }
            }
        }
    }
    ranges
}

fn target_path(name: &[u8]) -> Option<PathBuf> {
    let name = name.strip_suffix(b"\t").unwrap_or(name);
    if let Some(quoted) = name.strip_prefix(b"\"") {
        let decoded = unquote(quoted.strip_suffix(b"\"")?)?;
        Some(path_from_git(decoded.strip_prefix(b"b/")?))
    } else {
        Some(path_from_git(name.strip_prefix(b"b/")?))
    }
}

fn unquote(quoted: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(quoted.len());
    let mut bytes = quoted.iter().copied();
    while let Some(byte) = bytes.next() {
        output.push(if byte == b'\\' {
            unescape(&mut bytes)?
        } else {
            byte
        });
    }
    Some(output)
}

fn unescape(bytes: &mut impl Iterator<Item = u8>) -> Option<u8> {
    let first = bytes.next()?;
    if (b'0'..=b'3').contains(&first) {
        return Some(octal(first)? * 64 + octal(bytes.next()?)? * 8 + octal(bytes.next()?)?);
    }
    let escapes = b"abtnvfr\\\"";
    let decoded = b"\x07\x08\t\n\x0b\x0c\r\\\"";
    escapes
        .iter()
        .position(|byte| *byte == first)
        .map(|index| decoded[index])
}

fn octal(byte: u8) -> Option<u8> {
    (b'0'..=b'7').contains(&byte).then(|| byte - b'0')
}
