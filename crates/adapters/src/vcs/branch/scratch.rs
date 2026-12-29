use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hookah_application::PortError;

use super::super::git::{git_ok, path_from_git};

pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "hookah-branch-{}-{stamp}-{sequence}",
            std::process::id()
        ));
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path)?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn copy_index(&self, root: &Path) -> Result<PathBuf, PortError> {
        let output = git_ok(
            root,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?;
        let index = path_from_git(output.strip_suffix(b"\n").unwrap_or(&output));
        let copy = self.0.join("index");
        match fs::copy(index, &copy) {
            Ok(_) => Ok(copy),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(copy),
            Err(error) => Err(PortError::new(format!("Cannot copy Git index: {error}"))),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
