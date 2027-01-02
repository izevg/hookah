use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::ecosystems::output::normalize;

use super::{CompilationDatabase, CompileEntry, canonical_key, is_compiled_source};

/// Outcome of selecting project TUs for a whole-project baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BaselineTuSelection {
    /// Complete list of project-owned compiled TUs within the configured limit.
    Complete(Vec<String>),
    /// Project has more eligible TUs than `limit`; baseline cannot cover every TU.
    ExceedsLimit { limit: usize },
}

impl CompilationDatabase {
    /// Returns all project-relative compiled TUs inside `project_root`, or `ExceedsLimit` when
    /// the count exceeds `limit`.
    pub(crate) fn select_project_tus(
        &self,
        project_root: &Path,
        limit: usize,
    ) -> BaselineTuSelection {
        let root_key = canonical_key(project_root);
        let build_key = canonical_key(&self.location.build_dir);
        let exclude_build = build_key != root_key && build_key.starts_with(&root_key);
        let mut tus = BTreeSet::new();
        for entry in self.unique_entries() {
            if let Some(rel) = eligible_baseline_rel(entry, &root_key, &build_key, exclude_build) {
                tus.insert(rel);
                if tus.len() > limit {
                    return BaselineTuSelection::ExceedsLimit { limit };
                }
            }
        }
        BaselineTuSelection::Complete(tus.into_iter().collect())
    }

    /// Returns up to `limit` project-relative compiled TUs inside `project_root` for baseline
    /// checks. Returns empty if no TUs qualify or if the count exceeds `limit`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn project_tus(&self, project_root: &Path, limit: usize) -> Vec<String> {
        match self.select_project_tus(project_root, limit) {
            BaselineTuSelection::Complete(tus) => tus,
            BaselineTuSelection::ExceedsLimit { .. } => Vec::new(),
        }
    }
}

fn eligible_baseline_rel(
    entry: &CompileEntry,
    root_key: &Path,
    build_key: &Path,
    exclude_build: bool,
) -> Option<String> {
    if !is_compiled_source(&entry.file) {
        return None;
    }
    let file_key = canonical_key(&entry.file);
    if exclude_build && file_key.starts_with(build_key) {
        return None;
    }
    let rel_key = file_key.strip_prefix(root_key).ok()?;
    if is_generated_rel_path(rel_key, cfg!(windows)) {
        return None;
    }
    Some(display_relative_path(&entry.file, rel_key))
}

pub(super) fn display_relative_path(entry_file: &Path, rel_key: &Path) -> String {
    let display_abs = dunce::canonicalize(entry_file).unwrap_or_else(|_| normalize(entry_file));
    let rel_len = rel_key.components().count();
    let abs_parts: Vec<Component<'_>> = display_abs.components().collect();
    if let Some(start) = abs_parts.len().checked_sub(rel_len) {
        let mut rel = PathBuf::new();
        for comp in &abs_parts[start..] {
            rel.push(comp.as_os_str());
        }
        return rel.to_string_lossy().replace('\\', "/");
    }
    rel_key.to_string_lossy().replace('\\', "/")
}

pub(super) fn is_generated_rel_path(rel: &Path, ignore_case: bool) -> bool {
    rel.components().any(|comp| match comp {
        Component::Normal(part) => part
            .to_str()
            .is_some_and(|name| is_generated_component(name, ignore_case)),
        Component::ParentDir | Component::RootDir | Component::Prefix(_) => true,
        Component::CurDir => false,
    })
}

fn is_generated_component(name: &str, ignore_case: bool) -> bool {
    if ignore_case {
        let lower = name.to_ascii_lowercase();
        matches!(lower.as_str(), "cmakefiles" | "_deps" | "build")
            || lower.starts_with("cmake-build-")
    } else {
        matches!(name, "CMakeFiles" | "_deps" | "build") || name.starts_with("cmake-build-")
    }
}
