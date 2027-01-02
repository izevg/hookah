use std::path::{Path, PathBuf};

use crate::config::cpp::{CppConfig, is_safe_relative_path};

use super::canonical_key;

/// Location of a validated `compile_commands.json` and its owning build directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DatabaseLocation {
    pub(crate) db_path: PathBuf,
    pub(crate) build_dir: PathBuf,
}

/// Result of deterministic `compile_commands.json` discovery for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DatabaseDiscovery {
    Found(DatabaseLocation),
    MissingExplicit(PathBuf),
    MissingDefault,
    Ambiguous(Vec<PathBuf>),
}

/// Locates `compile_commands.json` without unbounded search or fallback from an explicit path.
pub(crate) fn locate_database(root: &Path, cfg: &CppConfig) -> DatabaseDiscovery {
    match &cfg.build_dir {
        Some(build_dir) => locate_explicit(root, build_dir),
        None => locate_default(root),
    }
}

fn locate_explicit(root: &Path, build_dir: &Path) -> DatabaseDiscovery {
    if !is_safe_relative_path(build_dir) {
        return DatabaseDiscovery::MissingExplicit(root.join(build_dir));
    }
    let dir = root.join(build_dir);
    let db_path = dir.join("compile_commands.json");
    if db_path.is_file() {
        DatabaseDiscovery::Found(DatabaseLocation {
            db_path,
            build_dir: dir,
        })
    } else {
        DatabaseDiscovery::MissingExplicit(db_path)
    }
}

fn locate_default(root: &Path) -> DatabaseDiscovery {
    let candidates = [
        (root.join("compile_commands.json"), root.to_path_buf()),
        (
            root.join("build").join("compile_commands.json"),
            root.join("build"),
        ),
    ];
    let mut unique: Vec<(PathBuf, DatabaseLocation)> = Vec::new();
    for (db_path, build_dir) in candidates {
        if db_path.is_file() {
            let canonical = canonical_key(&db_path);
            if !unique.iter().any(|(seen, _)| seen == &canonical) {
                unique.push((canonical, DatabaseLocation { db_path, build_dir }));
            }
        }
    }
    if unique.is_empty() {
        DatabaseDiscovery::MissingDefault
    } else if unique.len() == 1 {
        unique
            .into_iter()
            .next()
            .map_or(DatabaseDiscovery::MissingDefault, |(_, loc)| {
                DatabaseDiscovery::Found(loc)
            })
    } else {
        DatabaseDiscovery::Ambiguous(unique.into_iter().map(|(_, l)| l.db_path).collect())
    }
}
