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
use super::compilation::headers::{TargetResolution, resolve_target};
use super::detect::{
    CLANG, CLANG_FORMAT, CLANG_TIDY, CTEST, ValidatedDb, path_dirs_from_host,
    resolve_valid_database,
};

const TIDY_TEMP_DIR_PREFIX: &str = "tidy-db-";

/// Specializes `tool` for project-relative `targets`, carrying covered scopes and skip reasons.
/// External slop analyzers (`polyscan`) only receive explicitly supported C++ files (suppressing
/// invocation when empty). Bare `ctest` is never allowed to bypass the ordered test barrier via
/// direct specialization.
pub(crate) fn specialize_with_coverage(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
) -> Specialization {
    match (tool.name.as_str(), tool.kind) {
        (CLANG_FORMAT, CheckKind::Format) => specialize_format(project, tool, targets),
        (CLANG_TIDY, CheckKind::Lint) => specialize_tidy(project, host, tool, targets),
        (CLANG, CheckKind::Typecheck) => specialize_clang(project, host, tool, targets),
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
    let supported: Vec<String> = targets
        .iter()
        .filter(|rel| {
            let path = Path::new(rel.as_str());
            if *rel == "." || !super::is_polyscan_cpp_file(path) {
                return false;
            }
            excluded
                .as_deref()
                .is_none_or(|ex| !canonical_key(&project.root.join(path)).starts_with(ex))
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
) -> Specialization {
    if targets.is_empty() {
        return Specialization::default();
    }
    let (cfg, db) = match load_cfg_and_db(&project.root, host) {
        Ok(pair) => pair,
        Err(reason) => return all_skipped(targets, reason),
    };
    let path_dirs = path_dirs_from_host(host);
    let mut groups: Vec<TidyGroup> = Vec::new();
    let mut index_by_tu: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut skipped = Vec::new();

    for target in targets {
        let resolved = match resolve_target(&project.root, target, &cfg, &db, &path_dirs) {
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
    fs::write(
        temp_dir.join("compile_commands.json"),
        entry_json.to_string(),
    )
    .map_err(|err| format!("cannot write normalized compile_commands.json: {err}"))?;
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

fn read_project_header_filter(project_root: &Path, tu_path: &Path) -> Option<String> {
    let root_key = canonical_key(project_root);
    let mut current = tu_path.parent().unwrap_or(project_root).to_path_buf();
    loop {
        let cfg_path = current.join(".clang-tidy");
        if cfg_path.is_file()
            && let Ok(text) = fs::read_to_string(&cfg_path)
        {
            return parse_clang_tidy_header_filter(&text);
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

fn parse_clang_tidy_header_filter(yaml: &str) -> Option<String> {
    for line in yaml.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("HeaderFilterRegex:") else {
            continue;
        };
        let value = rest.trim();
        let unquoted = value
            .strip_prefix('\'')
            .and_then(|v| v.strip_suffix('\''))
            .or_else(|| value.strip_prefix('"').and_then(|v| v.strip_suffix('"')))
            .unwrap_or(value)
            .trim();
        if !unquoted.is_empty() {
            return Some(unquoted.to_owned());
        }
    }
    None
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
) -> Specialization {
    if targets.is_empty() {
        return Specialization::default();
    }
    let (cfg, db) = match load_cfg_and_db(&project.root, host) {
        Ok(pair) => pair,
        Err(reason) => return all_skipped(targets, reason),
    };
    let path_dirs = path_dirs_from_host(host);
    let mut groups: Vec<ClangGroup> = Vec::new();
    let mut index_by_tu: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut skipped = Vec::new();

    for target in targets {
        let resolved = match resolve_target(&project.root, target, &cfg, &db, &path_dirs) {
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
        .map(|group| SpecializedTool {
            tool: Tool {
                name: tool.name.clone(),
                kind: tool.kind,
                command: group.cmd,
            },
            covered: group.covered,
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
        let (negated, pattern) = match trimmed.strip_prefix('!') {
            Some(rest) if !rest.is_empty() => (true, rest),
            _ => (false, trimmed),
        };
        if glob_match_path(&pattern.replace('\\', "/"), &sub_rel) {
            ignored = !negated;
        }
    }
    ignored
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

fn glob_match_segment(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_next, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            pi += 1;
            star_next = Some(pi);
            star_t = ti;
        } else if let Some(next_p) = star_next {
            pi = next_p;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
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
}
