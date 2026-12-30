use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hookah_application::PortError;

use super::super::git::{git_ok, path_from_git};

pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub fn new(root: &Path) -> Result<Self, PortError> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let parent = crate::store::cache_dir::project_cache_dir(root)?.join("branch-scratch");
        create_private_dir(&parent, true)?;
        let path = parent.join(format!(
            "hookah-branch-{}-{stamp}-{sequence}",
            std::process::id()
        ));
        create_private_dir(&path, false)?;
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

fn create_private_dir(path: &Path, recursive: bool) -> Result<(), PortError> {
    let mut builder = DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path).map_err(|error| {
        PortError::new(format!(
            "Cannot create Git snapshot scratch directory: {error}"
        ))
    })
}
