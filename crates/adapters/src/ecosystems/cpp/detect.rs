//! C/C++ toolchain detection for `clang-format`, `clang-tidy`, opt-in `clang -fsyntax-only`, and
//! `ctest`. Never activates a tool unless the project configures it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hookah_domain::project::Project;
use hookah_domain::toolchain::{
    Arg, CheckKind, CommandSpec, MissingTool, Tool, ToolNote, Toolchain,
};

use crate::config::cpp::{CppConfig, CppLintTool, CppTestRunner, CppTypecheckTool};
use crate::config::env::{self, Host};
use crate::ecosystems::python::detect::env::{exe_names, is_executable};

use super::compilation::database::{
    CompilationDatabase, DatabaseDiscovery, DatabaseLocation, locate_database,
};
use super::compilation::driver::{is_clang_driver, resolve_clang_driver};

pub(crate) const CLANG_FORMAT: &str = "clang-format";
pub(crate) const CLANG_TIDY: &str = "clang-tidy";
pub(crate) const CLANG: &str = "clang";
pub(crate) const CTEST: &str = "ctest";
pub(crate) const CMAKE: &str = "cmake";

const FORMAT_TIMEOUT: Duration = Duration::from_secs(30);
const LINT_TIMEOUT: Duration = Duration::from_secs(60);
const TYPECHECK_TIMEOUT: Duration = Duration::from_secs(60);
const TEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Detects configured C/C++ tools for `project` using `host` for layered config and `PATH`.
pub(crate) fn detect_with_host(project: &Project, host: &Host) -> Toolchain {
    let path_dirs = path_dirs_from_host(host);
    detect_with_host_and_path(project, host, &path_dirs)
}

/// Detects configured C/C++ tools for `project` using `host` and an explicit `path_dirs` list.
pub(crate) fn detect_with_host_and_path(
    project: &Project,
    host: &Host,
    path_dirs: &[PathBuf],
) -> Toolchain {
    let (cfg, cfg_warnings) = env::resolve_cpp(&project.root, host);
    let mut state = DetectState::default();
    for warning in cfg_warnings {
        let note = ToolNote::new(CheckKind::Lint, warning);
        if !state.notes.contains(&note) {
            state.notes.push(note);
        }
    }
    detect_format(&project.root, path_dirs, &mut state);
    detect_semantic(&project.root, &cfg, path_dirs, &mut state);
    detect_ctest(&project.root, &cfg, path_dirs, &mut state);
    Toolchain::new(state.tools)
        .with_missing(state.missing)
        .with_notes(state.notes)
}

#[derive(Default)]
struct DetectState {
    tools: Vec<Tool>,
    missing: Vec<MissingTool>,
    notes: Vec<ToolNote>,
}

fn detect_format(root: &Path, path_dirs: &[PathBuf], state: &mut DetectState) {
    if !has_clang_format_config(root) {
        return;
    }
    match find_on_path(path_dirs, CLANG_FORMAT) {
        Some(program) => state.tools.push(Tool {
            name: CLANG_FORMAT.into(),
            kind: CheckKind::Format,
            command: CommandSpec::new(
                program.to_string_lossy(),
                vec![
                    Arg::Literal("-i".into()),
                    Arg::Literal("--style=file".into()),
                    Arg::Literal("--fallback-style=none".into()),
                    Arg::Targets,
                ],
                root,
                FORMAT_TIMEOUT,
            ),
        }),
        None => state.missing.push(MissingTool::new(
            CLANG_FORMAT,
            CheckKind::Format,
            "install clang-format (LLVM) and ensure it is on PATH",
        )),
    }
}

fn has_clang_format_config(root: &Path) -> bool {
    root.join(".clang-format").is_file() || root.join("_clang-format").is_file()
}

fn detect_semantic(root: &Path, cfg: &CppConfig, path_dirs: &[PathBuf], state: &mut DetectState) {
    let want_tidy = root.join(".clang-tidy").is_file() || cfg.lint == Some(CppLintTool::ClangTidy);
    let want_clang = cfg.typecheck == Some(CppTypecheckTool::Clang);
    if !want_tidy && !want_clang {
        return;
    }
    let db_result = resolve_valid_database(root, cfg);
    if want_tidy {
        add_clang_tidy(root, &db_result, path_dirs, state);
    }
    if want_clang {
        add_clang_typecheck(root, &db_result, path_dirs, state);
    }
}

pub(crate) enum ValidatedDb {
    Ready(Box<(DatabaseLocation, CompilationDatabase)>),
    Unavailable(String),
}

pub(crate) fn resolve_valid_database(root: &Path, cfg: &CppConfig) -> ValidatedDb {
    match locate_database(root, cfg) {
        DatabaseDiscovery::Found(loc) => match CompilationDatabase::load(&loc) {
            Ok(db) => ValidatedDb::Ready(Box::new((loc, db))),
            Err(err) => ValidatedDb::Unavailable(format!("compile_commands.json is invalid: {err}")),
        },
        DatabaseDiscovery::MissingExplicit(path) => {
            let shown = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            ValidatedDb::Unavailable(format!(
                "compile_commands.json not found at {shown} (set by [cpp].build_dir)"
            ))
        }
        DatabaseDiscovery::MissingDefault => ValidatedDb::Unavailable(
            "compile_commands.json is required (export with CMAKE_EXPORT_COMPILE_COMMANDS=ON or set [cpp].build_dir)".into(),
        ),
        DatabaseDiscovery::Ambiguous(_) => ValidatedDb::Unavailable(
            "multiple compile_commands.json files found; set [cpp].build_dir in .hookah.toml"
                .into(),
        ),
    }
}

fn add_clang_tidy(root: &Path, db: &ValidatedDb, path_dirs: &[PathBuf], state: &mut DetectState) {
    let ValidatedDb::Ready(ready) = db else {
        if let ValidatedDb::Unavailable(reason) = db {
            state.notes.push(ToolNote::skipped_tool(
                CheckKind::Lint,
                CLANG_TIDY,
                format!("clang-tidy skipped: {reason}"),
            ));
        }
        return;
    };
    let loc = &ready.0;
    match find_on_path(path_dirs, CLANG_TIDY) {
        Some(program) => state.tools.push(Tool {
            name: CLANG_TIDY.into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(
                program.to_string_lossy(),
                vec![
                    Arg::Literal("-p".into()),
                    Arg::Literal(loc.build_dir.to_string_lossy().into_owned()),
                    Arg::Targets,
                ],
                root,
                LINT_TIMEOUT,
            ),
        }),
        None => state.missing.push(MissingTool::new(
            CLANG_TIDY,
            CheckKind::Lint,
            "install clang-tidy (LLVM) and ensure it is on PATH",
        )),
    }
}

fn add_clang_typecheck(
    root: &Path,
    db: &ValidatedDb,
    path_dirs: &[PathBuf],
    state: &mut DetectState,
) {
    let ValidatedDb::Ready(ready) = db else {
        if let ValidatedDb::Unavailable(reason) = db {
            state.notes.push(ToolNote::skipped_tool(
                CheckKind::Typecheck,
                CLANG,
                format!("clang syntax check skipped: {reason}"),
            ));
        }
        return;
    };
    let compdb = &ready.1;
    match detect_clang_driver_for_db(compdb, path_dirs) {
        ClangDriverProbe::Ready(program) => state.tools.push(Tool {
            name: CLANG.into(),
            kind: CheckKind::Typecheck,
            command: CommandSpec::new(
                program.to_string_lossy(),
                vec![Arg::Literal("-fsyntax-only".into()), Arg::Targets],
                root,
                TYPECHECK_TIMEOUT,
            ),
        }),
        ClangDriverProbe::Missing => state.missing.push(MissingTool::new(
            CLANG,
            CheckKind::Typecheck,
            "install clang (LLVM) and ensure clang or clang++ is on PATH",
        )),
        ClangDriverProbe::NonClangDb => state.notes.push(ToolNote::skipped_tool(
            CheckKind::Typecheck,
            CLANG,
            "clang syntax check skipped: compile_commands.json contains no Clang driver entries",
        )),
    }
}

enum ClangDriverProbe {
    Ready(PathBuf),
    Missing,
    NonClangDb,
}

fn detect_clang_driver_for_db(db: &CompilationDatabase, path_dirs: &[PathBuf]) -> ClangDriverProbe {
    let entries = db.unique_entries();
    if entries.is_empty() {
        return find_on_path(path_dirs, "clang++")
            .or_else(|| find_on_path(path_dirs, "clang"))
            .map_or(ClangDriverProbe::Missing, ClangDriverProbe::Ready);
    }
    let mut saw_clang = false;
    for entry in entries {
        let Some(prog) = entry.arguments.first() else {
            continue;
        };
        if !is_clang_driver(prog) {
            continue;
        }
        saw_clang = true;
        if let Some(resolved) = resolve_clang_driver(prog, &entry.directory, path_dirs) {
            return ClangDriverProbe::Ready(resolved);
        }
    }
    if saw_clang {
        ClangDriverProbe::Missing
    } else {
        ClangDriverProbe::NonClangDb
    }
}

fn detect_ctest(root: &Path, cfg: &CppConfig, path_dirs: &[PathBuf], state: &mut DetectState) {
    if cfg.tests != Some(CppTestRunner::Ctest) {
        return;
    }
    if let Some(note) = invalid_ctest_note(cfg) {
        state.notes.push(note);
    }
    if cfg.test.is_empty() {
        return;
    }
    let cmake = find_on_path(path_dirs, CMAKE);
    let ctest = find_on_path(path_dirs, CTEST);
    if cmake.is_none() {
        state.missing.push(MissingTool::new(
            CMAKE,
            CheckKind::Test,
            "install CMake and ensure cmake is on PATH",
        ));
    }
    match ctest {
        None => state.missing.push(MissingTool::new(
            CTEST,
            CheckKind::Test,
            "install CMake/CTest and ensure ctest is on PATH",
        )),
        Some(ctest_program) if cmake.is_some() => state.tools.push(Tool {
            name: CTEST.into(),
            kind: CheckKind::Test,
            command: CommandSpec::new(ctest_program.to_string_lossy(), vec![], root, TEST_TIMEOUT),
        }),
        Some(_) => {}
    }
}

fn invalid_ctest_note(cfg: &CppConfig) -> Option<ToolNote> {
    let global_invalid = cfg.invalid_tests.iter().find(|inv| inv.applies_to_all)?;
    Some(
        ToolNote::skipped_tool(
            CheckKind::Test,
            CTEST,
            format!("ctest skipped: {}", global_invalid.reason),
        )
        .always_in_phase(),
    )
}

pub(crate) fn path_dirs_from_host(host: &Host) -> Vec<PathBuf> {
    (host.var)("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default()
}

pub(crate) fn find_on_path(path_dirs: &[PathBuf], exe: &str) -> Option<PathBuf> {
    let names = exe_names(exe, cfg!(windows));
    path_dirs
        .iter()
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| is_executable(path))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hookah_domain::project::Ecosystem;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-cpp-detect-{label}-{}-{}",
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
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn empty_host() -> Host {
        Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        }
    }

    #[test]
    fn ctest_is_not_offered_without_a_cmake_executable() {
        let dir = Dir::new("ctest-without-cmake");
        dir.bin("ctest");
        let mut state = DetectState::default();
        let config = CppConfig {
            tests: Some(CppTestRunner::Ctest),
            test: vec![crate::config::cpp::CppTestMapping::default()],
            ..CppConfig::default()
        };

        detect_ctest(&dir.0, &config, &[dir.0.join("bin")], &mut state);

        assert!(state.tools.is_empty());
        assert_eq!(
            state
                .missing
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["cmake"]
        );
    }

    fn host_with_user_config(user_path: &Path) -> Host {
        let user = user_path.to_string_lossy().into_owned();
        Host {
            var: Box::new(move |key| (key == env::CONFIG_VAR).then(|| user.clone())),
            windows: cfg!(windows),
        }
    }

    #[test]
    fn unconfigured_project_detects_no_tools_even_when_all_binaries_exist() {
        let dir = Dir::new("no-surprises");
        dir.bin("clang-format");
        dir.bin("clang-tidy");
        dir.bin("clang");
        dir.bin("clang++");
        dir.bin("cmake");
        dir.bin("ctest");
        dir.write("build/compile_commands.json", "[]");

        let chain = detect_with_host_and_path(&dir.project(), &empty_host(), &[dir.0.join("bin")]);

        assert!(chain.tools().is_empty());
        assert!(chain.missing().is_empty());
        assert!(chain.notes().is_empty());
    }

    #[test]
    fn clang_tidy_without_compile_commands_emits_skipped_note() {
        let dir = Dir::new("tidy-note");
        dir.write(".clang-tidy", "Checks: '*'\n");
        dir.bin("clang-tidy");

        let chain = detect_with_host_and_path(&dir.project(), &empty_host(), &[dir.0.join("bin")]);

        assert!(chain.tools().is_empty());
        assert!(chain.missing().is_empty());
        assert_eq!(chain.notes().len(), 1);
        assert_eq!(chain.notes()[0].kind, CheckKind::Lint);
        assert_eq!(chain.notes()[0].skipped_tool.as_deref(), Some("clang-tidy"));
        assert!(chain.notes()[0].text.contains("compile_commands.json"));
    }

    #[test]
    fn configured_tools_are_detected_or_reported_missing_accurately() {
        let dir = Dir::new("configured");
        dir.write("_clang-format", "BasedOnStyle: LLVM\n");
        dir.write(".clang-tidy", "Checks: 'modernize-*'\n");
        dir.write("build/compile_commands.json", "[]");
        dir.write(
            ".hookah.toml",
            r#"
[cpp]
typecheck = "clang"
tests = "ctest"
[[cpp.test]]
sources = ["src/a.cpp"]
target = "a_test"
names = ["A.Works"]
"#,
        );
        dir.bin("clang-format");
        dir.bin("clang-tidy");
        dir.bin("clang");
        dir.bin("cmake");

        let chain = detect_with_host_and_path(&dir.project(), &empty_host(), &[dir.0.join("bin")]);

        let tool_names: Vec<&str> = chain.tools().iter().map(|t| t.name.as_str()).collect();
        let missing_names: Vec<&str> = chain.missing().iter().map(|m| m.name.as_str()).collect();
        assert_eq!(tool_names, vec!["clang-format", "clang-tidy", "clang"]);
        assert_eq!(missing_names, vec!["ctest"]);
    }

    #[test]
    fn typecheck_resolves_missing_abs_path_driver_from_path() {
        let dir = Dir::new("clang-driver");
        dir.write(
            "build/compile_commands.json",
            r#"[{"directory":"/b","file":"/b/a.cpp","arguments":["/obsolete/bin/clang++","/b/a.cpp"]}]"#,
        );
        dir.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
        dir.bin("clang++");
        dir.bin("clang");

        let resolved =
            detect_with_host_and_path(&dir.project(), &empty_host(), &[dir.0.join("bin")]);

        assert_eq!(
            Path::new(&resolved.tools()[0].command.program).file_stem(),
            Some(OsStr::new("clang++"))
        );
    }

    #[test]
    fn typecheck_resolves_versioned_driver_from_path() {
        let dir_ver = Dir::new("clang-versioned");
        dir_ver.write(
            "build/compile_commands.json",
            r#"[{"directory":"/b","file":"/b/a.c","arguments":["/obsolete/bin/clang-18","/b/a.c"]}]"#,
        );
        dir_ver.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
        dir_ver.bin("clang-18");

        let versioned =
            detect_with_host_and_path(&dir_ver.project(), &empty_host(), &[dir_ver.0.join("bin")]);

        assert_eq!(
            Path::new(&versioned.tools()[0].command.program).file_stem(),
            Some(OsStr::new("clang-18"))
        );
    }

    #[test]
    fn typecheck_requires_cxx_driver_for_cpp_translation_unit() {
        let dir_only_c = Dir::new("clang-cxx-needs-cxx");
        dir_only_c.write(
            "build/compile_commands.json",
            r#"[{"directory":"/b","file":"/b/a.cpp","arguments":["/obsolete/bin/clang++","/b/a.cpp"]}]"#,
        );
        dir_only_c.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
        dir_only_c.bin("clang");

        let missing_cxx = detect_with_host_and_path(
            &dir_only_c.project(),
            &empty_host(),
            &[dir_only_c.0.join("bin")],
        );

        assert!(missing_cxx.tools().is_empty());
        assert_eq!(missing_cxx.missing().len(), 1);
        assert_eq!(missing_cxx.missing()[0].name, "clang");
    }

    #[test]
    fn detect_honors_local_and_user_overrides_and_surfaces_invalid_tool_warning() {
        let dir = Dir::new("layered");
        let a = dir.write("src/a.cpp", "int main() { return 0; }\n");
        dir.write(
            "out/debug/compile_commands.json",
            &serde_json::json!([{
                "directory": dir.0.join("out/debug").to_string_lossy(),
                "file": a.to_string_lossy(),
                "arguments": ["clang++", a.to_string_lossy()]
            }])
            .to_string(),
        );
        dir.write(".hookah.toml", "[cpp]\nlint = \"cppcheck\"\n");
        dir.write(".hookah.local.toml", "[cpp]\nbuild_dir = \"out/debug\"\n");
        let user = dir.write(
            "user.toml",
            &format!(
                "[[project]]\npath = {:?}\n[project.cpp]\ntypecheck = \"clang\"\n",
                dir.0.display().to_string()
            ),
        );
        dir.bin("clang++");

        let chain = detect_with_host_and_path(
            &dir.project(),
            &host_with_user_config(&user),
            &[dir.0.join("bin")],
        );

        assert_eq!(chain.tools().len(), 1);
        assert_eq!(chain.tools()[0].name, "clang");
        assert!(
            chain
                .notes()
                .iter()
                .any(|note| note.text.contains("cpp.lint") && note.text.contains("cppcheck"))
        );
    }

    #[test]
    fn invalid_tool_warning_surfaces_even_when_no_tools_activate() {
        let dir = Dir::new("warn-only");
        dir.write(".hookah.toml", "[cpp]\nlint = \"cppcheck\"\n");

        let chain = detect_with_host_and_path(&dir.project(), &empty_host(), &[]);

        assert!(chain.tools().is_empty());
        assert_eq!(chain.notes().len(), 1);
        assert!(chain.notes()[0].text.contains("cpp.lint"));
        assert!(chain.notes()[0].skipped_tool.is_none());
    }

    #[test]
    fn invalid_explicit_and_ambiguous_databases_emit_skipped_semantic_notes() {
        let invalid_dir = Dir::new("invalid-db");
        invalid_dir.write("build/compile_commands.json", "not json");
        invalid_dir.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
        let explicit_dir = Dir::new("explicit-db");
        explicit_dir.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"out\"\nlint = \"clang-tidy\"\n",
        );
        let ambig_dir = Dir::new("ambig-db");
        ambig_dir.write("compile_commands.json", "[]");
        ambig_dir.write("build/compile_commands.json", "[]");
        ambig_dir.write(".clang-tidy", "Checks: '*'\n");

        let invalid = detect_with_host_and_path(&invalid_dir.project(), &empty_host(), &[]);
        let explicit = detect_with_host_and_path(&explicit_dir.project(), &empty_host(), &[]);
        let ambig = detect_with_host_and_path(&ambig_dir.project(), &empty_host(), &[]);

        assert!(invalid.notes()[0].text.contains("is invalid"));
        assert_eq!(invalid.notes()[0].skipped_tool.as_deref(), Some("clang"));
        assert!(
            explicit.notes()[0]
                .text
                .contains("out/compile_commands.json")
        );
        assert_eq!(
            explicit.notes()[0].skipped_tool.as_deref(),
            Some("clang-tidy")
        );
        assert!(
            ambig.notes()[0]
                .text
                .contains("multiple compile_commands.json")
        );
    }

    #[test]
    fn ctest_is_detected_when_both_cmake_and_ctest_exist_and_skipped_without_mappings() {
        let ready = Dir::new("ctest-ready");
        ready.write(
            ".hookah.toml",
            "[cpp]\ntests = \"ctest\"\n[[cpp.test]]\nsources = [\"src/a.cpp\"]\ntarget = \"a\"\nnames = [\"A\"]\n",
        );
        ready.bin("cmake");
        ready.bin("ctest");
        let empty = Dir::new("ctest-empty");
        empty.write(".hookah.toml", "[cpp]\ntests = \"ctest\"\n");
        empty.bin("cmake");
        empty.bin("ctest");

        let ready_chain =
            detect_with_host_and_path(&ready.project(), &empty_host(), &[ready.0.join("bin")]);
        let empty_chain =
            detect_with_host_and_path(&empty.project(), &empty_host(), &[empty.0.join("bin")]);

        assert_eq!(ready_chain.tools().len(), 1);
        assert_eq!(ready_chain.tools()[0].name, "ctest");
        assert!(empty_chain.tools().is_empty());
        assert!(empty_chain.missing().is_empty());
    }
}
