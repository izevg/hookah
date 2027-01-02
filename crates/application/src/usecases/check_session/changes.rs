//! Discover checkable files and group projects sharing a root.
use super::CheckSession;
use crate::usecases::stop::policy::is_supported_source;
use hookah_domain::project::{Project, locate_project};
use hookah_domain::session::{ChangeSet, ProjectChanges};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(super) struct LocatedChanges {
    pub(super) located: Vec<(Project, PathBuf)>,
    pub(super) manifestless: Vec<PathBuf>,
    pub(super) errors: Vec<String>,
}

pub(super) fn groups_by_root(set: &ChangeSet) -> BTreeMap<&Path, Vec<&ProjectChanges>> {
    let mut by_root: BTreeMap<&Path, Vec<&ProjectChanges>> = BTreeMap::new();
    for group in set.groups() {
        by_root
            .entry(group.project.root.as_path())
            .or_default()
            .push(group);
    }

    by_root
}

impl CheckSession<'_> {
    /// Read-only discovery of the changed-file config directories `run` evaluates for `root`
    /// (before filtering). Falls back to `[root]` when there are no changed checkable files.
    pub fn discover_scopes(&self, root: &Path) -> Vec<PathBuf> {
        let Ok(found) = self.collect_changed_files(root) else {
            return vec![root.to_path_buf()];
        };
        let mut scopes = Vec::new();
        let dirs = found
            .located
            .iter()
            .map(|(project, file)| file.parent().unwrap_or(&project.root))
            .chain(
                found
                    .manifestless
                    .iter()
                    .map(|file| file.parent().unwrap_or(root)),
            );
        for dir in dirs {
            let dir = dir.to_path_buf();
            if !scopes.contains(&dir) {
                scopes.push(dir);
            }
        }
        if scopes.is_empty() {
            scopes.push(root.to_path_buf());
        }
        scopes
    }

    pub(super) fn collect_changed_files(
        &self,
        root: &Path,
    ) -> Result<LocatedChanges, crate::PortError> {
        let files = self.ports.changes.changed_files(root)?;
        let mut located = Vec::new();
        let mut manifestless = Vec::new();
        let mut errors = Vec::new();
        for file in files {
            match self.ports.locator.manifests_above(&file) {
                Err(e) => errors.push(format!("locating project: {e}")),
                Ok(manifests) => match locate_project(&file, &manifests) {
                    Some(p) if p.ecosystem.can_check(&file) => located.push((p, file)),
                    Some(_) => {}
                    None if is_supported_source(&file) => manifestless.push(file),
                    None => {}
                },
            }
        }
        Ok(LocatedChanges {
            located,
            manifestless,
            errors,
        })
    }
}
