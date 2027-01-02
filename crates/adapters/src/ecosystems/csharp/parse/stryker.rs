use super::path;
use crate::ecosystems::{csharp::graph::json, output::cap};
use hookah_application::error::PortError;
use hookah_domain::{
    finding::{Finding, Location, Severity},
    toolchain::{CheckKind, Tool},
};
use std::path::{Path, PathBuf};

fn report(dir: &Path) -> Option<PathBuf> {
    let mut dirs = vec![dir.to_owned()];
    for _ in 0..3 {
        let mut next = Vec::new();
        for parent in dirs {
            for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
                let kind = entry.file_type().ok()?;
                if kind.is_dir() {
                    next.push(entry.path());
                } else if kind.is_file() && entry.file_name() == "mutation-report.json" {
                    return Some(entry.path());
                }
            }
        }
        dirs = next;
    }
    None
}

pub(super) fn parse(
    root: &Path,
    tool: &Tool,
    dir: Option<&Path>,
) -> Result<Vec<Finding>, PortError> {
    let doc = dir
        .and_then(report)
        .and_then(|p| json(&p))
        .ok_or_else(|| PortError::new("missing or unreadable Stryker.NET report"))?;
    let files = doc["files"]
        .as_object()
        .ok_or_else(|| PortError::new("missing Stryker.NET files"))?;
    let mut found = Vec::new();
    for (file, data) in files {
        let file = doc["projectRoot"]
            .as_str()
            .map_or_else(|| tool.command.cwd.join(file), |p| Path::new(p).join(file));
        let file = path(root, &file.to_string_lossy());
        for mutant in data["mutants"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["status"] == "Survived")
        {
            let pos = &mutant["location"]["start"];
            let number = |key: &str| pos[key].as_u64().and_then(|n| u32::try_from(n).ok());
            let location = Location {
                path: file.clone(),
                line: number("line"),
                column: number("column"),
            };
            let name = mutant["mutatorName"].as_str().unwrap_or("mutation");
            let replacement = mutant["replacement"].as_str().unwrap_or_default();
            found.push(Finding::new(
                CheckKind::Mutation,
                Severity::Error,
                location,
                cap(&format!("mutant survived: {name} {replacement}"), 180),
            ));
        }
    }
    found.sort_by(|a, b| a.location.cmp(&b.location));
    Ok(found)
}
