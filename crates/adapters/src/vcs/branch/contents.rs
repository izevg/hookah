use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use hookah_application::PortError;

use super::super::git::git_command;

pub(super) struct Blob {
    pub mode: String,
    pub oid: String,
}

impl Blob {
    fn is_source_file(&self) -> bool {
        matches!(self.mode.as_str(), "100644" | "100755")
    }
}

pub(super) struct Blobs(BTreeMap<String, Result<String, PortError>>);

impl Blobs {
    pub fn read<'a>(root: &Path, blobs: impl Iterator<Item = &'a Blob>) -> Result<Self, PortError> {
        let ids: BTreeSet<_> = blobs
            .filter(|blob| blob.is_source_file())
            .map(|blob| &blob.oid)
            .collect();
        if ids.is_empty() {
            return Ok(Self(BTreeMap::new()));
        }
        let input = ids
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let output = batch(root, input)?;
        let mut remaining = output.as_slice();
        let mut contents = BTreeMap::new();
        for id in ids {
            let (source, rest) = read_entry(id, remaining)?;
            contents.insert(id.clone(), source);
            remaining = rest;
        }
        Ok(Self(contents))
    }

    pub fn source(&self, path: &Path, blob: &Blob) -> Result<String, PortError> {
        check_path(path)?;
        if !blob.is_source_file() {
            return Err(PortError::new("Git entry is not a regular file"));
        }
        self.0
            .get(&blob.oid)
            .cloned()
            .unwrap_or_else(|| Err(PortError::new("Git blob is missing")))
    }
}

fn batch(root: &Path, input: String) -> Result<Vec<u8>, PortError> {
    let mut child = git_command(root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| PortError::new(format!("Cannot read Git blobs: {error}")))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| PortError::new("Missing Git batch input"))?;
    let output = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input.as_bytes()));
        let output = child.wait_with_output();
        if writer.join().is_ok_and(|result| result.is_ok()) {
            output.map_err(|error| PortError::new(format!("Cannot read Git blobs: {error}")))
        } else {
            Err(PortError::new("Cannot send Git blob IDs"))
        }
    })?;
    if !output.status.success() {
        return Err(PortError::new(format!(
            "Cannot read Git blobs: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

fn read_entry<'a>(
    id: &str,
    bytes: &'a [u8],
) -> Result<(Result<String, PortError>, &'a [u8]), PortError> {
    let invalid = || PortError::new("Malformed Git batch response");
    let newline = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(invalid)?;
    let header = std::str::from_utf8(&bytes[..newline]).map_err(|_| invalid())?;
    let rest = &bytes[newline + 1..];
    let (oid, detail) = header.split_once(' ').ok_or_else(invalid)?;
    if oid != id {
        return Err(invalid());
    }
    if detail == "missing" {
        return Ok((Err(PortError::new("Git blob is missing")), rest));
    }
    let (kind, size) = detail.split_once(' ').ok_or_else(invalid)?;
    let size = size.parse::<usize>().map_err(|_| invalid())?;
    let (content, tail) = rest.split_at_checked(size).ok_or_else(invalid)?;
    let remaining = tail.strip_prefix(b"\n").ok_or_else(invalid)?;
    let source = if kind == "blob" {
        decode(content)
    } else {
        Err(PortError::new("Git object is not a blob"))
    };
    Ok((source, remaining))
}

fn check_path(path: &Path) -> Result<(), PortError> {
    if path.to_str().is_none() {
        return Err(PortError::new("File path is not UTF-8"));
    }
    if path.as_os_str().is_empty()
        || !path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return Err(PortError::new("Expected a worktree-relative file path"));
    }
    Ok(())
}

pub(super) fn working_source(root: &Path, path: &Path) -> Result<String, PortError> {
    check_path(path)?;
    let file = root.join(path);
    let unreadable = |error| PortError::new(format!("Cannot read working tree file: {error}"));
    let metadata = std::fs::symlink_metadata(&file).map_err(unreadable)?;
    if !metadata.is_file()
        || !dunce::canonicalize(&file)
            .map_err(unreadable)?
            .starts_with(root)
    {
        return Err(PortError::new(
            "Working tree entry is not a regular file inside the worktree",
        ));
    }
    decode(&std::fs::read(file).map_err(unreadable)?)
}

fn decode(bytes: &[u8]) -> Result<String, PortError> {
    if bytes.contains(&0) {
        return Err(PortError::new("Binary file"));
    }
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| PortError::new("File contents are not UTF-8"))
}
