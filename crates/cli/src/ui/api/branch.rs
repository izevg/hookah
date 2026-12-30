use std::path::Path;

use serde_json::Value;

use super::{Dashboard, Error, finding_details, wiring, worktrees::git};
use crate::slop::branch::{BASE_REF_ERROR, document, valid_base};

impl Dashboard {
    pub(in crate::ui) fn branch_refs(&self, worktree: Option<&str>) -> Result<Value, Error> {
        let tree = self.select(worktree)?;
        let refs = git(
            &tree.path,
            &[
                "for-each-ref",
                "--sort=-committerdate",
                "--format=%(refname:short)%09%(symref)",
                "refs/heads",
                "refs/remotes",
            ],
        )
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| {
            Error::InvalidComparison("Could not list Git branches in this worktree".into())
        })?;
        let names: Vec<_> = refs
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(name, target)| target.is_empty() && valid_base(name))
            .map(|(name, _)| name)
            .collect();
        Ok(serde_json::json!({ "refs": names }))
    }

    pub(in crate::ui) fn branch(
        &self,
        worktree: Option<&str>,
        base: &str,
        include_uncommitted: bool,
    ) -> Result<Value, Error> {
        let tree = self.select(worktree)?;
        if !valid_base(base) {
            return Err(Error::InvalidComparison(BASE_REF_ERROR.into()));
        }
        let audit = wiring::build()
            .branch_audit()
            .run(&tree.path, base, include_uncommitted)
            .map_err(|error| Error::InvalidComparison(error.to_string()))?;
        let mut report = document(&audit, None, self.limit);
        report["after_finding_details"] = finding_details(&audit.after.findings);
        Ok(report)
    }
}

pub(super) fn detect_default_base(root: &Path) -> Option<String> {
    let head = commit(root, "HEAD")?;
    let upstream = git(
        root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    );
    let remote = git(
        root,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    );
    [ref_name(upstream), ref_name(remote)]
        .into_iter()
        .flatten()
        .find(|name| commit(root, name).is_some_and(|candidate| candidate != head))
        .or_else(|| local_base(root, &head))
}

fn local_base(root: &Path, head: &[u8]) -> Option<String> {
    ["main", "master"].into_iter().find_map(|name| {
        let reference = format!("refs/heads/{name}");
        let candidate = commit(root, &reference).filter(|commit| commit != head)?;
        if commit(root, name).as_ref() == Some(&candidate) {
            Some(name.into())
        } else {
            Some(reference)
        }
    })
}

fn ref_name(bytes: Option<Vec<u8>>) -> Option<String> {
    let mut name = String::from_utf8(bytes?).ok()?;
    name.truncate(name.trim_end().len());
    valid_base(&name).then_some(name)
}

fn commit(root: &Path, name: &str) -> Option<Vec<u8>> {
    git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ],
    )
}
