use super::{CsProject, Graph, extension, generated, heavy, stem};
use crate::ecosystems::csharp::commands::{literal, report};
use hookah_domain::toolchain::{MutationSelection, Tool};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn production(graph: &Graph) -> impl Iterator<Item = &CsProject> {
    graph
        .others
        .iter()
        .filter(|p| !p.test() && graph.owner.references.contains(&p.path))
}

pub(crate) fn select(graph: &Graph, tests: &[PathBuf], sources: &[PathBuf]) -> MutationSelection {
    let test = &graph.owner;
    if !test.test() || heavy(&test.path, &graph.root) {
        return MutationSelection::None;
    }
    let changed: Vec<_> = tests
        .iter()
        .filter(|p| {
            p.starts_with(test.dir())
                && extension(p, "cs")
                && !generated(p)
                && !heavy(p, &graph.root)
        })
        .collect();
    if changed.is_empty() {
        return MutationSelection::None;
    }
    let mirrors: BTreeSet<_> = changed
        .iter()
        .filter_map(|p| {
            let name = stem(p);
            name.strip_suffix("Tests")
                .or_else(|| name.strip_suffix("Test"))
        })
        .collect();
    let mut targets = BTreeSet::new();
    for project in production(graph) {
        for file in project
            .sources()
            .into_iter()
            .filter(|file| !generated(file))
        {
            // Sessions are grouped by nearest manifest. In a test-only group,
            // recover the production file from the changed test's class name.
            if (sources.is_empty() && mirrors.contains(stem(&file))) || sources.contains(&file) {
                targets.insert(file.to_string_lossy().into_owned());
            }
        }
    }
    MutationSelection::from_targets(targets.into_iter().collect())
}

pub(crate) fn commands(graph: &Graph, tool: &Tool, targets: &[String]) -> Vec<Tool> {
    production(graph)
        .filter_map(|project| {
            let mut scoped = tool.clone();
            let args = &mut scoped.command.args;
            let files: Vec<_> = targets
                .iter()
                .filter_map(|file| Path::new(file).strip_prefix(project.dir()).ok())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .filter(|p| !p.contains(['*', '?', '[', ']', '{', '}', '!']))
                .collect();
            if files.is_empty() {
                return None;
            }
            let dir = report(graph.owner.dir(), "stryker")?;
            args.extend([
                literal("--test-project"),
                literal(graph.owner.path.to_string_lossy()),
                literal("--project"),
                literal(project.path.file_name()?.to_string_lossy()),
                literal("--output"),
                literal(dir.to_string_lossy()),
            ]);
            for file in files {
                args.extend([literal("--mutate"), literal(file)]);
            }
            Some(scoped)
        })
        .collect()
}
