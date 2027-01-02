use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::{CsProject, ancestors, extension, resolve, xml};
use hookah_domain::project::Project;

pub(super) fn files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            ["csproj", "sln", "slnx"]
                .iter()
                .any(|ext| extension(&e.path(), ext))
        })
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

fn excluded(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "obj" | "bin" | "node_modules" | "packages" | "target" | "testresults"
        )
}

// A repository without a solution still has a useful reference graph. Do not
// follow symlinks or cross a nested project when enumerating its test sources.
pub(super) fn walk(root: &Path, ext: &str) -> Vec<PathBuf> {
    let mut pending = vec![root.to_owned()];
    let mut found = Vec::new();
    for _ in 0..4096 {
        let Some(dir) = pending.pop() else { break };
        let mut children = Vec::new();
        let mut local = Vec::new();
        let mut nested = false;
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if !excluded(&name) {
                    children.push(path);
                }
            } else if kind.is_file() {
                nested |= extension(&path, "csproj");
                if extension(&path, ext) {
                    local.push(path);
                }
            }
        }
        if ext == "cs" && dir != root && nested {
            continue;
        }
        children.sort();
        pending.extend(children);
        found.extend(local);
    }
    found.sort();
    found
}

fn members(solution: &Path) -> Option<Vec<PathBuf>> {
    let dir = solution.parent()?;
    let text = fs::read_to_string(solution).ok()?;
    let paths: Vec<_> = if extension(solution, "slnx") {
        xml::parse(&text)
            .ok()?
            .descendants()
            .into_iter()
            .filter(|n| n.name == "Project")
            .filter_map(|n| n.attr("Path"))
            .map(|p| resolve(dir, p))
            .collect()
    } else {
        text.lines()
            .filter_map(|line| {
                let project = line.trim().strip_prefix("Project(")?.split_once('=')?.1;
                Some(resolve(dir, project.split('"').nth(3)?))
            })
            .collect()
    };
    Some(
        paths
            .into_iter()
            .filter(|p| extension(p, "csproj"))
            .collect(),
    )
}

pub(in crate::ecosystems::csharp) struct Graph {
    pub root: PathBuf,
    pub owner: CsProject,
    pub others: Vec<CsProject>,
}

impl Graph {
    pub fn load(project: &Project) -> Option<Self> {
        let owner = CsProject::owner(project)?;
        let mut boundary = None;
        let mut paths = BTreeSet::new();
        for dir in ancestors(&project.root) {
            let solutions = files(dir)
                .into_iter()
                .filter(|p| extension(p, "sln") || extension(p, "slnx"));
            for solution in solutions {
                if let Some(members) = members(&solution)
                    && members.contains(&owner.path)
                {
                    paths.extend(members);
                }
            }
            if !paths.is_empty() {
                boundary = Some(dir);
                break;
            }
            if [
                ".git",
                "Directory.Build.props",
                "Directory.Packages.props",
                "global.json",
            ]
            .iter()
            .any(|name| dir.join(name).exists())
            {
                boundary = Some(dir);
            }
        }
        let root = boundary.unwrap_or(&project.root).to_owned();
        if paths.is_empty() && boundary.is_some() {
            paths.extend(walk(&root, "csproj"));
        }
        // Only the directory walk is bounded by root. Solution members and
        // explicit references can name sibling projects outside that tree.
        paths.extend(owner.references.iter().cloned());
        paths.remove(&owner.path);
        let others = paths
            .into_iter()
            .filter(|p| extension(p, "csproj"))
            .filter_map(CsProject::read)
            .collect();
        Some(Self {
            root,
            owner,
            others,
        })
    }

    pub fn dependents(&self) -> impl Iterator<Item = &CsProject> {
        self.others
            .iter()
            .filter(|p| p.references.contains(&self.owner.path))
    }

    // Follow reverse edges once per reachable project, even in cyclic solutions.
    pub fn tests(&self) -> Vec<&CsProject> {
        if self.owner.test() {
            return vec![&self.owner];
        }
        let mut reverse = BTreeMap::<_, Vec<_>>::new();
        for project in &self.others {
            for reference in &project.references {
                reverse.entry(reference).or_default().push(project);
            }
        }
        let mut seen = BTreeSet::new();
        let mut pending = vec![&self.owner.path];
        let mut tests = Vec::new();
        while let Some(path) = pending.pop() {
            for project in reverse.remove(path).into_iter().flatten() {
                if seen.insert(&project.path) {
                    pending.push(&project.path);
                    if project.test() {
                        tests.push(project);
                    }
                }
            }
        }
        tests
    }
}
