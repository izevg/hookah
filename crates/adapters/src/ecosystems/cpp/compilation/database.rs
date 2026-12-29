//! `compile_commands.json` discovery, validation, and TU indexing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use hookah_application::error::PortError;
use serde::Deserialize;

use crate::config::cpp::{CppConfig, is_safe_relative_path};
use crate::ecosystems::output::normalize;

use super::headers::is_compiled_source;
use super::{has_windows_drive, parse_command_string};

const MAX_DB_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DB_ENTRIES: usize = 100_000;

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

/// One decoded translation unit entry from `compile_commands.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompileEntry {
    pub(crate) directory: PathBuf,
    pub(crate) file: PathBuf,
    pub(crate) arguments: Vec<String>,
}

/// Outcome of looking up one translation unit in a [`CompilationDatabase`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LookupResult<'a> {
    Unique(&'a CompileEntry),
    Ambiguous,
    NotFound,
}

#[derive(Debug, Clone)]
enum TuRecord {
    Unique(CompileEntry),
    Ambiguous,
}

/// Indexed compilation database keyed by normalized TU path.
#[derive(Debug, Clone)]
pub(crate) struct CompilationDatabase {
    pub(crate) location: DatabaseLocation,
    records: BTreeMap<PathBuf, TuRecord>,
}

#[derive(Debug, Deserialize)]
struct RawEntry {
    directory: String,
    file: String,
    #[serde(default)]
    arguments: Option<Vec<String>>,
    #[serde(default)]
    command: Option<String>,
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

impl CompilationDatabase {
    /// Loads and indexes `compile_commands.json` from `location`.
    pub(crate) fn load(location: &DatabaseLocation) -> Result<Self, PortError> {
        let meta = fs::metadata(&location.db_path).map_err(|err| {
            PortError::new(format!("cannot read {}: {err}", location.db_path.display()))
        })?;
        if meta.len() > MAX_DB_BYTES {
            return Err(PortError::new(format!(
                "{} exceeds maximum size of {} MiB",
                location.db_path.display(),
                MAX_DB_BYTES / (1024 * 1024)
            )));
        }
        let text = fs::read_to_string(&location.db_path).map_err(|err| {
            PortError::new(format!("cannot read {}: {err}", location.db_path.display()))
        })?;
        Self::parse(&text, location.clone())
    }

    /// Parses JSON compilation database text and indexes its translation units.
    pub(crate) fn parse(text: &str, location: DatabaseLocation) -> Result<Self, PortError> {
        let raw: Vec<RawEntry> = serde_json::from_str(text)
            .map_err(|err| PortError::new(format!("invalid compile_commands.json: {err}")))?;
        if raw.len() > MAX_DB_ENTRIES {
            return Err(PortError::new(format!(
                "compile_commands.json has {} entries (max {MAX_DB_ENTRIES})",
                raw.len()
            )));
        }
        let mut records: BTreeMap<PathBuf, TuRecord> = BTreeMap::new();
        for item in raw {
            let Some(entry) = decode_entry(item)? else {
                continue;
            };
            insert_entry(&mut records, entry);
        }
        Ok(Self { location, records })
    }

    /// Looks up `abs_file` in the compilation database.
    pub(crate) fn lookup(&self, abs_file: &Path) -> LookupResult<'_> {
        match self.records.get(&canonical_key(abs_file)) {
            Some(TuRecord::Unique(entry)) => LookupResult::Unique(entry),
            Some(TuRecord::Ambiguous) => LookupResult::Ambiguous,
            None => LookupResult::NotFound,
        }
    }

    /// Returns all unique (non-ambiguous) entries in deterministic order.
    pub(crate) fn unique_entries(&self) -> Vec<&CompileEntry> {
        self.records
            .values()
            .filter_map(|record| match record {
                TuRecord::Unique(entry) => Some(entry),
                TuRecord::Ambiguous => None,
            })
            .collect()
    }

    /// Returns up to `limit` project-relative compiled TUs inside `project_root` for baseline
    /// checks. Returns empty if no TUs qualify or if the count exceeds `limit`.
    pub(crate) fn project_tus(&self, project_root: &Path, limit: usize) -> Vec<String> {
        let root_key = canonical_key(project_root);
        let build_key = canonical_key(&self.location.build_dir);
        let exclude_build = build_key != root_key && build_key.starts_with(&root_key);
        let mut tus = BTreeSet::new();
        for entry in self.unique_entries() {
            if let Some(rel) = eligible_baseline_rel(entry, &root_key, &build_key, exclude_build) {
                tus.insert(rel);
                if tus.len() > limit {
                    return Vec::new();
                }
            }
        }
        tus.into_iter().collect()
    }
}

fn insert_entry(records: &mut BTreeMap<PathBuf, TuRecord>, entry: CompileEntry) {
    let key = canonical_key(&entry.file);
    match records.get(&key) {
        None => {
            records.insert(key, TuRecord::Unique(entry));
        }
        Some(TuRecord::Unique(existing)) if !same_effective_command(existing, &entry) => {
            records.insert(key, TuRecord::Ambiguous);
        }
        Some(_) => {}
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
    let rel = file_key.strip_prefix(root_key).ok()?;
    if is_generated_rel_path(rel) {
        return None;
    }
    Some(rel.to_string_lossy().replace('\\', "/"))
}

fn decode_entry(item: RawEntry) -> Result<Option<CompileEntry>, PortError> {
    if item.directory.trim().is_empty() || item.file.trim().is_empty() {
        return Ok(None);
    }
    let directory = normalize(Path::new(&item.directory));
    let file = resolve_entry_file(&directory, &item.file);
    let arguments = match item.arguments {
        Some(args) if !args.is_empty() => args,
        _ => match item.command {
            Some(cmd) if !cmd.trim().is_empty() => parse_command_string(&cmd)?,
            _ => return Ok(None),
        },
    };
    if arguments.is_empty() || contains_shell_operator(&arguments) {
        return Ok(None);
    }
    Ok(Some(CompileEntry {
        directory,
        file,
        arguments,
    }))
}

fn same_effective_command(a: &CompileEntry, b: &CompileEntry) -> bool {
    canonical_key(&a.directory) == canonical_key(&b.directory) && a.arguments == b.arguments
}

fn resolve_entry_file(directory: &Path, file: &str) -> PathBuf {
    let raw = Path::new(file);
    if raw.is_absolute() || has_windows_drive(file) {
        normalize(raw)
    } else {
        normalize(&directory.join(raw))
    }
}

/// Normalizes a path into a canonical lookup key, resolving symlinks when the path exists.
pub(crate) fn canonical_key(path: &Path) -> PathBuf {
    let resolved = dunce::canonicalize(path).unwrap_or_else(|_| normalize(path));
    if cfg!(windows) {
        PathBuf::from(
            resolved
                .to_string_lossy()
                .replace('\\', "/")
                .to_ascii_lowercase(),
        )
    } else {
        resolved
    }
}

fn is_generated_rel_path(rel: &Path) -> bool {
    rel.components().any(|comp| match comp {
        Component::Normal(part) => part.to_str().is_some_and(|name| {
            matches!(name, "CMakeFiles" | "_deps" | "build") || name.starts_with("cmake-build-")
        }),
        Component::ParentDir | Component::RootDir | Component::Prefix(_) => true,
        Component::CurDir => false,
    })
}

fn contains_shell_operator(args: &[String]) -> bool {
    args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "&&" | "||" | ";" | "|" | ">" | "<" | ">>" | "&"
        ) || arg.contains("$(")
            || arg.contains('`')
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use crate::ecosystems::testing::{abs, rooted};

    use super::*;

    #[test]
    fn parse_prefers_arguments_over_command_and_resolves_relative_file() {
        let json = rooted(
            r#"[{"directory":"/ws/proj/build","file":"../src/foo.cpp","arguments":["clang++","-std=c++20","../src/foo.cpp"],"command":"ignored"}]"#,
        );
        let loc = DatabaseLocation {
            db_path: abs("/ws/proj/build/compile_commands.json"),
            build_dir: abs("/ws/proj/build"),
        };

        let db = CompilationDatabase::parse(&json, loc).unwrap();
        let entry = db.lookup(&abs("/ws/proj/src/foo.cpp"));

        assert_eq!(
            entry,
            LookupResult::Unique(&CompileEntry {
                directory: abs("/ws/proj/build"),
                file: abs("/ws/proj/src/foo.cpp"),
                arguments: vec![
                    "clang++".into(),
                    "-std=c++20".into(),
                    "../src/foo.cpp".into()
                ],
            })
        );
    }

    #[test]
    fn parse_marks_conflicting_duplicate_rows_as_ambiguous() {
        let json = rooted(
            r#"[
              {"directory":"/ws/proj/build","file":"/ws/proj/src/foo.cpp","arguments":["clang++","-DMODE=1","/ws/proj/src/foo.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/foo.cpp","arguments":["clang++","-DMODE=2","/ws/proj/src/foo.cpp"]}
            ]"#,
        );
        let loc = DatabaseLocation {
            db_path: abs("/ws/proj/build/compile_commands.json"),
            build_dir: abs("/ws/proj/build"),
        };

        let db = CompilationDatabase::parse(&json, loc).unwrap();

        assert_eq!(
            db.lookup(&abs("/ws/proj/src/foo.cpp")),
            LookupResult::Ambiguous
        );
    }

    #[test]
    fn parse_skips_entries_with_shell_operators() {
        let json = rooted(
            r#"[{"directory":"/ws/proj/build","file":"/ws/proj/src/foo.cpp","command":"clang++ /ws/proj/src/foo.cpp && echo pwn"}]"#,
        );
        let loc = DatabaseLocation {
            db_path: abs("/ws/proj/build/compile_commands.json"),
            build_dir: abs("/ws/proj/build"),
        };

        let db = CompilationDatabase::parse(&json, loc).unwrap();

        assert_eq!(
            db.lookup(&abs("/ws/proj/src/foo.cpp")),
            LookupResult::NotFound
        );
    }

    #[test]
    fn project_tus_excludes_build_and_outside_files_and_enforces_limit() {
        let json = rooted(
            r#"[
              {"directory":"/ws/proj/build","file":"/ws/proj/src/b.cpp","arguments":["clang++","/ws/proj/src/b.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/a.c","arguments":["clang","/ws/proj/src/a.c"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/build/gen.cpp","arguments":["clang++","/ws/proj/build/gen.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/other/ext.cpp","arguments":["clang++","/ws/other/ext.cpp"]}
            ]"#,
        );
        let loc = DatabaseLocation {
            db_path: abs("/ws/proj/build/compile_commands.json"),
            build_dir: abs("/ws/proj/build"),
        };
        let db = CompilationDatabase::parse(&json, loc).unwrap();

        let bounded = db.project_tus(&abs("/ws/proj"), 32);
        let over_limit = db.project_tus(&abs("/ws/proj"), 1);

        assert_eq!(bounded, vec!["src/a.c", "src/b.cpp"]);
        assert!(over_limit.is_empty());
    }
}
