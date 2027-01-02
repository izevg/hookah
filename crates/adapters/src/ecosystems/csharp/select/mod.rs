//! Selection targets name a test project, optionally followed by a class.
pub(super) mod mutation;
mod runner;

use super::graph::{CsProject, Graph, extension};
use crate::ecosystems::output::relative;
use hookah_domain::toolchain::{TestSelection, Tool};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(super) fn generated(path: &Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    name.ends_with(".g.cs")
        || name.ends_with(".designer.cs")
        || name
            .split(['/', '\\'])
            .any(|part| matches!(part, "obj" | "bin"))
}

fn source(path: &Path, project: &CsProject) -> bool {
    path.strip_prefix(project.dir())
        .is_ok_and(|rel| extension(rel, "cs") && !generated(rel))
}

fn heavy(path: &Path, root: &Path) -> bool {
    // A solution may list sibling projects. Ignore ancestors shared with the solution.
    let rel = relative(root, &path.to_string_lossy());
    rel.to_string_lossy()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| {
            let word = part.to_ascii_lowercase();
            let stem = word
                .strip_suffix("tests")
                .or_else(|| word.strip_suffix("test"))
                .unwrap_or(&word);
            ["integration", "e2e", "endtoend", "functional", "acceptance"]
                .iter()
                .any(|marker| {
                    stem.strip_suffix(marker).is_some_and(|before| {
                        before.is_empty()
                            || part
                                .as_bytes()
                                .get(before.len())
                                .is_some_and(u8::is_ascii_uppercase)
                    })
                })
        })
}

fn stem(path: &Path) -> &str {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}

fn classes(text: &str) -> Vec<&str> {
    let tokens: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .collect();
    tokens
        .windows(2)
        .filter(|w| w[0] == "class")
        .map(|w| w[1])
        .collect()
}

fn mirrors(name: &str, source: &Path) -> bool {
    extension(source, "cs")
        && (name.strip_suffix("Tests") == Some(stem(source))
            || name.strip_suffix("Test") == Some(stem(source)))
}

fn candidates(file: &Path, arch: bool) -> Vec<(String, bool)> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut types = classes(&text);
    if types.is_empty() {
        types.push(stem(file));
    }
    types
        .into_iter()
        .map(|name| {
            let architecture = arch
                && (name.contains("Arch")
                    || text.contains("NetArchTest")
                    || text.contains("ArchUnitNET"));
            (name.to_owned(), architecture)
        })
        .collect()
}

fn select_classes(test: &CsProject, changed: &[&Path], root: &Path) -> Option<BTreeSet<String>> {
    let sources = test.sources();
    let mixed = sources.iter().any(|p| heavy(p, root));
    let mut light = BTreeSet::new();
    let mut selected = BTreeSet::new();
    let mut unmatched: BTreeSet<_> = changed.iter().copied().collect();
    let mut need_arch = test.architecture();
    for file in sources
        .into_iter()
        .filter(|p| source(p, test) && !heavy(p, root))
    {
        for (name, arch) in candidates(&file, test.architecture()) {
            need_arch &= !arch;
            let related = changed
                .iter()
                .filter(|source| **source == file || mirrors(&name, source));
            let mut include = arch;
            for source in related {
                unmatched.remove(*source);
                include = true;
            }
            if include {
                selected.insert(name.clone());
            }
            light.insert(name);
        }
    }
    if unmatched.is_empty() && !need_arch {
        return Some(selected);
    }
    // Project fallback must not reintroduce heavy tests via an unfiltered run.
    if mixed {
        return (!light.is_empty()).then_some(light);
    }
    Some(BTreeSet::new())
}

pub(super) fn tests(graph: &Graph, changed: &[PathBuf]) -> TestSelection {
    let changed: Vec<_> = changed
        .iter()
        .map(PathBuf::as_path)
        .filter(|p| *p == graph.owner.path || (source(p, &graph.owner) && !heavy(p, &graph.root)))
        .collect();
    if changed.is_empty() {
        return TestSelection::None;
    }
    let mut targets = Vec::new();
    for test in graph
        .tests()
        .into_iter()
        .filter(|t| !heavy(&t.path, &graph.root))
    {
        let Some(classes) = select_classes(test, &changed, &graph.root) else {
            continue;
        };
        let project = test.path.to_string_lossy();
        if classes.is_empty() {
            targets.push(project.into_owned());
        } else {
            targets.extend(
                classes
                    .into_iter()
                    .map(|class| format!("{project}::{class}")),
            );
        }
    }
    TestSelection::from_targets(targets)
}

pub(super) fn commands(graph: &Graph, tool: &Tool, targets: &[String]) -> Vec<Tool> {
    graph
        .tests()
        .into_iter()
        .filter_map(|test| {
            let project = test.path.to_string_lossy();
            let prefix = format!("{project}::");
            let names: Vec<_> = targets
                .iter()
                .filter_map(|s| s.strip_prefix(&prefix))
                .collect();
            if names.is_empty() && !targets.iter().any(|s| s == &project) {
                return None;
            }
            runner::command(test, tool, &names)
        })
        .collect()
}
