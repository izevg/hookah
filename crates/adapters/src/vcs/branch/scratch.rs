use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hookah_application::PortError;

use super::super::git::{git_ok, path_from_git};

const SCRATCH_DIR: &str = "branch-scratch";

pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub fn try_new(root: &Path) -> Result<Option<Self>, PortError> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let Some(project_dir) = crate::store::cache_dir::try_project_cache_dir(root)? else {
            return Ok(None);
        };
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let parent = project_dir.join(SCRATCH_DIR);
        create_private_dir(&parent, true)?;
        let path = parent.join(format!(
            "hookah-branch-{}-{stamp}-{sequence}",
            std::process::id()
        ));
        create_private_dir(&path, false)?;
        Ok(Some(Self(path)))
    }

    pub fn excluded_prefixes(root: &Path) -> Vec<PathBuf> {
        let Some(project_dir) = crate::store::cache_dir::try_project_cache_path(root) else {
            return Vec::new();
        };
        let parent = project_dir.join(SCRATCH_DIR);
        let canonical_root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let mut prefixes = Vec::new();
        for candidate in [
            Some(parent.clone()),
            canonicalize_existing_ancestor(&parent),
        ]
        .into_iter()
        .flatten()
        {
            push_relative_prefix(&mut prefixes, &candidate, root);
            push_relative_prefix(&mut prefixes, &candidate, &canonical_root);
        }
        prefixes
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

fn push_relative_prefix(prefixes: &mut Vec<PathBuf>, candidate: &Path, base: &Path) {
    if let Ok(rel) = candidate.strip_prefix(base)
        && !rel.as_os_str().is_empty()
        && !prefixes.iter().any(|existing| existing == rel)
    {
        prefixes.push(rel.to_path_buf());
    }
}

fn canonicalize_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut tail = Vec::new();
    let mut current = path;
    loop {
        if let Ok(mut resolved) = dunce::canonicalize(current) {
            for part in tail.into_iter().rev() {
                resolved.push(part);
            }
            return Some(resolved);
        }
        tail.push(current.file_name()?.to_os_string());
        current = current.parent()?;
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

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    use super::*;

    struct ScratchObservation {
        parent_mode: u32,
        run_dir_mode: u32,
        run_dir_existed_before_drop: bool,
        run_dir_exists_after_drop: bool,
        parent_empty_after_drop: bool,
    }

    fn parse_observation(line: &str) -> ScratchObservation {
        let parts: Vec<&str> = line.split(':').collect();
        assert_eq!(parts.len(), 5, "unexpected observation line: {line}");
        ScratchObservation {
            parent_mode: parts[0].parse().unwrap(),
            run_dir_mode: parts[1].parse().unwrap(),
            run_dir_existed_before_drop: parts[2].parse().unwrap(),
            run_dir_exists_after_drop: parts[3].parse().unwrap(),
            parent_empty_after_drop: parts[4].parse().unwrap(),
        }
    }

    fn observe_scratch_under_umask_022(test_name: &str) -> ScratchObservation {
        const CHILD_ROOT: &str = "HOOKAH_TEST_SCRATCH_CHILD";
        const MARKER: &str = "SCRATCH_OBS:";
        if let Some(repo_root) = std::env::var_os(CHILD_ROOT).map(PathBuf::from) {
            let scratch = Scratch::try_new(&repo_root).unwrap().unwrap();
            let run_dir = scratch.path().to_path_buf();
            let parent = run_dir.parent().unwrap().to_path_buf();
            let parent_mode = fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
            let run_dir_mode = fs::metadata(&run_dir).unwrap().permissions().mode() & 0o777;
            let run_dir_existed_before_drop = run_dir.exists();
            drop(scratch);
            let run_dir_exists_after_drop = run_dir.exists();
            let parent_empty_after_drop = fs::read_dir(&parent).unwrap().next().is_none();
            println!(
                "{MARKER}{parent_mode}:{run_dir_mode}:{run_dir_existed_before_drop}:{run_dir_exists_after_drop}:{parent_empty_after_drop}"
            );
            let _ = io::stdout().flush();
            std::process::exit(0);
        }

        let base = std::env::temp_dir().join(format!("hookah-scratch-perm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo_root = base.join("repo");
        let cache = base.join("cache");
        fs::create_dir_all(&repo_root).unwrap();
        let exe = std::env::current_exe().unwrap();

        let output = Command::new("sh")
            .args([
                "-c",
                "umask 022 && exec \"$1\" --exact \"$2\" --nocapture",
                "_",
            ])
            .arg(&exe)
            .arg(test_name)
            .env(CHILD_ROOT, &repo_root)
            .env("HOOKAH_CACHE_DIR", &cache)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&base);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "child failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        let line = stdout
            .lines()
            .find_map(|entry| entry.strip_prefix(MARKER))
            .unwrap_or_else(|| {
                panic!("missing scratch observation\nstdout:\n{stdout}\nstderr:\n{stderr}")
            });
        parse_observation(line)
    }

    #[test]
    fn scratch_parent_and_run_dir_use_0700_under_umask_022_and_clean_up_on_drop() {
        let obs = observe_scratch_under_umask_022(
            "vcs::branch::scratch::tests::scratch_parent_and_run_dir_use_0700_under_umask_022_and_clean_up_on_drop",
        );

        assert_eq!(
            obs.parent_mode, 0o700,
            "parent mode was {:04o}",
            obs.parent_mode
        );
        assert_eq!(
            obs.run_dir_mode, 0o700,
            "run_dir mode was {:04o}",
            obs.run_dir_mode
        );
        assert!(
            obs.run_dir_existed_before_drop,
            "run_dir did not exist before drop"
        );
        assert!(
            !obs.run_dir_exists_after_drop,
            "run_dir still exists after drop"
        );
        assert!(
            obs.parent_empty_after_drop,
            "parent was not empty after drop"
        );
    }
}
