use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{Dashboard, Error};

#[derive(Debug)]
pub(super) struct Worktree {
    pub(super) path: PathBuf,
    pub(super) branch: Option<String>,
}

impl Dashboard {
    pub(super) fn select(&self, input: Option<&str>) -> Result<Worktree, Error> {
        let requested = match input {
            Some("") => return Err(Error::Forbidden),
            Some(path) => canonical(&self.root.join(path)).ok_or(Error::Forbidden)?,
            None => self.root.clone(),
        };
        if requested == self.root {
            return Ok(self.current());
        }
        self.trees()
            .into_iter()
            .find(|tree| tree.path == requested)
            .ok_or(Error::Forbidden)
    }

    pub(super) fn trees(&self) -> Vec<Worktree> {
        let mut trees = git(&self.root, &["worktree", "list", "--porcelain", "-z"])
            .map_or_else(Vec::new, |bytes| {
                parse_trees(&String::from_utf8_lossy(&bytes))
            });
        let common_dir = |path: &Path| {
            git(
                path,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
        };
        let repository = common_dir(&self.root);
        trees.retain(|tree| {
            tree.path == self.root
                || repository
                    .as_ref()
                    .is_some_and(|repo| common_dir(&tree.path).as_ref() == Some(repo))
        });
        if !trees.iter().any(|tree| tree.path == self.root) {
            trees.insert(0, self.current());
        }
        trees
    }
    fn current(&self) -> Worktree {
        let branch = git(&self.root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .map(|bytes| String::from_utf8_lossy(&bytes).trim_end().to_owned());
        Worktree {
            path: self.root.clone(),
            branch,
        }
    }
}

impl Worktree {
    pub(super) fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
}

pub(super) fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

pub(super) fn parse_trees(text: &str) -> Vec<Worktree> {
    text.split("\0\0")
        .filter_map(|record| {
            let mut fields = record.split('\0');
            let path = fields.next()?.strip_prefix("worktree ")?;
            let mut branch = None;
            for field in fields {
                if field == "bare" || field.starts_with("prunable ") {
                    return None;
                }
                if let Some(name) = field.strip_prefix("branch refs/heads/") {
                    branch = Some(name.to_owned());
                }
            }
            let path = canonical(Path::new(path))?;
            Some(Worktree { path, branch })
        })
        .collect()
}

fn canonical(path: &Path) -> Option<PathBuf> {
    let path = std::fs::canonicalize(path).ok()?;
    path.is_dir()
        .then(|| hookah_harness::protocol::canonical_dir(&path))
}

pub(super) fn changed_files(root: &Path) -> usize {
    git(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ],
    )
    .map_or(0, |bytes| bytes.iter().filter(|byte| **byte == 0).count())
}
