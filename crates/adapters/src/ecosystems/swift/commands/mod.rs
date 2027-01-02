//! Only configured, installed tools contribute commands.
mod discovery;
mod report;
pub(super) use discovery::{detect, program};
pub(super) use report::{cleanup, report_path};

use super::{files, graph::Graph};
use hookah_domain::toolchain::{Arg, Tool};
use std::{collections::BTreeSet, path::Path};

pub(super) fn literal(value: impl Into<String>) -> Arg {
    Arg::Literal(value.into())
}

pub(super) fn builds(root: &Path, graph: &Graph, template: &Tool, targets: &[String]) -> Vec<Tool> {
    let owners: BTreeSet<_> = targets
        .iter()
        .filter_map(|p| files::source(root, Path::new(p)))
        .filter_map(|p| graph.owner(p))
        .map(|t| &t.name)
        .collect();
    let downstream = graph
        .targets
        .iter()
        .filter(|t| !owners.contains(&t.name) && t.dependencies.iter().any(|d| owners.contains(d)))
        .map(|t| &t.name)
        .take(4);
    let names: Vec<_> = if targets
        .iter()
        .any(|t| t == "." || files::source(root, Path::new(t)) == Some(Path::new("Package.swift")))
    {
        graph.targets.iter().map(|t| &t.name).collect()
    } else {
        owners.iter().copied().chain(downstream).collect()
    };
    names
        .into_iter()
        .map(|name| {
            let mut tool = template.clone();
            tool.command
                .args
                .extend([literal("--target"), literal(name)]);
            tool
        })
        .collect()
}

pub(super) fn scoped(root: &Path, template: &Tool, targets: &[String]) -> Vec<Tool> {
    let paths: Vec<_> = targets
        .iter()
        .filter_map(|s| files::source(root, Path::new(s)))
        .map(|p| literal(root.join(p).to_string_lossy()))
        .collect();
    if paths.is_empty() {
        return vec![];
    }
    let mut tool = template.clone();
    tool.command.args.retain(|a| *a != Arg::Targets);
    tool.command.args.extend(paths);
    vec![tool]
}

// Muter matches paths inside its package copy and consumes one argument per flag.
pub(super) fn mutate(root: &Path, template: &Tool, targets: &[String]) -> Option<Tool> {
    let mut sources = targets
        .iter()
        .filter_map(|s| files::source(root, Path::new(s)))
        .peekable();
    sources.peek()?;
    let mut tool = template.clone();
    if let [.., Arg::Literal(flag), Arg::Literal(config)] = tool.command.args.as_mut_slice()
        && flag == "--configuration"
        && Path::new(config).ends_with("muter.conf.json")
    {
        *config = report::muter_config(root, Path::new(config))?
            .to_string_lossy()
            .into_owned();
    }
    for source in sources {
        tool.command.args.extend([
            literal("--files-to-mutate"),
            literal(source.to_string_lossy()),
        ]);
    }
    Some(tool)
}

pub(super) fn test(root: &Path, template: &Tool, filters: &[String]) -> Option<Tool> {
    if filters.is_empty() || filters.iter().any(String::is_empty) {
        return None;
    }
    let mut tool = template.clone();
    tool.command.args.extend([
        literal("--filter"),
        literal(filters.join("|")),
        literal("--skip"),
        literal("Integration|E2E|UITests|Performance"),
        literal("--xunit-output"),
        literal(report::create(root, "results.xml")?.to_string_lossy()),
    ]);
    Some(tool)
}
