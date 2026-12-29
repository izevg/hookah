//! Single-file and translation-unit specialization for C/C++ tools.
//!
//! Groups `clang-tidy` and `clang -fsyntax-only` requests by translation unit, validates sole
//! positional inputs for both semantic tools, materializes normalized compilation databases when
//! rows use relative directories, merges header filters per TU (preserving `.clang-tidy`
//! `HeaderFilterRegex` semantics), tracks exact per-command target coverage and uncovered skip
//! reasons, and mirrors native `clang-format`'s nearest-file relative-path `.clang-format-ignore`
//! rules.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hookah_domain::project::Project;
use hookah_domain::slop::ExternalSlopEngine;
use hookah_domain::toolchain::{
    Arg, CheckKind, CommandSpec, SkippedTargets, Specialization, SpecializedTool, Tool,
};

use crate::config::cpp::CppConfig;
use crate::config::env::{self, Host};
use crate::ecosystems::output::normalize;
use crate::store::cache_dir::project_cache_dir;

use super::compilation::database::{
    CompilationDatabase, CompileEntry, LookupResult, canonical_key,
};
use super::compilation::driver::{
    build_syntax_command, has_unsafe_flags, resolve_clang_driver, validate_sole_input,
};
use super::compilation::headers::{HeaderProbeContext, TargetResolution, resolve_target};
use super::detect::{
    CLANG, CLANG_FORMAT, CLANG_TIDY, CTEST, ValidatedDb, path_dirs_from_host,
    resolve_valid_database,
};

const TIDY_TEMP_DIR_PREFIX: &str = "tidy-db-";

/// Maps each specialized TU invocation's canonical TU key to the canonical-path -> project-relative
/// target identities it covers, so diagnostics reported on symlink aliases (such as `alias.cpp` ->
/// `a.cpp`) are attributed back to the selected project-relative path before changed-line filtering.
#[derive(Default)]
pub(crate) struct TargetAliasCache {
    by_tu: Mutex<BTreeMap<PathBuf, Vec<(PathBuf, PathBuf)>>>,
}

impl TargetAliasCache {
    pub(crate) fn record(&self, project_root: &Path, tu_path: &Path, covered: &[String]) {
        let pairs: Vec<(PathBuf, PathBuf)> = covered
            .iter()
            .map(|rel| {
                (
                    canonical_key(&project_root.join(rel)),
                    normalize(Path::new(rel)),
                )
            })
            .collect();
        let mut guard = self
            .by_tu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(canonical_key(tu_path), pairs);
    }

    pub(crate) fn lookup_for_tool(&self, tool: &Tool) -> Vec<(PathBuf, PathBuf)> {
        let Some(tu) = tu_path_from_args(&tool.command.args) else {
            return Vec::new();
        };
        let guard = self
            .by_tu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&canonical_key(&tu)).cloned().unwrap_or_default()
    }

    pub(crate) fn clear_for_tool(&self, tool: &Tool) {
        let Some(tu) = tu_path_from_args(&tool.command.args) else {
            return;
        };
        let mut guard = self
            .by_tu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&canonical_key(&tu));
    }
}

fn tu_path_from_args(args: &[Arg]) -> Option<PathBuf> {
    args.last().and_then(|arg| match arg {
        Arg::Literal(path) if !path.is_empty() && !path.starts_with('-') => {
            Some(PathBuf::from(path))
        }
        _ => None,
    })
}

/// Specializes `tool` for project-relative `targets`, carrying covered scopes and skip reasons.
/// External slop analyzers (`polyscan`) only receive explicitly supported C++ files (suppressing
/// invocation when empty). Bare `ctest` is never allowed to bypass the ordered test barrier via
/// direct specialization.
pub(crate) fn specialize_with_coverage(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    aliases: Option<&TargetAliasCache>,
) -> Specialization {
    match (tool.name.as_str(), tool.kind) {
        (CLANG_FORMAT, CheckKind::Format) => specialize_format(project, tool, targets),
        (CLANG_TIDY, CheckKind::Lint) => specialize_tidy(project, host, tool, targets, aliases),
        (CLANG, CheckKind::Typecheck) => specialize_clang(project, host, tool, targets, aliases),
        (CTEST, CheckKind::Test) => all_skipped(
            targets,
            "ctest requires the ordered build and registration barrier".into(),
        ),
        (name, CheckKind::Slop) if name == ExternalSlopEngine::Polyscan.name() => {
            specialize_polyscan(project, host, tool, targets)
        }
        _ => Specialization {
            commands: vec![SpecializedTool {
                tool: tool.clone(),
                covered: targets.to_vec(),
            }],
            skipped: Vec::new(),
        },
    }
}

/// Removes any temporary normalized `compile_commands.json` directory created for `clang-tidy`
/// inside Hookah's project cache directory.
pub(crate) fn cleanup_tidy_db(project_root: &Path, tool: &Tool) {
    let Some(db_dir) = tidy_db_dir_from_args(&tool.command.args) else {
        return;
    };
    let Some(name) = db_dir.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if !name.starts_with(TIDY_TEMP_DIR_PREFIX) {
        return;
    }
    if let Ok(cache_dir) = project_cache_dir(project_root) {
        let cache_key = canonical_key(&cache_dir);
        let dir_key = canonical_key(&db_dir);
        if dir_key.starts_with(&cache_key) && dir_key != cache_key {
            let _ = fs::remove_dir_all(&db_dir);
        }
    }
}

fn tidy_db_dir_from_args(args: &[Arg]) -> Option<PathBuf> {
    for pair in args.windows(2) {
        if let [Arg::Literal(flag), Arg::Literal(dir)] = pair
            && flag == "-p"
        {
            return Some(PathBuf::from(dir));
        }
    }
    None
}

fn specialize_polyscan(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
) -> Specialization {
    let (cfg, _) = env::resolve_cpp(&project.root, host);
    let excluded = super::excluded_build_key(&project.root, &cfg);
    let mut nested_exclusions: BTreeMap<PathBuf, Option<PathBuf>> = BTreeMap::new();
    let supported: Vec<String> = targets
        .iter()
        .filter(|rel| {
            let path = Path::new(rel.as_str());
            if *rel == "." || !super::is_polyscan_cpp_file(path) {
                return false;
            }
            let abs = project.root.join(path);
            let key = canonical_key(&abs);
            if excluded.as_deref().is_some_and(|ex| key.starts_with(ex)) {
                return false;
            }
            !is_excluded_by_nested_cpp_project(
                &project.root,
                &abs,
                &key,
                host,
                &mut nested_exclusions,
            )
        })
        .cloned()
        .collect();
    if supported.is_empty() {
        return Specialization::default();
    }
    let mut args = Vec::new();
    for arg in &tool.command.args {
        match arg {
            Arg::Targets | Arg::EditTargets => {
                args.extend(supported.iter().cloned().map(Arg::Literal));
            }
            other => args.push(other.clone()),
        }
    }
    Specialization {
        commands: vec![SpecializedTool {
            tool: literal_tool(tool, &project.root, args),
            covered: supported,
        }],
        skipped: Vec::new(),
    }
}

fn is_excluded_by_nested_cpp_project(
    project_root: &Path,
    abs_file: &Path,
    file_key: &Path,
    host: &Host,
    cache: &mut BTreeMap<PathBuf, Option<PathBuf>>,
) -> bool {
    let root_key = canonical_key(project_root);
    let Some(parent) = abs_file.parent() else {
        return false;
    };
    for ancestor in parent.ancestors() {
        let anc_key = canonical_key(ancestor);
        if anc_key == root_key || !anc_key.starts_with(&root_key) {
            break;
        }
        if !super::is_nested_project_dir(ancestor) {
            continue;
        }
        let child_ex = cache.entry(anc_key).or_insert_with(|| {
            let (child_cfg, _) = env::resolve_cpp(ancestor, host);
            super::excluded_build_key(ancestor, &child_cfg)
        });
        return child_ex
            .as_deref()
            .is_some_and(|ex| file_key.starts_with(ex));
    }
    false
}

fn specialize_format(project: &Project, tool: &Tool, targets: &[String]) -> Specialization {
    let mut commands = Vec::new();
    let mut seen = BTreeSet::new();
    for target in targets {
        let rel = normalize(Path::new(target))
            .to_string_lossy()
            .replace('\\', "/");
        if rel.is_empty() || !seen.insert(rel.clone()) {
            continue;
        }
        if is_format_ignored(&project.root, &rel) {
            continue;
        }
        let abs = project.root.join(target);
        let args = vec![
            Arg::Literal("-i".into()),
            Arg::Literal("--style=file".into()),
            Arg::Literal("--fallback-style=none".into()),
            Arg::Literal(abs.to_string_lossy().into_owned()),
        ];
        commands.push(SpecializedTool {
            tool: literal_tool(tool, &project.root, args),
            covered: vec![target.clone()],
        });
    }
    Specialization {
        commands,
        skipped: Vec::new(),
    }
}

fn literal_tool(tool: &Tool, cwd: &Path, args: Vec<Arg>) -> Tool {
    let mut specialized = tool.clone();
    specialized.command = CommandSpec::new(
        tool.command.program.clone(),
        args,
        cwd,
        tool.command.timeout,
    )
    .with_env(tool.command.env.clone());
    specialized
}

struct TidyGroup {
    tu_path: PathBuf,
    entry_dir: PathBuf,
    entry: CompileEntry,
    covered: Vec<String>,
    header_filters: BTreeSet<String>,
}

fn specialize_tidy(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    aliases: Option<&TargetAliasCache>,
) -> Specialization {
    if targets.is_empty() {
        return Specialization::default();
    }
    let (cfg, db) = match load_cfg_and_db(&project.root, host) {
        Ok(pair) => pair,
        Err(reason) => return all_skipped(targets, reason),
    };
    let path_dirs = path_dirs_from_host(host);
    let probe = HeaderProbeContext::new(host, &path_dirs, &tool.command.env, tool.command.timeout);
    let mut groups: Vec<TidyGroup> = Vec::new();
    let mut index_by_tu: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut skipped = Vec::new();

    for target in targets {
        let resolved = match resolve_target(&project.root, target, &cfg, &db, &probe) {
            TargetResolution::Resolved(res) => res,
            TargetResolution::Uncovered(reason) => {
                push_skipped(&mut skipped, target.clone(), reason);
                continue;
            }
        };
        let LookupResult::Unique(entry) = db.lookup(&resolved.tu_path) else {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} has no unique entry in compile_commands.json"),
            );
            continue;
        };
        if has_unsafe_flags(&entry.arguments) {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} uses disallowed compiler flags in compile_commands.json"),
            );
            continue;
        }
        if !validate_sole_input(&entry.directory, &entry.arguments, &resolved.tu_path) {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} compile_commands.json command does not match a sole valid input"),
            );
            continue;
        }
        let tu_key = canonical_key(&resolved.tu_path);
        let group_idx = match index_by_tu.get(&tu_key).copied() {
            Some(idx) => idx,
            None => {
                let idx = groups.len();
                index_by_tu.insert(tu_key, idx);
                groups.push(TidyGroup {
                    tu_path: resolved.tu_path,
                    entry_dir: entry.directory.clone(),
                    entry: entry.clone(),
                    covered: Vec::new(),
                    header_filters: BTreeSet::new(),
                });
                idx
            }
        };
        let group = &mut groups[group_idx];
        if !group.covered.contains(target) {
            group.covered.push(target.clone());
        }
        if let Some(filter) = resolved.header_filter {
            group.header_filters.insert(filter);
        }
    }

    let mut commands = Vec::with_capacity(groups.len());
    for group in groups {
        let (db_dir_arg, tu_arg, cwd) =
            match prepare_tidy_db(&project.root, &db.location.build_dir, &group) {
                Ok(triple) => triple,
                Err(reason) => {
                    for covered_target in group.covered {
                        push_skipped(&mut skipped, covered_target, reason.clone());
                    }
                    continue;
                }
            };
        if let Some(cache) = aliases {
            cache.record(&project.root, Path::new(&tu_arg), &group.covered);
        }
        let mut args = vec![Arg::Literal("-p".into()), Arg::Literal(db_dir_arg)];
        if !group.header_filters.is_empty() {
            let mut filters = group.header_filters;
            if let Some(project_filter) = read_project_header_filter(&project.root, &group.tu_path)
            {
                filters.insert(project_filter);
            }
            if let Some(merged) = merge_header_filters(&filters) {
                args.push(Arg::Literal(format!("--header-filter={merged}")));
            }
        }
        args.push(Arg::Literal(tu_arg));
        commands.push(SpecializedTool {
            tool: literal_tool(tool, &cwd, args),
            covered: group.covered,
        });
    }

    Specialization { commands, skipped }
}

fn prepare_tidy_db(
    project_root: &Path,
    original_build_dir: &Path,
    group: &TidyGroup,
) -> Result<(String, String, PathBuf), String> {
    if !group.entry.directory_was_relative {
        let cwd = if group.entry_dir.is_dir() {
            group.entry_dir.clone()
        } else {
            project_root.to_path_buf()
        };
        return Ok((
            original_build_dir.to_string_lossy().into_owned(),
            group.tu_path.to_string_lossy().into_owned(),
            cwd,
        ));
    }
    let canon_dir =
        dunce::canonicalize(&group.entry_dir).unwrap_or_else(|_| normalize(&group.entry_dir));
    let canon_file =
        dunce::canonicalize(&group.tu_path).unwrap_or_else(|_| normalize(&group.tu_path));
    let temp_dir = allocate_tidy_db_dir(project_root)?;
    let entry_json = serde_json::json!([{
        "directory": canon_dir.to_string_lossy(),
        "file": canon_file.to_string_lossy(),
        "arguments": group.entry.arguments,
    }]);
    if let Err(err) = fs::write(
        temp_dir.join("compile_commands.json"),
        entry_json.to_string(),
    ) {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(format!(
            "cannot write normalized compile_commands.json: {err}"
        ));
    }
    let cwd = if canon_dir.is_dir() {
        canon_dir
    } else {
        project_root.to_path_buf()
    };
    Ok((
        temp_dir.to_string_lossy().into_owned(),
        canon_file.to_string_lossy().into_owned(),
        cwd,
    ))
}

fn allocate_tidy_db_dir(project_root: &Path) -> Result<PathBuf, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let cache = project_cache_dir(project_root).map_err(|err| {
        format!("cannot normalize relative compile_commands.json in cache: {err}")
    })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = cache.join(format!(
        "{TIDY_TEMP_DIR_PREFIX}{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).map_err(|err| {
        format!(
            "cannot create tidy cache directory {}: {err}",
            dir.display()
        )
    })?;
    Ok(dir)
}

struct ClangTidyMeta {
    header_filter: Option<String>,
    inherit_parent: bool,
}

fn read_project_header_filter(project_root: &Path, tu_path: &Path) -> Option<String> {
    let root_key = canonical_key(project_root);
    let mut current = tu_path.parent().unwrap_or(project_root).to_path_buf();
    loop {
        let cfg_path = current.join(".clang-tidy");
        if cfg_path.is_file()
            && let Ok(text) = fs::read_to_string(&cfg_path)
        {
            let meta = parse_clang_tidy_meta(&text);
            if meta.header_filter.is_some() {
                return meta.header_filter;
            }
            if !meta.inherit_parent {
                return None;
            }
        }
        if canonical_key(&current) == root_key {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent.to_path_buf();
    }
    None
}

fn parse_clang_tidy_meta(yaml: &str) -> ClangTidyMeta {
    let mut meta = ClangTidyMeta {
        header_filter: None,
        inherit_parent: false,
    };
    for raw_line in yaml.lines() {
        if raw_line.starts_with([' ', '\t', '#']) {
            continue;
        }
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || matches!(trimmed, "---" | "...") {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("HeaderFilterRegex:") {
            meta.header_filter = parse_yaml_scalar(rest);
        } else if let Some(rest) = trimmed.strip_prefix("InheritParentConfig:") {
            meta.inherit_parent =
                parse_yaml_scalar(rest).is_some_and(|v| v.eq_ignore_ascii_case("true"));
        }
    }
    meta
}

fn parse_yaml_scalar(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let decoded = if let Some(rest) = trimmed.strip_prefix('\'') {
        parse_yaml_single_quoted(rest)?
    } else if let Some(rest) = trimmed.strip_prefix('"') {
        parse_yaml_double_quoted(rest)?
    } else {
        strip_yaml_plain_comment(trimmed).to_owned()
    };
    if decoded.is_empty() || matches!(decoded.as_str(), "null" | "~") {
        None
    } else {
        Some(decoded)
    }
}

fn parse_yaml_single_quoted(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                let tail: String = chars.collect();
                let tail_trimmed = tail.trim_start();
                if tail_trimmed.is_empty() || tail_trimmed.starts_with('#') {
                    return Some(out);
                }
                return None;
            }
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_yaml_double_quoted(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let escaped = chars.next()?;
            out.push(match escaped {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '"' => '"',
                '\\' => '\\',
                '/' => '/',
                other => other,
            });
        } else if ch == '"' {
            let tail: String = chars.collect();
            let tail_trimmed = tail.trim_start();
            if tail_trimmed.is_empty() || tail_trimmed.starts_with('#') {
                return Some(out);
            }
            return None;
        } else {
            out.push(ch);
        }
    }
    None
}

fn strip_yaml_plain_comment(trimmed: &str) -> &str {
    let bytes = trimmed.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'#' && (idx == 0 || bytes[idx - 1].is_ascii_whitespace()) {
            return trimmed[..idx].trim_end();
        }
    }
    trimmed.trim_end()
}

fn merge_header_filters(filters: &BTreeSet<String>) -> Option<String> {
    let items: Vec<&str> = filters.iter().map(String::as_str).collect();
    match items.as_slice() {
        [] => None,
        [single] => Some((*single).to_owned()),
        many => Some(format!("({})", many.join("|"))),
    }
}

struct ClangGroup {
    cmd: CommandSpec,
    covered: Vec<String>,
}

fn specialize_clang(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    aliases: Option<&TargetAliasCache>,
) -> Specialization {
    if targets.is_empty() {
        return Specialization::default();
    }
    let (cfg, db) = match load_cfg_and_db(&project.root, host) {
        Ok(pair) => pair,
        Err(reason) => return all_skipped(targets, reason),
    };
    let path_dirs = path_dirs_from_host(host);
    let probe = HeaderProbeContext::new(host, &path_dirs, &tool.command.env, tool.command.timeout);
    let mut groups: Vec<ClangGroup> = Vec::new();
    let mut index_by_tu: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut skipped = Vec::new();

    for target in targets {
        let resolved = match resolve_target(&project.root, target, &cfg, &db, &probe) {
            TargetResolution::Resolved(res) => res,
            TargetResolution::Uncovered(reason) => {
                push_skipped(&mut skipped, target.clone(), reason);
                continue;
            }
        };
        let tu_key = canonical_key(&resolved.tu_path);
        if let Some(&idx) = index_by_tu.get(&tu_key) {
            if !groups[idx].covered.contains(target) {
                groups[idx].covered.push(target.clone());
            }
            continue;
        }
        let LookupResult::Unique(entry) = db.lookup(&resolved.tu_path) else {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} has no unique entry in compile_commands.json"),
            );
            continue;
        };
        let Some(program) = entry
            .arguments
            .first()
            .and_then(|prog| resolve_clang_driver(prog, &entry.directory, &path_dirs))
        else {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!("{target} has no available Clang driver for compile_commands.json entry"),
            );
            continue;
        };
        let Some(cmd) =
            build_syntax_command(entry, &resolved.tu_path, &program, tool.command.timeout)
        else {
            push_skipped(
                &mut skipped,
                target.clone(),
                format!(
                    "{target} compile_commands.json command cannot be safely replayed with clang"
                ),
            );
            continue;
        };
        let idx = groups.len();
        index_by_tu.insert(tu_key, idx);
        groups.push(ClangGroup {
            cmd: cmd.with_env(tool.command.env.clone()),
            covered: vec![target.clone()],
        });
    }

    let commands = groups
        .into_iter()
        .map(|group| {
            if let Some(cache) = aliases
                && let Some(tu) = tu_path_from_args(&group.cmd.args)
            {
                cache.record(&project.root, &tu, &group.covered);
            }
            SpecializedTool {
                tool: Tool {
                    name: tool.name.clone(),
                    kind: tool.kind,
                    command: group.cmd,
                },
                covered: group.covered,
            }
        })
        .collect();

    Specialization { commands, skipped }
}

fn load_cfg_and_db(root: &Path, host: &Host) -> Result<(CppConfig, CompilationDatabase), String> {
    let (cfg, _) = env::resolve_cpp(root, host);
    match resolve_valid_database(root, &cfg) {
        ValidatedDb::Ready(_, db) => Ok((cfg, db)),
        ValidatedDb::Unavailable(reason) => Err(reason),
    }
}

fn all_skipped(targets: &[String], reason: String) -> Specialization {
    Specialization {
        commands: Vec::new(),
        skipped: vec![SkippedTargets {
            targets: targets.to_vec(),
            reason,
        }],
    }
}

fn push_skipped(skipped: &mut Vec<SkippedTargets>, target: String, reason: String) {
    if let Some(existing) = skipped.iter_mut().find(|item| item.reason == reason) {
        if !existing.targets.contains(&target) {
            existing.targets.push(target);
        }
    } else {
        skipped.push(SkippedTargets {
            targets: vec![target],
            reason,
        });
    }
}

/// Mirrors native `clang-format` `.clang-format-ignore` semantics:
/// locates the nearest `.clang-format-ignore` walking up from the file's directory to `root`
/// (without inheriting exclusions across nested ignore files), and matches patterns directly
/// against the path relative to that ignore file's directory.
fn is_format_ignored(root: &Path, rel: &str) -> bool {
    let rel_path = Path::new(rel);
    let mut dirs: Vec<PathBuf> = vec![PathBuf::new()];
    if let Some(parent) = rel_path.parent() {
        let mut accum = PathBuf::new();
        for comp in parent.components() {
            accum.push(comp);
            if !accum.as_os_str().is_empty() {
                dirs.push(accum.clone());
            }
        }
    }
    let Some((nearest_dir, text)) = dirs.into_iter().rev().find_map(|dir| {
        let ignore_file = root.join(&dir).join(".clang-format-ignore");
        fs::read_to_string(&ignore_file)
            .ok()
            .map(|content| (dir, content))
    }) else {
        return false;
    };
    let Ok(stripped) = rel_path.strip_prefix(&nearest_dir) else {
        return false;
    };
    let sub_rel = stripped.to_string_lossy().replace('\\', "/");
    let mut ignored = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, raw_pattern) = match trimmed.strip_prefix('!') {
            Some(rest) if !rest.is_empty() => (true, rest),
            _ => (false, trimmed),
        };
        let normalized_pat = normalize_ignore_pattern(raw_pattern);
        if !normalized_pat.is_empty() && glob_match_path(&normalized_pat, &sub_rel) {
            ignored = !negated;
        }
    }
    ignored
}

fn normalize_ignore_pattern(raw: &str) -> String {
    let mut normalized = raw.replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_owned();
    }
    let segs: Vec<&str> = normalized
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    segs.join("/")
}

fn glob_match_path(pattern: &str, path: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    let path_segs: Vec<&str> = path.split('/').collect();
    match_segments(&pat_segs, &path_segs)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            match_segments(&pat[1..], path) || (!path.is_empty() && match_segments(pat, &path[1..]))
        }
        (Some(&p), Some(&t)) => glob_match_segment(p, t) && match_segments(&pat[1..], &path[1..]),
        _ => false,
    }
}

enum GlobToken {
    Literal(char),
    AnyChar,
    Star,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

fn parse_glob_tokens(pattern: &str) -> Vec<GlobToken> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::with_capacity(chars.len());
    let mut idx = 0usize;
    while idx < chars.len() {
        match chars[idx] {
            '*' => {
                tokens.push(GlobToken::Star);
                idx += 1;
            }
            '?' => {
                tokens.push(GlobToken::AnyChar);
                idx += 1;
            }
            '[' => {
                if let Some((token, next_idx)) = parse_char_class(&chars, idx + 1) {
                    tokens.push(token);
                    idx = next_idx;
                } else {
                    tokens.push(GlobToken::Literal('['));
                    idx += 1;
                }
            }
            ch => {
                tokens.push(GlobToken::Literal(ch));
                idx += 1;
            }
        }
    }
    tokens
}

fn parse_char_class(chars: &[char], start: usize) -> Option<(GlobToken, usize)> {
    let mut idx = start;
    if idx >= chars.len() {
        return None;
    }
    let negated = matches!(chars[idx], '!' | '^');
    if negated {
        idx += 1;
    }
    let mut ranges = Vec::new();
    let content_start = idx;
    while idx < chars.len() {
        if chars[idx] == ']' && idx > content_start {
            return Some((GlobToken::Class { negated, ranges }, idx + 1));
        }
        let lo = chars[idx];
        if idx + 2 < chars.len() && chars[idx + 1] == '-' && chars[idx + 2] != ']' {
            ranges.push((lo, chars[idx + 2]));
            idx += 3;
        } else {
            ranges.push((lo, lo));
            idx += 1;
        }
    }
    None
}

fn token_matches(token: &GlobToken, ch: char) -> bool {
    match token {
        GlobToken::Literal(expected) => *expected == ch,
        GlobToken::AnyChar => true,
        GlobToken::Star => false,
        GlobToken::Class { negated, ranges } => {
            let in_class = ranges.iter().any(|&(lo, hi)| lo <= ch && ch <= hi);
            if *negated { !in_class } else { in_class }
        }
    }
}

fn glob_match_segment(pattern: &str, text: &str) -> bool {
    let tokens = parse_glob_tokens(pattern);
    let chars: Vec<char> = text.chars().collect();
    let m = chars.len();
    let mut dp = vec![false; m + 1];
    dp[0] = true;
    for token in &tokens {
        let mut next = vec![false; m + 1];
        if matches!(token, GlobToken::Star) {
            let mut matched = false;
            for j in 0..=m {
                matched |= dp[j];
                next[j] = matched;
            }
        } else {
            for j in 0..m {
                if dp[j] && token_matches(token, chars[j]) {
                    next[j + 1] = true;
                }
            }
        }
        dp = next;
    }
    dp[m]
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use hookah_domain::project::Ecosystem;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-cpp-spec-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(dunce::canonicalize(path).unwrap())
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn bin(&self, name: &str) -> PathBuf {
            let exe = if cfg!(windows) {
                format!("{name}.exe")
            } else {
                name.to_owned()
            };
            let path = self.write(&format!("bin/{exe}"), "");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }

        fn project(&self) -> Project {
            Project {
                root: self.0.clone(),
                ecosystem: Ecosystem::Cpp,
                manifests: vec![],
            }
        }

        fn host_with_bin(&self) -> Host {
            let bin = self.0.join("bin").to_string_lossy().into_owned();
            Host {
                var: Box::new(move |key| (key == "PATH").then(|| bin.clone())),
                windows: cfg!(windows),
            }
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn specialize_clang_format_matches_native_nearest_file_and_relative_path_rules() {
        let dir = Dir::new("fmt-native");
        dir.write(".clang-format-ignore", "*.cpp\n!test.cpp\nsrc/*.cpp\n");
        dir.write("src/.clang-format-ignore", "other.cpp\n");
        let tool = Tool {
            name: CLANG_FORMAT.into(),
            kind: CheckKind::Format,
            command: CommandSpec::new(
                "clang-format",
                vec![Arg::Targets],
                &dir.0,
                Duration::from_secs(30),
            ),
        };

        let spec = specialize_with_coverage(
            &dir.project(),
            &dir.host_with_bin(),
            &tool,
            &[
                "test.cpp".into(),
                "root_drop.cpp".into(),
                "sub/s.cpp".into(),
                "src/test.cpp".into(),
                "src/other.cpp".into(),
            ],
            None,
        );

        let covered: Vec<String> = spec
            .commands
            .iter()
            .flat_map(|c| c.covered.clone())
            .collect();
        assert_eq!(covered, vec!["test.cpp", "sub/s.cpp", "src/test.cpp"]);
    }

    #[test]
    fn specialize_tidy_rejects_mismatched_input_and_preserves_entry_cwd() {
        let dir = Dir::new("tidy-validate");
        let a = dir.write("src/a.cpp", "int a() { return 1; }\n");
        let bad = dir.write("src/bad.cpp", "int b = undeclared;\n");
        let build = dir.0.join("build");
        dir.write(
            "build/compile_commands.json",
            &serde_json::json!([
                {"directory": build.to_string_lossy(), "file": "../src/a.cpp", "arguments": ["clang++", "-c", "../src/a.cpp"]},
                {"directory": build.to_string_lossy(), "file": bad.to_string_lossy(), "arguments": ["clang++", "-c", "bogus.cpp"]},
            ])
            .to_string(),
        );
        let tidy = Tool {
            name: CLANG_TIDY.into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(
                "clang-tidy",
                vec![Arg::Targets],
                &dir.0,
                Duration::from_secs(30),
            ),
        };

        let spec = specialize_with_coverage(
            &dir.project(),
            &dir.host_with_bin(),
            &tidy,
            &["src/a.cpp".into(), "src/bad.cpp".into()],
            None,
        );

        assert_eq!(spec.commands.len(), 1);
        assert_eq!(spec.commands[0].covered, vec!["src/a.cpp"]);
        assert_eq!(spec.commands[0].tool.command.cwd, build);
        assert_eq!(spec.skipped.len(), 1);
        assert_eq!(spec.skipped[0].targets, vec!["src/bad.cpp"]);
        assert!(a.is_file());
    }

    #[test]
    fn specialize_tidy_groups_source_and_header_into_one_tu_run_and_records_skipped() {
        let dir = Dir::new("tidy-group");
        dir.write("include/a.hpp", "int a();\n");
        let a = dir.write("src/a.cpp", "#include \"a.hpp\"\nint a() { return 1; }\n");
        let bad = dir.write("src/bad.cpp", "int b() { return 2; }\n");
        let inc = dir.0.join("include");
        dir.write(
            "build/compile_commands.json",
            &serde_json::json!([
                {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), "-std=c++20", a.to_string_lossy()]},
                {"directory": dir.0.join("build").to_string_lossy(), "file": bad.to_string_lossy(), "arguments": ["clang++", "-fplugin=x.so", bad.to_string_lossy()]},
            ])
            .to_string(),
        );
        let tidy = Tool {
            name: CLANG_TIDY.into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(
                "clang-tidy",
                vec![Arg::Targets],
                &dir.0,
                Duration::from_secs(30),
            ),
        };

        let spec = specialize_with_coverage(
            &dir.project(),
            &dir.host_with_bin(),
            &tidy,
            &[
                "src/a.cpp".into(),
                "include/a.hpp".into(),
                "src/bad.cpp".into(),
                "src/missing.cpp".into(),
            ],
            None,
        );

        assert_eq!(spec.commands.len(), 1);
        assert_eq!(spec.commands[0].covered, vec!["src/a.cpp", "include/a.hpp"]);
        assert!(spec.commands[0].tool.command.expand_args(&[])[2].starts_with("--header-filter="));
        assert_eq!(spec.skipped.len(), 2);
        assert_eq!(spec.skipped[0].targets, vec!["src/bad.cpp"]);
        assert_eq!(spec.skipped[1].targets, vec!["src/missing.cpp"]);
    }

    #[test]
    fn specialize_clang_resolves_per_tu_driver_and_tracks_uncovered_targets() {
        let dir = Dir::new("clang-partial");
        let c_file = dir.write("src/c_unit.c", "int c_fn(void) { return 0; }\n");
        let cpp_file = dir.write("src/cpp_unit.cpp", "int cpp_fn() { return 0; }\n");
        dir.bin("clang");
        dir.bin("clang++");
        dir.write(
            "build/compile_commands.json",
            &serde_json::json!([
                {"directory": dir.0.join("build").to_string_lossy(), "file": c_file.to_string_lossy(), "arguments": ["/obsolete/clang", c_file.to_string_lossy()]},
                {"directory": dir.0.join("build").to_string_lossy(), "file": cpp_file.to_string_lossy(), "arguments": ["/obsolete/clang++", cpp_file.to_string_lossy()]}
            ])
            .to_string(),
        );
        let clang = Tool {
            name: CLANG.into(),
            kind: CheckKind::Typecheck,
            command: CommandSpec::new(
                "clang++",
                vec![Arg::Targets],
                &dir.0,
                Duration::from_secs(30),
            ),
        };

        let spec = specialize_with_coverage(
            &dir.project(),
            &dir.host_with_bin(),
            &clang,
            &[
                "src/c_unit.c".into(),
                "src/cpp_unit.cpp".into(),
                "src/uncovered.cpp".into(),
            ],
            None,
        );

        assert_eq!(spec.commands.len(), 2);
        assert_eq!(spec.commands[0].covered, vec!["src/c_unit.c"]);
        assert_eq!(spec.commands[1].covered, vec!["src/cpp_unit.cpp"]);
        assert_eq!(
            Path::new(&spec.commands[0].tool.command.program).file_stem(),
            Some(std::ffi::OsStr::new("clang"))
        );
        assert_eq!(
            Path::new(&spec.commands[1].tool.command.program).file_stem(),
            Some(std::ffi::OsStr::new("clang++"))
        );
        assert_eq!(spec.skipped.len(), 1);
        assert_eq!(spec.skipped[0].targets, vec!["src/uncovered.cpp"]);
    }

    #[test]
    fn read_project_header_filter_parses_yaml_comments_quotes_and_inherit_parent() {
        let dir = Dir::new("tidy-yaml");
        dir.write(
            ".clang-tidy",
            "Checks: 'modernize-*'\nHeaderFilterRegex: '.*' # include project headers\n",
        );
        let root_tu = dir.write("a.cpp", "int a();\n");
        assert_eq!(
            read_project_header_filter(&dir.0, &root_tu).as_deref(),
            Some(".*")
        );

        dir.write(
            "sub_inherit/.clang-tidy",
            "InheritParentConfig: true # yes\n",
        );
        let inherited_tu = dir.write("sub_inherit/b.cpp", "int b();\n");
        assert_eq!(
            read_project_header_filter(&dir.0, &inherited_tu).as_deref(),
            Some(".*")
        );

        dir.write("sub_isolated/.clang-tidy", "Checks: '-*'\n");
        let isolated_tu = dir.write("sub_isolated/c.cpp", "int c();\n");
        assert_eq!(read_project_header_filter(&dir.0, &isolated_tu), None);

        let double_quoted =
            parse_clang_tidy_meta("HeaderFilterRegex: \"include/.*\\\\.hpp\" # double quoted\n");
        let single_escaped =
            parse_clang_tidy_meta("HeaderFilterRegex: 'a''b/.*' # single escaped\n");
        let plain_comment = parse_clang_tidy_meta("HeaderFilterRegex: src/.* # plain\n");
        assert_eq!(
            double_quoted.header_filter.as_deref(),
            Some(r"include/.*\.hpp")
        );
        assert_eq!(single_escaped.header_filter.as_deref(), Some("a'b/.*"));
        assert_eq!(plain_comment.header_filter.as_deref(), Some("src/.*"));
    }

    #[test]
    fn clang_format_ignore_supports_character_classes_and_leading_dotslash() {
        let dir = Dir::new("fmt-glob-ext");
        dir.write(
            ".clang-format-ignore",
            "*.cpp\n!f[o]o.cpp\n!./bar.cpp\n![!z]az.cpp\n",
        );

        assert!(!is_format_ignored(&dir.0, "foo.cpp"));
        assert!(!is_format_ignored(&dir.0, "bar.cpp"));
        assert!(!is_format_ignored(&dir.0, "baz.cpp"));
        assert!(is_format_ignored(&dir.0, "zaz.cpp"));
        assert!(is_format_ignored(&dir.0, "other.cpp"));
        assert!(glob_match_segment("[a-c][!0-9].cpp", "bx.cpp"));
        assert!(!glob_match_segment("[a-c][!0-9].cpp", "b5.cpp"));
    }
}
