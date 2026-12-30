//! Target grouping and nested sub-project discovery for external sloppiness audits.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hookah_domain::project::{Ecosystem, Manifest, Project, locate_project};
use hookah_domain::slop::ExternalSlopEngine;

use crate::Ports;

/// Target selected for external sloppiness analysis, relative to the audit root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) enum ExternalTarget {
    File(PathBuf),
    Dir(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GroupedTarget {
    File(String),
    Dir(String),
}

struct DirContext<'a> {
    ports: &'a Ports<'a>,
    root_project: &'a Project,
    abs_dir: &'a Path,
    rel_str: &'a str,
}

#[derive(Default)]
struct ResolveCaches {
    manifests: BTreeMap<PathBuf, Vec<Manifest>>,
    inferred: BTreeMap<(PathBuf, Ecosystem), bool>,
}

pub(super) fn group_targets(
    ports: &Ports<'_>,
    root_project: &Project,
    targets: &[ExternalTarget],
    discovered_files: &[PathBuf],
) -> BTreeMap<Project, Vec<GroupedTarget>> {
    let mut groups: BTreeMap<Project, Vec<GroupedTarget>> = BTreeMap::new();
    for target in targets {
        match target {
            ExternalTarget::File(rel) => {
                let (project, rel_target) = resolve_file_project(ports, root_project, rel);
                push_unique(
                    groups.entry(project).or_default(),
                    GroupedTarget::File(rel_target),
                );
            }
            ExternalTarget::Dir(rel) => {
                add_dir_targets(ports, root_project, rel, discovered_files, &mut groups);
            }
        }
    }
    groups
}

fn add_dir_targets(
    ports: &Ports<'_>,
    root_project: &Project,
    rel: &Path,
    discovered_files: &[PathBuf],
    groups: &mut BTreeMap<Project, Vec<GroupedTarget>>,
) {
    let rel_str = normalize_rel(rel);
    let is_root = rel_str == ".";
    let abs_dir = if is_root {
        root_project.root.clone()
    } else {
        root_project.root.join(&rel_str)
    };
    let ctx = DirContext {
        ports,
        root_project,
        abs_dir: &abs_dir,
        rel_str: &rel_str,
    };
    let mut caches = ResolveCaches::default();
    for file_rel in discovered_files {
        if !is_root && !file_rel.starts_with(rel) {
            continue;
        }
        let Some(file_eco) = file_ecosystem(file_rel) else {
            continue;
        };
        if let Some((project, target)) =
            resolve_discovered_dir(&ctx, file_rel, file_eco, &mut caches)
        {
            push_unique(
                groups.entry(project).or_default(),
                GroupedTarget::Dir(target),
            );
        }
    }
}

fn resolve_discovered_dir(
    ctx: &DirContext<'_>,
    file_rel: &Path,
    file_eco: Ecosystem,
    caches: &mut ResolveCaches,
) -> Option<(Project, String)> {
    let abs_file = ctx.root_project.root.join(file_rel);
    let manifests = manifests_for_file(ctx.ports, &abs_file, &mut caches.manifests);
    let Some(located) = locate_project(&abs_file, manifests) else {
        return find_inferred_project(ctx, &abs_file, &ctx.root_project.root, file_eco, caches);
    };
    if located.ecosystem.can_check(file_rel) {
        if located.root.starts_with(&ctx.root_project.root) {
            let target = dir_target_for(&located.root, ctx.abs_dir, ctx.rel_str);
            return Some((located, target));
        }
        let scoped = Project {
            root: ctx.root_project.root.clone(),
            ecosystem: located.ecosystem,
            manifests: located.manifests,
        };
        return Some((scoped, ctx.rel_str.to_owned()));
    }
    let base_root = if located.root.starts_with(&ctx.root_project.root) {
        located.root.as_path()
    } else {
        ctx.root_project.root.as_path()
    };
    // If `located` already manifests a different ecosystem sharing the same external engine
    // (e.g. a CMake C++ root with `polyscan.toml` containing a stray `app.js` without
    // `package.json`), do not invent a phantom project inside `located`'s tree for `file_eco`.
    let manifested_at_root = located.manifests.iter().any(|m| m.ecosystem == file_eco);
    let same_engine = ExternalSlopEngine::for_ecosystem(file_eco)
        == ExternalSlopEngine::for_ecosystem(located.ecosystem);
    if !manifested_at_root && same_engine {
        return None;
    }
    find_inferred_project(ctx, &abs_file, base_root, file_eco, caches)
}

fn find_inferred_project(
    ctx: &DirContext<'_>,
    abs_file: &Path,
    base_root: &Path,
    ecosystem: Ecosystem,
    caches: &mut ResolveCaches,
) -> Option<(Project, String)> {
    if let Some(parent) = abs_file.parent() {
        for dir in parent.ancestors() {
            if dir == base_root || !dir.starts_with(base_root) {
                break;
            }
            if has_local_external_config(ctx.ports, dir, ecosystem, &mut caches.inferred) {
                let sub = Project {
                    root: dir.to_path_buf(),
                    ecosystem,
                    manifests: Vec::new(),
                };
                return Some((sub, dir_target_for(dir, ctx.abs_dir, ctx.rel_str)));
            }
        }
    }
    let fallback = Project {
        root: base_root.to_path_buf(),
        ecosystem,
        manifests: Vec::new(),
    };
    Some((
        fallback,
        dir_target_for(base_root, ctx.abs_dir, ctx.rel_str),
    ))
}

fn has_local_external_config(
    ports: &Ports<'_>,
    dir: &Path,
    ecosystem: Ecosystem,
    cache: &mut BTreeMap<(PathBuf, Ecosystem), bool>,
) -> bool {
    let key = (dir.to_path_buf(), ecosystem);
    if let Some(&configured) = cache.get(&key) {
        return configured;
    }
    let probe = Project {
        root: dir.to_path_buf(),
        ecosystem,
        manifests: Vec::new(),
    };
    let configured = ports
        .detector
        .detect_external_slop(&probe)
        .is_ok_and(|tc| !tc.is_empty());
    cache.insert(key, configured);
    configured
}

fn manifests_for_file<'a>(
    ports: &Ports<'_>,
    abs_file: &Path,
    cache: &'a mut BTreeMap<PathBuf, Vec<Manifest>>,
) -> &'a [Manifest] {
    let key = abs_file.parent().unwrap_or(abs_file).to_path_buf();
    cache
        .entry(key)
        .or_insert_with(|| ports.locator.manifests_above(abs_file).unwrap_or_default())
        .as_slice()
}

fn resolve_file_project(
    ports: &Ports<'_>,
    root_project: &Project,
    rel: &Path,
) -> (Project, String) {
    let abs = root_project.root.join(rel);
    if let Ok(manifests) = ports.locator.manifests_above(&abs)
        && let Some(located) = locate_project(&abs, &manifests)
    {
        if located.root.starts_with(&root_project.root)
            && let Ok(sub_rel) = located.relative(&abs)
        {
            return (located, normalize_rel(&sub_rel));
        }
        let scoped = Project {
            root: root_project.root.clone(),
            ecosystem: located.ecosystem,
            manifests: located.manifests,
        };
        return (scoped, normalize_rel(rel));
    }
    (root_project.clone(), normalize_rel(rel))
}

fn dir_target_for(project_root: &Path, abs_dir: &Path, fallback: &str) -> String {
    if abs_dir.starts_with(project_root) {
        abs_dir
            .strip_prefix(project_root)
            .map(normalize_rel)
            .unwrap_or_else(|_| fallback.to_owned())
    } else {
        ".".to_owned()
    }
}

fn file_ecosystem(path: &Path) -> Option<Ecosystem> {
    Ecosystem::ALL
        .iter()
        .copied()
        .find(|eco| eco.can_check(path))
}

fn normalize_rel(rel: &Path) -> String {
    let text = rel.to_string_lossy().replace('\\', "/");
    if text.is_empty() || text == "." {
        ".".to_owned()
    } else {
        text
    }
}

pub(super) fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}
