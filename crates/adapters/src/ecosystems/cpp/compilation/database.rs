//! `compile_commands.json` discovery, validation, and TU indexing.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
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
    /// True when the raw `directory` field in JSON was relative (not absolute / drive-rooted).
    pub(crate) directory_was_relative: bool,
}

/// Outcome of looking up one translation unit in a [`CompilationDatabase`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LookupResult<'a> {
    Unique(&'a CompileEntry),
    Ambiguous,
    NotFound,
}

/// One database entry yielded during candidate discovery, preserving conflicting TUs and all
/// lexical spellings registered for each canonical translation unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CandidateEntry<'a> {
    Unique {
        entry: &'a CompileEntry,
        spellings: &'a [PathBuf],
    },
    Ambiguous(&'a [PathBuf]),
}

#[derive(Debug, Clone)]
enum TuRecord {
    Unique {
        entry: CompileEntry,
        spellings: Vec<PathBuf>,
    },
    Ambiguous(Vec<PathBuf>),
}

#[derive(Debug, Clone)]
struct UnresolvableRelativeRow {
    raw_directory: String,
    raw_file: PathBuf,
}

/// Indexed compilation database keyed by normalized TU path.
#[derive(Debug, Clone)]
pub(crate) struct CompilationDatabase {
    pub(crate) location: DatabaseLocation,
    db_dir: PathBuf,
    records: BTreeMap<PathBuf, TuRecord>,
    unresolvable_stems: BTreeSet<OsString>,
    unresolvable_relative_rows: Vec<UnresolvableRelativeRow>,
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

fn check_db_size(path: &Path, bytes: u64) -> Result<(), PortError> {
    if bytes > MAX_DB_BYTES {
        return Err(PortError::new(format!(
            "{} exceeds maximum size of {} MiB",
            path.display(),
            MAX_DB_BYTES / (1024 * 1024)
        )));
    }
    Ok(())
}

fn check_entry_count(entries: usize) -> Result<(), PortError> {
    if entries > MAX_DB_ENTRIES {
        return Err(PortError::new(format!(
            "compile_commands.json has {entries} entries (max {MAX_DB_ENTRIES})"
        )));
    }
    Ok(())
}

impl CompilationDatabase {
    /// Loads and indexes `compile_commands.json` from `location`.
    pub(crate) fn load(location: &DatabaseLocation) -> Result<Self, PortError> {
        let meta = fs::metadata(&location.db_path).map_err(|err| {
            PortError::new(format!("cannot read {}: {err}", location.db_path.display()))
        })?;
        check_db_size(&location.db_path, meta.len())?;
        let text = fs::read_to_string(&location.db_path).map_err(|err| {
            PortError::new(format!("cannot read {}: {err}", location.db_path.display()))
        })?;
        Self::parse(&text, location.clone())
    }

    /// Parses JSON compilation database text and indexes its translation units.
    pub(crate) fn parse(text: &str, location: DatabaseLocation) -> Result<Self, PortError> {
        let raw: Vec<RawEntry> = serde_json::from_str(text)
            .map_err(|err| PortError::new(format!("invalid compile_commands.json: {err}")))?;
        check_entry_count(raw.len())?;
        let db_dir = location
            .db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&location.build_dir);
        let mut records: BTreeMap<PathBuf, TuRecord> = BTreeMap::new();
        let mut unresolvable_stems: BTreeSet<OsString> = BTreeSet::new();
        let mut unresolvable_relative_rows: Vec<UnresolvableRelativeRow> = Vec::new();
        for item in raw {
            match decode_entry(item, db_dir)? {
                DecodedRow::Valid(entry) => insert_entry(&mut records, entry),
                DecodedRow::Unresolvable {
                    abs_file,
                    raw_directory,
                    raw_file,
                } => {
                    if let Some(path) = abs_file {
                        insert_unresolvable(&mut records, path);
                    } else {
                        unresolvable_relative_rows.push(UnresolvableRelativeRow {
                            raw_directory,
                            raw_file: raw_file.clone(),
                        });
                    }
                    if is_compiled_source(&raw_file)
                        && let Some(stem) = raw_file.file_stem()
                    {
                        unresolvable_stems.insert(stem.to_os_string());
                    }
                }
                DecodedRow::Skip => {}
            }
        }
        Ok(Self {
            db_dir: db_dir.to_path_buf(),
            location,
            records,
            unresolvable_stems,
            unresolvable_relative_rows,
        })
    }

    /// Returns `true` when any unresolvable row in the compilation database named a compiled
    /// source file with `stem` or could alias a compiled source file via an unresolved directory.
    pub(crate) fn has_unresolvable_stem(&self, stem: &OsStr) -> bool {
        self.unresolvable_stems.contains(stem)
            || self
                .unresolvable_relative_rows
                .iter()
                .any(|row| is_compiled_source(&row.raw_file))
    }

    /// Returns `true` when any unresolvable relative row (whose `directory` could not be resolved)
    /// could denote `abs_file` or one of its known lexical spellings, including through a
    /// symlink alias with a different basename (e.g. `alias.cpp -> a.cpp`).
    fn matches_unresolvable_relative(&self, abs_file: &Path, spellings: &[PathBuf]) -> bool {
        if self.unresolvable_relative_rows.is_empty() {
            return false;
        }
        let canon = canonical_key(abs_file);
        let candidate_names: Vec<&OsStr> = std::iter::once(abs_file)
            .chain(std::iter::once(canon.as_path()))
            .chain(spellings.iter().map(PathBuf::as_path))
            .filter_map(Path::file_name)
            .collect();
        for row in &self.unresolvable_relative_rows {
            if is_compiled_source(&row.raw_file) {
                return true;
            }
            let lexical_guess =
                normalize(&join_entry_path(&self.db_dir, &row.raw_directory).join(&row.raw_file));
            if canonical_key(&lexical_guess) == canon {
                return true;
            }
            let Some(raw_name) = row.raw_file.file_name() else {
                return true;
            };
            if candidate_names
                .iter()
                .any(|cand| os_file_names_match(raw_name, cand))
            {
                return true;
            }
        }
        false
    }

    /// Looks up `abs_file` in the compilation database.
    pub(crate) fn lookup(&self, abs_file: &Path) -> LookupResult<'_> {
        match self.records.get(&canonical_key(abs_file)) {
            Some(TuRecord::Unique { entry, spellings }) => {
                if self.matches_unresolvable_relative(abs_file, spellings) {
                    LookupResult::Ambiguous
                } else {
                    LookupResult::Unique(entry)
                }
            }
            Some(TuRecord::Ambiguous(_)) => LookupResult::Ambiguous,
            None => {
                if self.matches_unresolvable_relative(abs_file, &[]) {
                    LookupResult::Ambiguous
                } else {
                    LookupResult::NotFound
                }
            }
        }
    }

    /// Looks up `abs_file` along with all lexical spellings recorded for that canonical TU.
    pub(crate) fn lookup_with_spellings(&self, abs_file: &Path) -> Option<CandidateEntry<'_>> {
        match self.records.get(&canonical_key(abs_file)) {
            Some(TuRecord::Unique { entry, spellings }) => {
                if self.matches_unresolvable_relative(abs_file, spellings) {
                    Some(CandidateEntry::Ambiguous(spellings.as_slice()))
                } else {
                    Some(CandidateEntry::Unique {
                        entry,
                        spellings: spellings.as_slice(),
                    })
                }
            }
            Some(TuRecord::Ambiguous(paths)) => Some(CandidateEntry::Ambiguous(paths.as_slice())),
            None => self
                .matches_unresolvable_relative(abs_file, &[])
                .then_some(CandidateEntry::Ambiguous(&[])),
        }
    }

    /// Returns all unique (non-ambiguous) entries in deterministic order.
    pub(crate) fn unique_entries(&self) -> Vec<&CompileEntry> {
        self.records
            .values()
            .filter_map(|record| match record {
                TuRecord::Unique { entry, spellings }
                    if !self.matches_unresolvable_relative(&entry.file, spellings) =>
                {
                    Some(entry)
                }
                TuRecord::Unique { .. } | TuRecord::Ambiguous(_) => None,
            })
            .collect()
    }

    /// Returns all indexed TU records (including conflicting/ambiguous TUs) in deterministic order.
    pub(crate) fn candidate_entries(&self) -> Vec<CandidateEntry<'_>> {
        self.records
            .values()
            .map(|record| match record {
                TuRecord::Unique { entry, spellings } => {
                    if self.matches_unresolvable_relative(&entry.file, spellings) {
                        CandidateEntry::Ambiguous(spellings.as_slice())
                    } else {
                        CandidateEntry::Unique {
                            entry,
                            spellings: spellings.as_slice(),
                        }
                    }
                }
                TuRecord::Ambiguous(paths) => CandidateEntry::Ambiguous(paths.as_slice()),
            })
            .collect()
    }
}

fn os_file_names_match(a: &OsStr, b: &OsStr) -> bool {
    if a == b {
        return true;
    }
    if cfg!(any(windows, target_os = "macos"))
        && let (Some(sa), Some(sb)) = (a.to_str(), b.to_str())
    {
        return sa.eq_ignore_ascii_case(sb);
    }
    false
}

/// Outcome of selecting project TUs for a whole-project baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BaselineTuSelection {
    /// Complete list of project-owned compiled TUs within the configured limit.
    Complete(Vec<String>),
    /// Project has more eligible TUs than `limit`; baseline cannot cover every TU.
    ExceedsLimit { limit: usize },
}

impl CompilationDatabase {
    /// Returns all project-relative compiled TUs inside `project_root`, or `ExceedsLimit` when
    /// the count exceeds `limit`.
    pub(crate) fn select_project_tus(
        &self,
        project_root: &Path,
        limit: usize,
    ) -> BaselineTuSelection {
        let root_key = canonical_key(project_root);
        let build_key = canonical_key(&self.location.build_dir);
        let exclude_build = build_key != root_key && build_key.starts_with(&root_key);
        let mut tus = BTreeSet::new();
        for entry in self.unique_entries() {
            if let Some(rel) = eligible_baseline_rel(entry, &root_key, &build_key, exclude_build) {
                tus.insert(rel);
                if tus.len() > limit {
                    return BaselineTuSelection::ExceedsLimit { limit };
                }
            }
        }
        BaselineTuSelection::Complete(tus.into_iter().collect())
    }

    /// Returns up to `limit` project-relative compiled TUs inside `project_root` for baseline
    /// checks. Returns empty if no TUs qualify or if the count exceeds `limit`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn project_tus(&self, project_root: &Path, limit: usize) -> Vec<String> {
        match self.select_project_tus(project_root, limit) {
            BaselineTuSelection::Complete(tus) => tus,
            BaselineTuSelection::ExceedsLimit { .. } => Vec::new(),
        }
    }
}

fn insert_entry(records: &mut BTreeMap<PathBuf, TuRecord>, entry: CompileEntry) {
    let key = canonical_key(&entry.file);
    match records.get_mut(&key) {
        None => {
            let spellings = vec![entry.file.clone()];
            records.insert(key, TuRecord::Unique { entry, spellings });
        }
        Some(TuRecord::Unique {
            entry: existing,
            spellings,
        }) if !same_effective_command(existing, &entry) => {
            let mut paths = std::mem::take(spellings);
            push_unique_path(&mut paths, entry.file);
            if let Ok(canon) = dunce::canonicalize(&key) {
                push_unique_path(&mut paths, canon);
            }
            records.insert(key, TuRecord::Ambiguous(paths));
        }
        Some(TuRecord::Unique { spellings, .. }) => {
            push_unique_path(spellings, entry.file);
        }
        Some(TuRecord::Ambiguous(paths)) => {
            push_unique_path(paths, entry.file);
        }
    }
}

fn insert_unresolvable(records: &mut BTreeMap<PathBuf, TuRecord>, path: PathBuf) {
    let key = canonical_key_best_effort(&path);
    match records.get_mut(&key) {
        None => {
            records.insert(key, TuRecord::Ambiguous(vec![path]));
        }
        Some(TuRecord::Unique { spellings, .. }) => {
            let mut paths = std::mem::take(spellings);
            push_unique_path(&mut paths, path);
            if let Ok(canon) = dunce::canonicalize(&key) {
                push_unique_path(&mut paths, canon);
            }
            records.insert(key, TuRecord::Ambiguous(paths));
        }
        Some(TuRecord::Ambiguous(paths)) => {
            push_unique_path(paths, path);
        }
    }
}

fn canonical_key_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = dunce::canonicalize(path) {
        return canonical_key_from_canonical(canon);
    }
    let mut suffix: Vec<Component<'_>> = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(last) = cur.components().next_back() {
            suffix.push(last);
        }
        if let Ok(canon_parent) = dunce::canonicalize(parent) {
            let mut rebuilt = canon_parent;
            for comp in suffix.into_iter().rev() {
                rebuilt.push(comp.as_os_str());
            }
            let has_parent_dir = rebuilt
                .components()
                .any(|comp| matches!(comp, Component::ParentDir));
            return if has_parent_dir {
                canonical_key_from_canonical(rebuilt)
            } else {
                canonical_key_from_canonical(normalize(&rebuilt))
            };
        }
        cur = parent;
    }
    canonical_key(path)
}

fn push_unique_path(paths: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !paths.contains(&candidate) {
        paths.push(candidate);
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
    let rel_key = file_key.strip_prefix(root_key).ok()?;
    if is_generated_rel_path(rel_key, cfg!(windows)) {
        return None;
    }
    Some(display_relative_path(&entry.file, rel_key))
}

fn display_relative_path(entry_file: &Path, rel_key: &Path) -> String {
    let display_abs = dunce::canonicalize(entry_file).unwrap_or_else(|_| normalize(entry_file));
    let rel_len = rel_key.components().count();
    let abs_parts: Vec<Component<'_>> = display_abs.components().collect();
    if let Some(start) = abs_parts.len().checked_sub(rel_len) {
        let mut rel = PathBuf::new();
        for comp in &abs_parts[start..] {
            rel.push(comp.as_os_str());
        }
        return rel.to_string_lossy().replace('\\', "/");
    }
    rel_key.to_string_lossy().replace('\\', "/")
}

enum DecodedRow {
    Valid(CompileEntry),
    Unresolvable {
        abs_file: Option<PathBuf>,
        raw_directory: String,
        raw_file: PathBuf,
    },
    Skip,
}

fn decode_entry(item: RawEntry, db_dir: &Path) -> Result<DecodedRow, PortError> {
    let dir_raw = item.directory.as_str();
    let file_raw = item.file.as_str();
    if dir_raw.is_empty() || file_raw.is_empty() {
        return Ok(DecodedRow::Skip);
    }
    let arguments = match item.arguments {
        Some(args) if !args.is_empty() => args,
        _ => match item.command {
            Some(cmd) => parse_command_string(&cmd)?,
            None => return Ok(DecodedRow::Skip),
        },
    };
    if arguments.is_empty() || contains_shell_operator(&arguments) {
        return Ok(DecodedRow::Skip);
    }
    let directory_was_relative = !(Path::new(dir_raw).is_absolute() || has_windows_drive(dir_raw));
    let Some(directory) = resolve_entry_directory(db_dir, dir_raw) else {
        let raw_file = PathBuf::from(file_raw);
        let abs_file = if raw_file.is_absolute() || has_windows_drive(file_raw) {
            Some(resolve_entry_file(db_dir, file_raw))
        } else {
            None
        };
        return Ok(DecodedRow::Unresolvable {
            abs_file,
            raw_directory: dir_raw.to_owned(),
            raw_file,
        });
    };
    let file = resolve_entry_file(&directory, file_raw);
    Ok(DecodedRow::Valid(CompileEntry {
        directory,
        file,
        arguments,
        directory_was_relative,
    }))
}

fn resolve_entry_directory(db_dir: &Path, dir_raw: &str) -> Option<PathBuf> {
    let joined = join_entry_path(db_dir, dir_raw);
    if let Ok(canon) = dunce::canonicalize(&joined) {
        return Some(canon);
    }
    // Never lexically collapse `..` when filesystem canonicalization fails, because a path ending
    // in `<root>/link/..` would silently point to the wrong directory instead of failing closed.
    if joined
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return None;
    }
    Some(normalize(&joined))
}

fn same_effective_command(a: &CompileEntry, b: &CompileEntry) -> bool {
    canonical_key(&a.directory) == canonical_key(&b.directory) && a.arguments == b.arguments
}

/// Joins `file` onto `directory` without lexically collapsing `..` segments across symlinks.
pub(crate) fn join_entry_path(directory: &Path, file: &str) -> PathBuf {
    let raw = Path::new(file);
    if raw.is_absolute() || has_windows_drive(file) {
        raw.to_path_buf()
    } else {
        directory.join(raw)
    }
}

pub(crate) fn resolve_entry_file(directory: &Path, file: &str) -> PathBuf {
    let joined = join_entry_path(directory, file);
    if joined
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
        && let (Some(parent), Some(name)) = (joined.parent(), joined.file_name())
        && let Ok(canon_parent) = dunce::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    normalize(&joined)
}

/// Normalizes an already-canonicalized path into a lookup key (case-folded on Windows).
pub(crate) fn canonical_key_from_canonical(resolved: PathBuf) -> PathBuf {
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

/// Normalizes a path into a canonical lookup key, resolving symlinks when the path exists.
pub(crate) fn canonical_key(path: &Path) -> PathBuf {
    let resolved = dunce::canonicalize(path).unwrap_or_else(|_| normalize(path));
    canonical_key_from_canonical(resolved)
}

fn is_generated_rel_path(rel: &Path, ignore_case: bool) -> bool {
    rel.components().any(|comp| match comp {
        Component::Normal(part) => part
            .to_str()
            .is_some_and(|name| is_generated_component(name, ignore_case)),
        Component::ParentDir | Component::RootDir | Component::Prefix(_) => true,
        Component::CurDir => false,
    })
}

fn is_generated_component(name: &str, ignore_case: bool) -> bool {
    if ignore_case {
        let lower = name.to_ascii_lowercase();
        matches!(lower.as_str(), "cmakefiles" | "_deps" | "build")
            || lower.starts_with("cmake-build-")
    } else {
        matches!(name, "CMakeFiles" | "_deps" | "build") || name.starts_with("cmake-build-")
    }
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
                directory_was_relative: false,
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
        let lookup = db.lookup(&abs("/ws/proj/src/foo.cpp"));

        assert_eq!(lookup, LookupResult::Ambiguous);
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
        let lookup = db.lookup(&abs("/ws/proj/src/foo.cpp"));

        assert_eq!(lookup, LookupResult::NotFound);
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

        let bounded = db.project_tus(&abs("/ws/proj"), 2);
        let over_limit = db.project_tus(&abs("/ws/proj"), 1);

        assert_eq!(bounded, vec!["src/a.c", "src/b.cpp"]);
        assert!(over_limit.is_empty());
        assert_eq!(
            db.select_project_tus(&abs("/ws/proj"), 0),
            BaselineTuSelection::ExceedsLimit { limit: 0 }
        );
    }

    fn parse_mixed_command_fixture() -> CompilationDatabase {
        let json = rooted(
            r#"[
              {"directory":"","file":"/ws/proj/src/skip.cpp","arguments":["clang++","a.cpp"]},
              {"directory":"/ws/proj/build","file":"","arguments":["clang++","a.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/no_cmd.cpp"},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/blank_cmd.cpp","command":"   "},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/cmd_only.cpp","arguments":[],"command":"clang++ -std=c++20 /ws/proj/src/cmd_only.cpp"},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/cmd.cpp","command":"clang++ -std=c++20 /ws/proj/src/cmd.cpp"},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/cmd.cpp","arguments":["clang++","-std=c++20","/ws/proj/src/cmd.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/CMakeFiles/x.cpp","arguments":["clang++","x.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/_deps/y.cpp","arguments":["clang++","y.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/cmake-build-debug/z.cpp","arguments":["clang++","z.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/sub.cpp","command":"clang++ $(echo x) /ws/proj/src/sub.cpp"},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/bt.cpp","command":"clang++ `id` /ws/proj/src/bt.cpp"}
            ]"#,
        );
        let loc = DatabaseLocation {
            db_path: abs("/ws/proj/compile_commands.json"),
            build_dir: abs("/ws/proj"),
        };
        CompilationDatabase::parse(&json, loc).unwrap()
    }

    #[test]
    fn parse_deduplicates_identical_command_and_arguments_rows() {
        let db = parse_mixed_command_fixture();

        let found = db.lookup(&abs("/ws/proj/src/cmd.cpp"));

        assert!(matches!(found, LookupResult::Unique(_)));
    }

    #[test]
    fn parse_falls_back_to_command_when_arguments_empty() {
        let db = parse_mixed_command_fixture();

        let found = db.lookup(&abs("/ws/proj/src/cmd_only.cpp"));

        assert!(matches!(found, LookupResult::Unique(_)));
    }

    #[test]
    fn parse_ignores_blank_command_row() {
        let db = parse_mixed_command_fixture();

        let found = db.lookup(&abs("/ws/proj/src/blank_cmd.cpp"));

        assert_eq!(found, LookupResult::NotFound);
    }

    #[test]
    fn parse_ignores_dollar_command_substitution_row() {
        let db = parse_mixed_command_fixture();

        let found = db.lookup(&abs("/ws/proj/src/sub.cpp"));

        assert_eq!(found, LookupResult::NotFound);
    }

    #[test]
    fn parse_ignores_backtick_command_substitution_row() {
        let db = parse_mixed_command_fixture();

        let found = db.lookup(&abs("/ws/proj/src/bt.cpp"));

        assert_eq!(found, LookupResult::NotFound);
    }

    #[test]
    fn parse_project_tus_excludes_generated_and_invalid_rows() {
        let db = parse_mixed_command_fixture();

        let tus = db.project_tus(&abs("/ws/proj"), 32);

        assert_eq!(tus, vec!["src/cmd.cpp", "src/cmd_only.cpp"]);
    }

    #[test]
    fn parse_marks_same_file_in_different_directories_as_ambiguous() {
        let json = rooted(
            r#"[
              {"directory":"/ws/proj/b1","file":"/ws/proj/src/a.cpp","arguments":["clang++","a.cpp"]},
              {"directory":"/ws/proj/b2","file":"/ws/proj/src/a.cpp","arguments":["clang++","a.cpp"]}
            ]"#,
        );
        let loc = DatabaseLocation {
            db_path: abs("/ws/proj/build/compile_commands.json"),
            build_dir: abs("/ws/proj/build"),
        };

        let db = CompilationDatabase::parse(&json, loc).unwrap();
        let lookup = db.lookup(&abs("/ws/proj/src/a.cpp"));

        assert_eq!(lookup, LookupResult::Ambiguous);
    }

    #[test]
    fn parse_rejects_invalid_json() {
        let loc = DatabaseLocation {
            db_path: abs("/ws/proj/build/compile_commands.json"),
            build_dir: abs("/ws/proj/build"),
        };

        let bad = CompilationDatabase::parse("not json", loc);

        assert!(bad.is_err());
    }

    fn temp_locate_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hookah-cpp-db-loc-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("build")).unwrap();
        dir
    }

    #[test]
    fn locate_database_returns_missing_default_when_absent() {
        let dir = temp_locate_dir("missing-default");

        let found = locate_database(&dir, &CppConfig::default());
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(found, DatabaseDiscovery::MissingDefault);
    }

    #[test]
    fn locate_database_rejects_unsafe_relative_build_dir() {
        let dir = temp_locate_dir("unsafe-rel");
        let unsafe_cfg = CppConfig {
            build_dir: Some(PathBuf::from("../outside")),
            ..CppConfig::default()
        };

        let found = locate_database(&dir, &unsafe_cfg);
        let _ = fs::remove_dir_all(&dir);

        assert!(matches!(found, DatabaseDiscovery::MissingExplicit(_)));
    }

    #[test]
    fn locate_database_finds_root_compile_commands_by_default() {
        let dir = temp_locate_dir("root-default");
        fs::write(dir.join("compile_commands.json"), "[]").unwrap();

        let found = locate_database(&dir, &CppConfig::default());
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(
            found,
            DatabaseDiscovery::Found(DatabaseLocation {
                db_path: dir.join("compile_commands.json"),
                build_dir: dir,
            })
        );
    }

    #[test]
    fn locate_database_reports_ambiguous_when_root_and_build_both_exist() {
        let dir = temp_locate_dir("ambiguous");
        fs::write(dir.join("compile_commands.json"), "[]").unwrap();
        fs::write(dir.join("build/compile_commands.json"), "[]").unwrap();

        let found = locate_database(&dir, &CppConfig::default());
        let _ = fs::remove_dir_all(&dir);

        assert!(matches!(found, DatabaseDiscovery::Ambiguous(paths) if paths.len() == 2));
    }

    #[test]
    fn locate_database_uses_explicit_build_dir_even_when_root_exists() {
        let dir = temp_locate_dir("explicit-build");
        fs::write(dir.join("compile_commands.json"), "[]").unwrap();
        fs::write(dir.join("build/compile_commands.json"), "[]").unwrap();
        let explicit_cfg = CppConfig {
            build_dir: Some(PathBuf::from("build")),
            ..CppConfig::default()
        };

        let found = locate_database(&dir, &explicit_cfg);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(
            found,
            DatabaseDiscovery::Found(DatabaseLocation {
                db_path: dir.join("build/compile_commands.json"),
                build_dir: dir.join("build"),
            })
        );
    }

    #[test]
    fn load_returns_error_for_missing_database_file() {
        let dir = temp_locate_dir("load-missing");

        let result = CompilationDatabase::load(&DatabaseLocation {
            db_path: dir.join("nope/compile_commands.json"),
            build_dir: dir.join("nope"),
        });
        let _ = fs::remove_dir_all(&dir);

        assert!(result.is_err());
    }

    #[test]
    fn relative_directory_dot_resolves_against_database_location_not_process_cwd() {
        let loc = DatabaseLocation {
            db_path: abs("/ws/proj/compile_commands.json"),
            build_dir: abs("/ws/proj"),
        };
        let json =
            r#"[{"directory":".","file":"src/a.cpp","arguments":["clang++","-c","src/a.cpp"]}]"#;

        let db = CompilationDatabase::parse(json, loc).unwrap();
        let entry = db.lookup(&abs("/ws/proj/src/a.cpp"));

        assert_eq!(
            entry,
            LookupResult::Unique(&CompileEntry {
                directory: abs("/ws/proj"),
                file: abs("/ws/proj/src/a.cpp"),
                arguments: vec!["clang++".into(), "-c".into(), "src/a.cpp".into()],
                directory_was_relative: true,
            })
        );
    }

    #[test]
    fn generated_rel_path_matches_lowercased_cmakefiles_when_case_insensitive() {
        let generated = is_generated_rel_path(Path::new("cmakefiles/x.cpp"), true);

        assert!(generated);
    }

    #[test]
    fn generated_rel_path_matches_exact_cmakefiles_when_case_sensitive() {
        let generated = is_generated_rel_path(Path::new("CMakeFiles/x.cpp"), false);

        assert!(generated);
    }

    #[test]
    fn generated_rel_path_matches_uppercased_cmake_build_prefix_when_case_insensitive() {
        let generated = is_generated_rel_path(Path::new("CMAKE-BUILD-DEBUG/z.cpp"), true);

        assert!(generated);
    }

    #[test]
    fn generated_rel_path_excludes_normal_source_path() {
        let generated = is_generated_rel_path(Path::new("src/Main.cpp"), true);

        assert!(!generated);
    }

    #[test]
    fn database_limits_allow_exactly_64_mib_and_100000_rows() {
        let path = Path::new("compile_commands.json");
        assert!(check_db_size(path, 67_108_864).is_ok());
        assert!(
            check_db_size(path, 67_108_865)
                .unwrap_err()
                .to_string()
                .contains("64 MiB")
        );
        assert!(check_entry_count(100_000).is_ok());
        assert!(check_entry_count(100_001).is_err());
    }

    #[test]
    fn database_parent_takes_precedence_over_build_directory() {
        let loc = DatabaseLocation {
            db_path: abs("/ws/export/compile_commands.json"),
            build_dir: abs("/ws/build"),
        };
        let json = r#"[{"directory":"src","file":"a.cpp","arguments":["clang++","a.cpp"]}]"#;
        let db = CompilationDatabase::parse(json, loc.clone()).unwrap();
        assert_eq!(db.unique_entries()[0].file, abs("/ws/export/src/a.cpp"));

        let bare = DatabaseLocation {
            db_path: "compile_commands.json".into(),
            ..loc
        };
        let db = CompilationDatabase::parse(json, bare).unwrap();
        assert_eq!(db.unique_entries()[0].file, abs("/ws/build/src/a.cpp"));
    }

    #[test]
    fn unresolved_relative_source_can_alias_any_unique_tu() {
        let root = abs("/ws/proj");
        let loc = DatabaseLocation {
            db_path: root.join("compile_commands.json"),
            build_dir: root.clone(),
        };
        let db = CompilationDatabase::parse(
            r#"[
            {"directory":".","file":"a.cpp","command":"clang++ a.cpp"},
            {"directory":"missing/../unbuilt","file":"b.cpp","command":"clang++ b.cpp"}
        ]"#,
            loc,
        )
        .unwrap();

        assert!(db.has_unresolvable_stem(OsStr::new("a")));
        assert_eq!(db.lookup(&root.join("a.cpp")), LookupResult::Ambiguous);
        assert!(db.unique_entries().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn unresolved_header_alias_conflicts_only_with_its_canonical_source() {
        let root = dunce::canonicalize(temp_locate_dir("header-alias")).unwrap();
        let source = root.join("a.cpp");
        fs::write(&source, "").unwrap();
        for alias in ["alias.cpp", "alias.h"] {
            std::os::unix::fs::symlink(&source, root.join(alias)).unwrap();
        }
        let loc = DatabaseLocation {
            db_path: root.join("compile_commands.json"),
            build_dir: root.clone(),
        };
        let db = CompilationDatabase::parse(
            r#"[
                {"directory":".","file":"a.cpp","command":"clang++ a.cpp"},
                {"directory":".","file":"alias.cpp","command":"clang++ a.cpp"},
                {"directory":".","file":"alias.cpp","command":"clang++ a.cpp"},
                {"directory":".","file":"b.cpp","command":"clang++ b.cpp"},
                {"directory":"missing/..","file":"alias.h","command":"clang++ alias.h"}
            ]"#,
            loc,
        )
        .unwrap();

        let conflict = db.lookup_with_spellings(&source);
        let other = db.lookup(&root.join("b.cpp"));
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(
            conflict,
            Some(CandidateEntry::Ambiguous(&[source, root.join("alias.cpp")]))
        );
        assert!(matches!(other, LookupResult::Unique(_)));
    }

    #[test]
    fn unresolved_absolute_source_conflicts_only_with_its_own_key() {
        let root = abs("/ws/proj");
        let loc = DatabaseLocation {
            db_path: root.join("compile_commands.json"),
            build_dir: root.clone(),
        };
        let json = rooted(
            r#"[
            {"directory":".","file":"a.cpp","command":"clang++ a.cpp"},
            {"directory":"missing/../unbuilt","file":"/ws/proj/a.cpp","command":"clang++ a.cpp"},
            {"directory":"missing/../unbuilt","file":"/ws/proj/b.cpp","command":"clang++ b.cpp"}
        ]"#,
        );
        let db = CompilationDatabase::parse(&json, loc).unwrap();

        assert!(db.has_unresolvable_stem(OsStr::new("a")));
        assert!(!db.has_unresolvable_stem(OsStr::new("c")));
        for name in ["a.cpp", "b.cpp"] {
            let path = root.join(name);
            assert_eq!(
                db.lookup_with_spellings(&path),
                Some(CandidateEntry::Ambiguous(std::slice::from_ref(&path)))
            );
        }
    }

    #[test]
    fn missing_descendants_retain_unresolved_parent_components() {
        let dir = temp_locate_dir("missing-child");
        let prefix = dunce::canonicalize(&dir).unwrap();
        let key = canonical_key_best_effort(&dir.join("missing/inner/../a.cpp"));
        fs::remove_dir_all(dir).unwrap();

        assert_eq!(
            key,
            canonical_key_from_canonical(prefix.join("missing/inner/../a.cpp"))
        );
    }

    #[test]
    fn filename_matching_respects_host_case_rules() {
        let name = OsStr::new("lib.h");
        assert!(os_file_names_match(name, name));
        assert!(!os_file_names_match(name, OsStr::new("other.h")));
        assert_eq!(
            os_file_names_match(name, OsStr::new("LIB.H")),
            cfg!(any(windows, target_os = "macos"))
        );
    }

    #[test]
    fn display_uses_original_case_only_when_a_matching_length_suffix_exists() {
        let file = Path::new("Source/Name.cpp");
        assert_eq!(
            display_relative_path(file, Path::new("name.cpp")),
            "Name.cpp"
        );
        assert_eq!(
            display_relative_path(file, Path::new("long/src/name.cpp")),
            "long/src/name.cpp"
        );
        assert_eq!(display_relative_path(file, Path::new("")), "");
    }

    #[test]
    fn foreign_drive_paths_are_not_relative_to_the_row_directory() {
        let path = r"C:\src\file.cpp";
        assert_eq!(join_entry_path(Path::new("build"), path), Path::new(path));
    }
}
