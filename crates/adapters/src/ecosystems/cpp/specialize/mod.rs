//! Single-file and translation-unit specialization for C/C++ tools.
//!
//! Groups `clang-tidy` and `clang -fsyntax-only` requests by translation unit, validates sole
//! positional inputs for both semantic tools, materializes normalized compilation databases when
//! rows use relative directories, merges header filters per TU (preserving `.clang-tidy`
//! `HeaderFilterRegex` semantics), tracks exact per-command target coverage and uncovered skip
//! reasons, and mirrors native `clang-format`'s nearest-file relative-path `.clang-format-ignore`
//! rules.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use hookah_domain::project::Project;
use hookah_domain::slop::ExternalSlopEngine;
use hookah_domain::toolchain::{
    Arg, CheckKind, CommandSpec, SkippedTargets, Specialization, SpecializedTool, Tool,
};

use crate::config::env::{self, Host};
use crate::ecosystems::output::normalize;

use super::compilation::database::{CompileEntry, canonical_key, join_entry_path};
use super::compilation::headers::{HeaderProbeCache, RequestProbeBudget, RequestProbeCache};
use super::detect::{CLANG, CLANG_FORMAT, CLANG_TIDY, CTEST};

mod config;
mod format;
mod semantic;
mod tidy;

use config::distinct_spelling_directories;
pub(crate) use config::{
    EffectiveHeaderFilter, EffectiveTidyConfig, RequestTidyFailureCache, TidyConfigCache,
    TidyConfigLookup, resolve_effective_tidy_config,
};
use format::specialize_format;
use semantic::specialize_clang;
pub(crate) use tidy::database::cleanup_tidy_db;
use tidy::specialize_tidy;

/// Controls whether parsed `clang-tidy` diagnostics are kept verbatim or post-filtered under an
/// empty effective project `HeaderFilterRegex`. When `OnlyCoveredAndTu` is active,
/// `specialize_tidy` passes the merged selected-header regex (`--header-filter=<merged>`), while
/// output parsing drops advisory warnings outside the TU and covered headers, preserves genuine
/// compiler errors, and counts excluded `-warnings-as-errors` diagnostics to explain non-zero
/// exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TidyHeaderFilterMode {
    #[default]
    Passthrough,
    OnlyCoveredAndTu,
}

/// Per-invocation alias attribution, post-parse header filtering policy, and uncertified-probe
/// header list for a specialized TU.
#[derive(Debug, Clone, Default)]
pub(crate) struct TargetRunContext {
    pub(crate) aliases: Vec<(PathBuf, PathBuf)>,
    pub(crate) filter_mode: TidyHeaderFilterMode,
    pub(crate) uncertified_targets: Vec<String>,
}

/// Maps each specialized TU invocation's canonical TU key to the canonical-path -> project-relative
/// target identities it covers, so diagnostics reported on symlink aliases (such as `alias.cpp` ->
/// `a.cpp`) or transitive header spellings are attributed back to the selected project-relative
/// path before changed-line filtering.
#[derive(Default)]
pub(crate) struct TargetAliasCache {
    by_tu: Mutex<BTreeMap<PathBuf, TargetRunContext>>,
}

impl TargetAliasCache {
    pub(crate) fn record(
        &self,
        project_root: &Path,
        tu_path: &Path,
        covered: &[String],
        filter_mode: TidyHeaderFilterMode,
        uncertified_targets: Vec<String>,
    ) {
        let mut pairs: Vec<(PathBuf, PathBuf)> = covered
            .iter()
            .map(|rel| {
                (
                    canonical_key(&project_root.join(rel)),
                    normalize(Path::new(rel)),
                )
            })
            .collect();
        let tu_key = canonical_key(tu_path);
        if !pairs.iter().any(|(key, _)| key == &tu_key) {
            let tu_rel = tu_path
                .strip_prefix(project_root)
                .map(normalize)
                .unwrap_or_else(|_| normalize(tu_path));
            pairs.push((tu_key.clone(), tu_rel));
        }
        let mut guard = self
            .by_tu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            tu_key,
            TargetRunContext {
                aliases: pairs,
                filter_mode,
                uncertified_targets,
            },
        );
    }

    pub(crate) fn lookup_for_tool(&self, tool: &Tool) -> TargetRunContext {
        let Some(tu) = tu_path_from_tool(tool) else {
            return TargetRunContext::default();
        };
        let guard = self
            .by_tu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&canonical_key(&tu)).cloned().unwrap_or_default()
    }

    pub(crate) fn clear_for_tool(&self, tool: &Tool) {
        let Some(tu) = tu_path_from_tool(tool) else {
            return;
        };
        let mut guard = self
            .by_tu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&canonical_key(&tu));
    }
}

/// Shared and request-local C/C++ specialization caches bundled for clean plumbing.
#[derive(Default, Clone, Copy)]
pub(crate) struct CppCaches<'a> {
    pub(crate) aliases: Option<&'a TargetAliasCache>,
    pub(crate) probe_cache: Option<&'a HeaderProbeCache>,
    pub(crate) tidy_configs: Option<&'a TidyConfigCache>,
    pub(crate) request_probes: Option<&'a RequestProbeCache>,
    pub(crate) request_tidy_failures: Option<&'a RequestTidyFailureCache>,
    pub(crate) request_budget: Option<&'a RequestProbeBudget>,
}

pub(crate) fn tu_path_from_tool(tool: &Tool) -> Option<PathBuf> {
    let args = &tool.command.args;
    let last = match args.last()? {
        Arg::Literal(path) if !path.is_empty() => path.as_str(),
        _ => return None,
    };
    let preceded_by_double_dash =
        matches!(args.as_slice(), [.., Arg::Literal(flag), _] if flag == "--");
    if !preceded_by_double_dash && last.starts_with('-') {
        return None;
    }
    Some(join_entry_path(&tool.command.cwd, last))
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
    caches: CppCaches<'_>,
) -> Specialization {
    match (tool.name.as_str(), tool.kind) {
        (CLANG_FORMAT, CheckKind::Format) => specialize_format(project, tool, targets),
        (CLANG_TIDY, CheckKind::Lint) => specialize_tidy(project, host, tool, targets, caches),
        (CLANG, CheckKind::Typecheck) => specialize_clang(project, host, tool, targets, caches),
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

/// Resolves the effective `clang-tidy` configuration across every distinct lexical directory
/// represented by `spellings` (for example `view/a.cpp` and `real/a.cpp`). Returns an error when
/// aliases disagree on their effective configuration so conflicting `.clang-tidy` files never
/// collapse silently by row insertion order.
pub(crate) fn resolve_unique_effective_tidy_config(
    entry: &CompileEntry,
    spellings: &[PathBuf],
    ctx: &TidyConfigLookup<'_>,
) -> Result<EffectiveTidyConfig, String> {
    let reps = distinct_spelling_directories(entry, spellings, ctx.project_root);
    let mut first: Option<EffectiveTidyConfig> = None;
    for path in reps {
        let cfg = resolve_effective_tidy_config(path, ctx)?;
        if let Some(ref baseline) = first {
            if baseline != &cfg {
                return Err(format!(
                    "aliased compilation database entries for {} have conflicting effective .clang-tidy configurations",
                    entry.file.display()
                ));
            }
        } else {
            first = Some(cfg);
        }
    }
    first.ok_or_else(|| "cannot resolve effective .clang-tidy configuration".into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    mod config;
    mod coverage;
    mod format;

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use hookah_domain::project::Ecosystem;

    use super::config::metadata::{
        parse_clang_tidy_meta, parse_dumped_tidy_config, read_project_header_filter,
    };
    use super::config::{
        DUMP_CONFIG_TIMEOUT, TidyConfigKey, collect_clang_tidy_configs,
        query_clang_tidy_dump_config, resolve_nonempty_tidy_program,
    };
    use super::format::{
        glob_match_path, glob_match_segment, is_format_ignored, normalize_ignore_pattern_for,
    };
    use super::tidy::database::tidy_db_dir_from_args;
    use super::tidy::{
        TidyGroup, TidyServices, merge_header_filters, resolve_tidy_header_plan,
        specialize_tidy_with_services,
    };
    use super::*;
    use crate::store::cache_dir::project_cache_dir;
    use hookah_application::ports::CheckRunner;
    use std::collections::BTreeSet;
    use std::fs;
    use std::time::Instant;

    struct Dir(PathBuf);

    impl Dir {
        fn tool(&self, name: &str, kind: CheckKind) -> Tool {
            Tool {
                name: name.into(),
                kind,
                command: CommandSpec::new(
                    name,
                    vec![Arg::Targets],
                    &self.0,
                    Duration::from_secs(30),
                ),
            }
        }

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
            CppCaches::default(),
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
            CppCaches::default(),
        );

        assert_eq!(spec.commands.len(), 1);
        assert_eq!(spec.commands[0].covered, vec!["src/a.cpp"]);
        assert_eq!(spec.commands[0].tool.command.cwd, build);
        assert_eq!(spec.skipped.len(), 1);
        assert_eq!(spec.skipped[0].targets, vec!["src/bad.cpp"]);
        assert!(a.is_file());
    }

    struct FixedDepRunner(String, PathBuf);
    impl CheckRunner for FixedDepRunner {
        fn run(
            &self,
            spec: &CommandSpec,
            targets: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, hookah_application::error::PortError>
        {
            let args = spec.expand_args(targets);
            let hdr_str = self.1.to_string_lossy().replace('\\', "/");
            if let Some(mf_idx) = args.iter().position(|a| a == "-MF")
                && let Some(mf_path) = args.get(mf_idx + 1)
            {
                let _ = fs::write(mf_path, format!("probe: {hdr_str}\n"));
            }
            let tu = args.last().cloned().unwrap_or_default().replace('\\', "/");
            Ok(hookah_application::ports::ProcessOutput {
                exit_code: Some(0),
                stdout: format!(
                    "#include \"{hdr_str}\" /* clang -E -dI */\n# 1 \"{tu}\"\n# 1 \"{hdr_str}\" 1\n"
                ),
                stderr: self.0.replace('\\', "/"),
                timed_out: false,
                output_incomplete: false,
            })
        }
    }

    #[test]
    fn specialize_tidy_groups_source_and_header_into_one_tu_run_and_records_skipped() {
        let dir = Dir::new("tidy-group");
        let hdr = dir.write("include/a.hpp", "int a();\n");
        let a = dir.write("src/a.cpp", "#include \"a.hpp\"\nint a() { return 1; }\n");
        let bad = dir.write("src/bad.cpp", "int b() { return 2; }\n");
        dir.bin("clang++");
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
        let runner = FixedDepRunner(format!(". {}\n", hdr.display()), hdr);

        let services = TidyServices {
            caches: CppCaches::default(),
            probe_runner: Some(&runner),
        };
        let spec = specialize_tidy_with_services(
            &dir.project(),
            &dir.host_with_bin(),
            &tidy,
            &[
                "src/a.cpp".into(),
                "include/a.hpp".into(),
                "src/bad.cpp".into(),
                "src/missing.cpp".into(),
            ],
            &services,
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
            CppCaches::default(),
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
    fn read_project_header_filter_reads_root_yaml_with_comment() {
        let dir = Dir::new("tidy-yaml-root");
        dir.write(
            ".clang-tidy",
            "Checks: 'modernize-*'\nHeaderFilterRegex: '.*' # include project headers\n",
        );
        let root_tu = dir.write("a.cpp", "int a();\n");

        let filter = read_project_header_filter(&dir.0, &root_tu);

        assert_eq!(filter.as_deref(), Some(".*"));
    }

    #[test]
    fn read_project_header_filter_inherits_parent_config_when_enabled() {
        let dir = Dir::new("tidy-yaml-inherit");
        dir.write(
            ".clang-tidy",
            "Checks: 'modernize-*'\nHeaderFilterRegex: '.*' # include project headers\n",
        );
        dir.write(
            "sub_inherit/.clang-tidy",
            "InheritParentConfig: true # yes\n",
        );
        let inherited_tu = dir.write("sub_inherit/b.cpp", "int b();\n");

        let filter = read_project_header_filter(&dir.0, &inherited_tu);

        assert_eq!(filter.as_deref(), Some(".*"));
    }

    #[test]
    fn read_project_header_filter_isolates_child_without_inherit_parent() {
        let dir = Dir::new("tidy-yaml-isolated");
        dir.write(
            ".clang-tidy",
            "Checks: 'modernize-*'\nHeaderFilterRegex: '.*' # include project headers\n",
        );
        dir.write("sub_isolated/.clang-tidy", "Checks: '-*'\n");
        let isolated_tu = dir.write("sub_isolated/c.cpp", "int c();\n");

        let filter = read_project_header_filter(&dir.0, &isolated_tu);

        assert_eq!(filter, None);
    }

    #[test]
    fn parse_clang_tidy_meta_unescapes_double_single_and_plain_yaml_values() {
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

        let foo = is_format_ignored(&dir.0, "foo.cpp");
        let bar = is_format_ignored(&dir.0, "bar.cpp");
        let baz = is_format_ignored(&dir.0, "baz.cpp");
        let zaz = is_format_ignored(&dir.0, "zaz.cpp");
        let other = is_format_ignored(&dir.0, "other.cpp");
        let bx = glob_match_segment("[a-c][!0-9].cpp", "bx.cpp");
        let b5 = glob_match_segment("[a-c][!0-9].cpp", "b5.cpp");

        assert!(!foo);
        assert!(!bar);
        assert!(!baz);
        assert!(zaz);
        assert!(other);
        assert!(bx);
        assert!(!b5);
    }
}
