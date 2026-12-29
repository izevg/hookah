//! Single-file and translation-unit specialization for C/C++ tools.
//!
//! Groups `clang-tidy` and `clang -fsyntax-only` requests by translation unit, merges header
//! filters per TU, tracks exact per-command target coverage and uncovered skip reasons, and
//! mirrors `clang-format`'s `.clang-format-ignore` rules (ordered negation, nested files,
//! directory scoping, and slash-aware wildcards).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use hookah_domain::project::Project;
use hookah_domain::toolchain::{
    Arg, CheckKind, CommandSpec, SkippedTargets, Specialization, SpecializedTool, Tool,
};

use crate::config::cpp::CppConfig;
use crate::config::env::{self, Host};
use crate::ecosystems::output::normalize;

use super::compilation::database::{CompilationDatabase, LookupResult, canonical_key};
use super::compilation::driver::{build_syntax_command, has_unsafe_flags, resolve_clang_driver};
use super::compilation::headers::{TargetResolution, resolve_target};
use super::detect::{
    CLANG, CLANG_FORMAT, CLANG_TIDY, CTEST, ValidatedDb, path_dirs_from_host,
    resolve_valid_database,
};

/// Specializes `tool` for project-relative `targets`, carrying covered scopes and skip reasons.
/// Non-C++ tools (such as external slop analyzers) pass through unchanged. Bare `ctest` is never
/// allowed to bypass the ordered test barrier via direct specialization.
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
        _ => Specialization {
            commands: vec![SpecializedTool {
                tool: tool.clone(),
                covered: targets.to_vec(),
            }],
            skipped: Vec::new(),
        },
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

fn literal_tool(tool: &Tool, root: &Path, args: Vec<Arg>) -> Tool {
    let mut specialized = tool.clone();
    specialized.command = CommandSpec::new(
        tool.command.program.clone(),
        args,
        root,
        tool.command.timeout,
    )
    .with_env(tool.command.env.clone());
    specialized
}

struct TidyGroup {
    tu_path: PathBuf,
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
    let build_dir_arg = db.location.build_dir.to_string_lossy().into_owned();
    let mut groups: Vec<TidyGroup> = Vec::new();
    let mut index_by_tu: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut skipped = Vec::new();

    for target in targets {
        let resolved = match resolve_target(&project.root, target, &cfg, &db) {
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
        let tu_key = canonical_key(&resolved.tu_path);
        let group_idx = match index_by_tu.get(&tu_key).copied() {
            Some(idx) => idx,
            None => {
                let idx = groups.len();
                index_by_tu.insert(tu_key, idx);
                groups.push(TidyGroup {
                    tu_path: resolved.tu_path,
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

    let commands = groups
        .into_iter()
        .map(|group| {
            let mut args = vec![
                Arg::Literal("-p".into()),
                Arg::Literal(build_dir_arg.clone()),
            ];
            if let Some(merged) = merge_header_filters(&group.header_filters) {
                args.push(Arg::Literal(format!("--header-filter={merged}")));
            }
            args.push(Arg::Literal(group.tu_path.to_string_lossy().into_owned()));
            SpecializedTool {
                tool: literal_tool(tool, &project.root, args),
                covered: group.covered,
            }
        })
        .collect();

    Specialization { commands, skipped }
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
        let resolved = match resolve_target(&project.root, target, &cfg, &db) {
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
            .and_then(|prog| resolve_clang_driver(prog, &path_dirs))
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
    let mut ignored = false;
    for dir in dirs {
        let ignore_file = root.join(&dir).join(".clang-format-ignore");
        let Ok(text) = fs::read_to_string(&ignore_file) else {
            continue;
        };
        let sub_rel = match rel_path.strip_prefix(&dir) {
            Ok(stripped) => stripped.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let (negated, pattern) = match trimmed.strip_prefix('!') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, trimmed),
            };
            if ignore_pattern_matches(&pattern.replace('\\', "/"), &sub_rel) {
                ignored = !negated;
            }
        }
    }
    ignored
}

fn ignore_pattern_matches(raw_pattern: &str, rel: &str) -> bool {
    let dir_only = raw_pattern.ends_with('/');
    let trimmed = raw_pattern.trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    let anchored = trimmed.starts_with('/');
    let pattern = trimmed.trim_start_matches('/');
    if dir_only {
        return matches_directory_pattern(pattern, anchored, rel);
    }
    if anchored || pattern.contains('/') {
        return glob_match_path(pattern, rel);
    }
    let file_name = rel.rsplit('/').next().unwrap_or(rel);
    glob_match_segment(pattern, file_name)
}

fn matches_directory_pattern(pattern: &str, anchored: bool, rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    if anchored || pattern.contains('/') {
        let mut prefix = String::new();
        for (idx, part) in parts.iter().enumerate() {
            if idx > 0 {
                prefix.push('/');
            }
            prefix.push_str(part);
            if glob_match_path(pattern, &prefix) {
                return true;
            }
        }
        return false;
    }
    parts
        .iter()
        .any(|segment| glob_match_segment(pattern, segment))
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
    fn specialize_clang_format_supports_ordered_negation_nested_ignore_and_slash_wildcards() {
        let dir = Dir::new("fmt-neg");
        dir.write(".clang-format-ignore", "*.cpp\n!test.cpp\nsrc/*.cpp\n");
        dir.write("sub/.clang-format-ignore", "!keep.cpp\n");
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
                "other.cpp".into(),
                "src/direct.cpp".into(),
                "src/nested/test.cpp".into(),
                "sub/keep.cpp".into(),
                "sub/drop.cpp".into(),
            ],
        );

        let covered: Vec<String> = spec
            .commands
            .iter()
            .flat_map(|c| c.covered.clone())
            .collect();
        assert_eq!(
            covered,
            vec!["test.cpp", "src/nested/test.cpp", "sub/keep.cpp"]
        );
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
