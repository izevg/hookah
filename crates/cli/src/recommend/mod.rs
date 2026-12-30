//! `hookah recommend`: print curated stack-harness recommendations.
//!
//! Auto-detects the ecosystem(s) under `--root` (or the current directory) and highlights which
//! check kinds are already configured versus missing. Falls back to all ecosystems when no
//! project is detected or when `--all` is passed.

mod render;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use hookah_application::ports::ProjectLocator;
use hookah_domain::project::{Project, locate_project};
use hookah_domain::toolchain::{CheckKind, StackId, all_stacks, recommendation_for};

use crate::args::RecommendArgs;
use crate::wiring;

const NESTED_DEPTH: usize = 2;

/// Runs `hookah recommend` and returns the exit code.
pub fn run(args: &RecommendArgs) -> i32 {
    let explicit = match args.ecosystem.as_deref() {
        Some(raw) => match StackId::from_name(raw) {
            Some(id) => Some(id),
            None => {
                let _ = writeln!(
                    std::io::stderr(),
                    "hookah: recommend: unknown ecosystem {raw:?} (expected: node, python, rust, java, php, cpp)"
                );
                return 2;
            }
        },
        None => None,
    };

    let root = resolve_root(args.root.as_deref());
    let detected = if explicit.is_some() || args.all {
        BTreeMap::new()
    } else {
        detect_stacks(&root)
    };

    let stacks = select_stacks(explicit, args.all, &detected);
    let output = if args.json {
        render::json(&stacks, &detected)
    } else {
        render::text(&stacks, &detected)
    };
    let _ = write!(std::io::stdout(), "{output}");
    0
}

fn resolve_root(root: Option<&Path>) -> PathBuf {
    let dir = root.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    std::path::absolute(&dir).unwrap_or(dir)
}

fn detect_stacks(root: &Path) -> BTreeMap<StackId, BTreeSet<CheckKind>> {
    let adapters = wiring::build();
    let ports = adapters.ports();
    let projects = discover_projects(ports.locator, root);
    let mut detected: BTreeMap<StackId, BTreeSet<CheckKind>> = BTreeMap::new();
    for project in &projects {
        let Ok(toolchain) = ports.detector.detect(project) else {
            continue;
        };
        let has_nested_child = projects
            .iter()
            .any(|other| other.root != project.root && other.root.starts_with(&project.root));
        if has_nested_child && toolchain.is_empty() {
            continue;
        }
        let kinds = detected
            .entry(StackId::from_ecosystem(project.ecosystem))
            .or_default();
        for tool in toolchain.tools() {
            kinds.insert(tool.kind);
        }
    }
    detected
}

fn discover_projects(locator: &dyn ProjectLocator, root: &Path) -> Vec<Project> {
    let mut dirs = vec![root.to_path_buf()];
    if let Ok(nested) = locator.nested_roots(root, NESTED_DEPTH) {
        dirs.extend(nested);
    }
    let mut projects: Vec<Project> = Vec::new();
    for dir in dirs {
        let probe = dir.join("_");
        let Ok(manifests) = locator.manifests_above(&probe) else {
            continue;
        };
        if let Some(project) = locate_project(&probe, &manifests)
            && !projects
                .iter()
                .any(|existing| existing.root == project.root)
        {
            projects.push(project);
        }
    }
    projects
}

fn select_stacks(
    explicit: Option<StackId>,
    all: bool,
    detected: &BTreeMap<StackId, BTreeSet<CheckKind>>,
) -> Vec<&'static hookah_domain::toolchain::StackRecommendation> {
    if let Some(id) = explicit {
        return vec![recommendation_for(id)];
    }
    if all || detected.is_empty() {
        return all_stacks().iter().collect();
    }
    detected.keys().map(|&id| recommendation_for(id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_ecosystem_overrides_detection() {
        let mut detected = BTreeMap::new();
        detected.insert(StackId::Rust, BTreeSet::new());
        let chosen = select_stacks(Some(StackId::Python), false, &detected);
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].id, StackId::Python);
    }

    #[test]
    fn empty_detection_or_all_flag_returns_every_stack() {
        let empty = BTreeMap::new();
        assert_eq!(select_stacks(None, false, &empty).len(), 6);

        let mut detected = BTreeMap::new();
        detected.insert(StackId::Node, BTreeSet::new());
        assert_eq!(select_stacks(None, true, &detected).len(), 6);
        let scoped = select_stacks(None, false, &detected);
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].id, StackId::Node);
    }
}
