use super::{
    files,
    graph::{Graph, Target},
};
use hookah_domain::project::Ecosystem;
use hookah_domain::session::{FileRole, classify_path};
use hookah_domain::toolchain::{MutationSelection, TestSelection};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(super) fn role(graph: &Graph, rel: &Path) -> FileRole {
    if graph.owner(rel).is_some_and(|t| t.test) {
        FileRole::Test
    } else {
        classify_path(rel, Ecosystem::Swift)
    }
}

fn heavy(path: &Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    ["integration", "e2e", "uitests", "performance"]
        .iter()
        .any(|s| name.contains(s))
}

fn stem(path: &Path) -> &str {
    path.file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
}

fn matches_suite(name: &str, changed: &Path) -> bool {
    let source = stem(changed);
    ["Tests", "Test", "Spec"].iter().any(|suffix| {
        name.strip_suffix(suffix)
            .is_some_and(|base| base == source || name == source)
    })
}

fn suites(root: &Path, file: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(root.join(file)).unwrap_or_default();
    let words: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    let mut names: Vec<_> = words
        .windows(2)
        .filter(|p| matches!(p[0], "class" | "struct" | "enum" | "actor"))
        .map(|p| p[1].to_owned())
        .collect();
    if names.is_empty() && !text.contains("@Test") {
        names.push(stem(file).to_owned());
    }
    names
}

fn module(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect()
}

fn filters(root: &Path, test: &Target, changes: &[&Path]) -> BTreeSet<String> {
    let prefix = format!("^{}[./]", module(&test.name));
    let files = files::walk(root, &test.dir).unwrap_or_default();
    let mut mixed = false;
    let mut light = BTreeSet::new();
    for file in files {
        if heavy(&file) {
            mixed = true;
            continue;
        }
        for name in suites(root, &file) {
            if heavy(Path::new(&name)) {
                mixed = true;
            } else {
                light.insert(name);
            }
        }
    }
    let narrow = changes
        .iter()
        .all(|p| light.iter().any(|name| matches_suite(name, p)));
    if !narrow && !mixed {
        return BTreeSet::from([prefix]);
    }
    light
        .into_iter()
        .filter(|s| !narrow || changes.iter().any(|p| matches_suite(s, p)))
        .map(|s| format!("{prefix}{}[./]", module(&s)))
        .collect()
}

pub(super) fn tests(root: &Path, graph: &Graph, changed: &[PathBuf]) -> TestSelection {
    let mut selected = BTreeSet::new();
    for test in graph
        .targets
        .iter()
        .filter(|t| t.test && !heavy(&t.dir) && !heavy(Path::new(&t.name)))
    {
        let changes: Vec<_> = changed
            .iter()
            .filter_map(|p| files::source(root, p))
            .filter(|p| {
                graph.owner(p).is_some_and(|t| {
                    if t.test {
                        t.name == test.name && !heavy(p)
                    } else {
                        test.dependencies.contains(&t.name)
                    }
                })
            })
            .collect();
        if !changes.is_empty() {
            selected.extend(filters(root, test, &changes));
        }
    }
    TestSelection::from_targets(selected.into_iter().collect())
}

pub(super) fn mutants(
    root: &Path,
    graph: &Graph,
    tests: &[PathBuf],
    sources: &[PathBuf],
) -> MutationSelection {
    if !tests
        .iter()
        .filter_map(|p| files::source(root, p))
        .any(|p| role(graph, p) == FileRole::Test)
    {
        return MutationSelection::None;
    }
    let targets: BTreeSet<_> = sources
        .iter()
        .filter_map(|p| files::source(root, p))
        .filter(|p| {
            *p != Path::new("Package.swift")
                && role(graph, p) == FileRole::Source
                && graph.owner(p).is_some()
        })
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    MutationSelection::from_targets(targets.into_iter().collect())
}
