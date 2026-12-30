use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::Path;
use std::process::Stdio;

use hookah_application::PortError;

use super::super::git::git_command;

const MAX_SOURCE_BYTES: u64 = 1024 * 1024;

pub(super) struct Blob {
    pub mode: String,
    pub oid: String,
}

impl Blob {
    fn is_source_file(&self) -> bool {
        matches!(self.mode.as_str(), "100644" | "100755")
    }

    pub fn is_submodule(&self) -> bool {
        self.mode == "160000"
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
        let (readable, mut contents) = check_blobs(root, ids)?;
        if readable.is_empty() {
            return Ok(Self(contents));
        }
        let output = batch(root, "--batch", readable.iter().copied())?;
        let mut remaining = output.as_slice();
        for id in readable {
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

type BlobContents = BTreeMap<String, Result<String, PortError>>;

fn check_blobs<'a>(
    root: &Path,
    ids: BTreeSet<&'a String>,
) -> Result<(Vec<&'a String>, BlobContents), PortError> {
    let output = batch(root, "--batch-check", ids.iter().copied())?;
    let text = std::str::from_utf8(&output).map_err(|_| invalid_batch())?;
    let mut lines = text.lines();
    let mut readable = Vec::new();
    let mut skipped = BTreeMap::new();
    for id in ids {
        let length = blob_length(id, lines.next().ok_or_else(invalid_batch)?)?;
        match length.and_then(check_size) {
            Ok(()) => readable.push(id),
            Err(error) => {
                skipped.insert(id.clone(), Err(error));
            }
        }
    }
    Ok((readable, skipped))
}

fn batch<'a>(
    root: &Path,
    mode: &str,
    ids: impl Iterator<Item = &'a String>,
) -> Result<Vec<u8>, PortError> {
    let input = ids.map(String::as_str).collect::<Vec<_>>().join("\n") + "\n";
    let mut child = git_command(root)
        .args(["cat-file", mode])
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

fn invalid_batch() -> PortError {
    PortError::new("Malformed Git batch response")
}

fn blob_length(id: &str, header: &str) -> Result<Result<u64, PortError>, PortError> {
    let (oid, detail) = header.split_once(' ').ok_or_else(invalid_batch)?;
    if oid != id {
        return Err(invalid_batch());
    }
    if detail == "missing" {
        return Ok(Err(PortError::new("Git blob is missing")));
    }
    let (kind, size) = detail.split_once(' ').ok_or_else(invalid_batch)?;
    if kind != "blob" {
        return Ok(Err(PortError::new("Git object is not a blob")));
    }
    Ok(Ok(size.parse().map_err(|_| invalid_batch())?))
}

fn read_entry<'a>(
    id: &str,
    bytes: &'a [u8],
) -> Result<(Result<String, PortError>, &'a [u8]), PortError> {
    let newline = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(invalid_batch)?;
    let header = std::str::from_utf8(&bytes[..newline]).map_err(|_| invalid_batch())?;
    let rest = &bytes[newline + 1..];
    let size = match blob_length(id, header)? {
        Ok(size) => usize::try_from(size).map_err(|_| invalid_batch())?,
        Err(error) => return Ok((Err(error), rest)),
    };
    let (content, tail) = rest.split_at_checked(size).ok_or_else(invalid_batch)?;
    let remaining = tail.strip_prefix(b"\n").ok_or_else(invalid_batch)?;
    Ok((decode(content), remaining))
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
    let resolved = dunce::canonicalize(&file).map_err(unreadable)?;
    if !metadata.is_file() || !resolved.starts_with(root) {
        return Err(PortError::new(
            "Working tree entry is not a regular file inside the worktree",
        ));
    }
    check_size(metadata.len())?;
    let file = std::fs::File::open(resolved).map_err(unreadable)?;
    read_bounded(file, unreadable)
}

fn read_bounded(
    reader: impl Read,
    map_err: impl FnOnce(std::io::Error) -> PortError,
) -> Result<String, PortError> {
    let mut bytes = Vec::new();
    let read = reader
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(map_err)?;
    check_size(read as u64)?;
    decode(&bytes)
}

fn check_size(size: u64) -> Result<(), PortError> {
    if size > MAX_SOURCE_BYTES {
        return Err(PortError::new(format!(
            "File exceeds the {MAX_SOURCE_BYTES}-byte branch source limit"
        )));
    }
    Ok(())
}

fn decode(bytes: &[u8]) -> Result<String, PortError> {
    if bytes.contains(&0) {
        return Err(PortError::new("Binary file"));
    }
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| PortError::new("File contents are not UTF-8"))
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn working_source_refuses_a_regular_file_through_an_outside_parent_symlink() {
        let dir = crate::ecosystems::node::detect::package::scratch::Scratch::new();
        let root = dir.path("tree");
        let outside = dir.path("tree-other");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("source.rs"), "fn outside() {}\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("alias")).unwrap();
        let root = dunce::canonicalize(root).unwrap();

        let error = working_source(&root, Path::new("alias/source.rs")).unwrap_err();

        assert_eq!(
            error.to_string(),
            "Working tree entry is not a regular file inside the worktree"
        );
    }

    #[test]
    fn blob_submodule_read_entry_path_and_size_bounds_are_enforced() {
        assert!(
            Blob {
                mode: "160000".into(),
                oid: "0".into(),
            }
            .is_submodule()
        );
        assert!(
            !Blob {
                mode: "100644".into(),
                oid: "0".into(),
            }
            .is_submodule()
        );

        let (entry, rest) = read_entry("abc", b"abc blob 5\nhello\ntail").unwrap();
        assert_eq!(entry.unwrap(), "hello");
        assert_eq!(rest, b"tail");

        assert!(check_path(Path::new("src/a.rs")).is_ok());
        assert!(check_path(Path::new("")).is_err());
        assert!(check_path(Path::new("../a.rs")).is_err());

        assert_eq!(MAX_SOURCE_BYTES, 1_048_576);
        assert!(check_size(MAX_SOURCE_BYTES).is_ok());
        assert!(check_size(MAX_SOURCE_BYTES + 1).is_err());

        let dir = crate::ecosystems::node::detect::package::scratch::Scratch::new();
        let root = dir.path("sizes");
        std::fs::create_dir(&root).unwrap();
        let exact = vec![b'x'; MAX_SOURCE_BYTES as usize];
        std::fs::write(root.join("exact.rs"), &exact).unwrap();
        let over = vec![b'x'; MAX_SOURCE_BYTES as usize + 1];
        std::fs::write(root.join("over.rs"), &over).unwrap();
        let root = dunce::canonicalize(root).unwrap();

        assert_eq!(
            working_source(&root, Path::new("exact.rs")).unwrap().len(),
            MAX_SOURCE_BYTES as usize
        );
        assert!(working_source(&root, Path::new("over.rs")).is_err());

        // Exercises the post-open read bound independently of metadata.len() (TOCTOU growth).
        let to_err = |e: std::io::Error| PortError::new(e.to_string());
        assert_eq!(
            read_bounded(exact.as_slice(), to_err).unwrap().len(),
            MAX_SOURCE_BYTES as usize
        );
        assert!(read_bounded(over.as_slice(), to_err).is_err());
    }
}
