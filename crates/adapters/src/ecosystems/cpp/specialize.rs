//! Single-file and translation-unit specialization for C/C++ tools.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use hookah_domain::project::Project;
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool};

use crate::config::cpp::{CppConfig, load_project};
use crate::ecosystems::output::normalize;

use super::compilation::database::{
    CompilationDatabase, DatabaseDiscovery, LookupResult, locate_database,
};
use super::compilation::driver::{build_syntax_command, has_unsafe_flags};
use super::compilation::headers::resolve_target;
use super::detect::{CLANG, CLANG_FORMAT, CLANG_TIDY};

/// Specializes `tool` for project-relative `targets`, returning literal single-file/TU commands.
/// Non-C++ tools (such as external slop analyzers) pass through unchanged.
pub(crate) fn specialize(project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
    match (tool.name.as_str(), tool.kind) {
        (CLANG_FORMAT, CheckKind::Format) => specialize_format(project, tool, targets),
        (CLANG_TIDY, CheckKind::Lint) => specialize_tidy(project, tool, targets),
        (CLANG, CheckKind::Typecheck) => specialize_clang(project, tool, targets),
        _ => vec![tool.clone()],
    }
}

fn specialize_format(project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
    let ignores = load_format_ignores(&project.root);
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for target in targets {
        let rel = normalize(Path::new(target))
            .to_string_lossy()
            .replace('\\', "/");
        if rel.is_empty() || is_format_ignored(&rel, &ignores) || !seen.insert(rel) {
            continue;
        }
        let abs = project.root.join(target);
        let args = vec![
            Arg::Literal("-i".into()),
            Arg::Literal("--style=file".into()),
            Arg::Literal("--fallback-style=none".into()),
            Arg::Literal(abs.to_string_lossy().into_owned()),
        ];
        out.push(literal_tool(tool, &project.root, args));
    }
    out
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

fn specialize_tidy(project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
    let (cfg, db) = match load_cfg_and_db(&project.root) {
        Some(pair) => pair,
        None => return Vec::new(),
    };
    let build_dir_arg = db.location.build_dir.to_string_lossy().into_owned();
    let mut out = Vec::new();
    let mut seen: BTreeSet<(PathBuf, Option<String>)> = BTreeSet::new();
    for target in targets {
        let Some(resolved) = resolve_target(&project.root, target, &cfg, &db) else {
            continue;
        };
        let LookupResult::Unique(entry) = db.lookup(&resolved.tu_path) else {
            continue;
        };
        if has_unsafe_flags(&entry.arguments) {
            continue;
        }
        let key = (resolved.tu_path.clone(), resolved.header_filter.clone());
        if !seen.insert(key) {
            continue;
        }
        let mut args = vec![
            Arg::Literal("-p".into()),
            Arg::Literal(build_dir_arg.clone()),
        ];
        if let Some(filter) = resolved.header_filter {
            args.push(Arg::Literal(format!("--header-filter={filter}")));
        }
        args.push(Arg::Literal(
            resolved.tu_path.to_string_lossy().into_owned(),
        ));
        out.push(literal_tool(tool, &project.root, args));
    }
    out
}

fn specialize_clang(project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
    let (cfg, db) = match load_cfg_and_db(&project.root) {
        Some(pair) => pair,
        None => return Vec::new(),
    };
    let mut out = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    for target in targets {
        let Some(resolved) = resolve_target(&project.root, target, &cfg, &db) else {
            continue;
        };
        if !seen.insert(resolved.tu_path.clone()) {
            continue;
        }
        let LookupResult::Unique(entry) = db.lookup(&resolved.tu_path) else {
            continue;
        };
        let Some(cmd) = build_syntax_command(entry, &resolved.tu_path, tool.command.timeout) else {
            continue;
        };
        out.push(Tool {
            name: tool.name.clone(),
            kind: tool.kind,
            command: cmd.with_env(tool.command.env.clone()),
        });
    }
    out
}

fn load_cfg_and_db(root: &Path) -> Option<(CppConfig, CompilationDatabase)> {
    let (cfg, _) = load_project(root);
    let DatabaseDiscovery::Found(loc) = locate_database(root, &cfg) else {
        return None;
    };
    let db = CompilationDatabase::load(&loc).ok()?;
    Some((cfg, db))
}

fn load_format_ignores(root: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(root.join(".clang-format-ignore")) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.replace('\\', "/"))
        .collect()
}

fn is_format_ignored(rel: &str, patterns: &[String]) -> bool {
    patterns
        .iter()
        .any(|pattern| ignore_pattern_matches(pattern, rel))
}

fn ignore_pattern_matches(pattern: &str, rel: &str) -> bool {
    if let Some(dir) = pattern.strip_suffix('/') {
        return rel == dir || rel.starts_with(&format!("{dir}/"));
    }
    if pattern.contains('/') {
        wildcard_match(pattern, rel)
    } else {
        let file_name = rel.rsplit('/').next().unwrap_or(rel);
        wildcard_match(pattern, file_name) || wildcard_match(pattern, rel)
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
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

        fn project(&self) -> Project {
            Project {
                root: self.0.clone(),
                ecosystem: Ecosystem::Cpp,
                manifests: vec![],
            }
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn specialize_clang_format_respects_ignore_file_and_passes_absolute_path() {
        let dir = Dir::new("fmt");
        dir.write(".clang-format-ignore", "# generated\ngenerated/\n*.pb.h\n");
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

        let out = specialize(
            &dir.project(),
            &tool,
            &[
                "generated/a.cpp".into(),
                "include/msg.pb.h".into(),
                "src/main.cpp".into(),
            ],
        );

        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].command.expand_args(&[]),
            vec![
                "-i".to_owned(),
                "--style=file".to_owned(),
                "--fallback-style=none".to_owned(),
                dir.0.join("src/main.cpp").to_string_lossy().into_owned(),
            ]
        );
    }

    #[test]
    fn specialize_passes_through_external_slop_and_unknown_tools() {
        let dir = Dir::new("pass");
        let polyscan = Tool {
            name: "polyscan".into(),
            kind: CheckKind::Slop,
            command: CommandSpec::new(
                "polyscan",
                vec![Arg::Targets],
                &dir.0,
                Duration::from_secs(30),
            ),
        };

        let out = specialize(&dir.project(), &polyscan, &["src/a.cpp".into()]);

        assert_eq!(out, vec![polyscan]);
    }
}
