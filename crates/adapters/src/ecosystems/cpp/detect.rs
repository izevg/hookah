//! C/C++ toolchain detection for `clang-format`, `clang-tidy`, opt-in `clang -fsyntax-only`, and
//! `ctest`. Never activates a tool unless the project configures it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hookah_domain::project::Project;
use hookah_domain::toolchain::{
    Arg, CheckKind, CommandSpec, MissingTool, Tool, ToolNote, Toolchain,
};

use crate::config::cpp::{CppConfig, CppLintTool, CppTestRunner, CppTypecheckTool, load_project};
use crate::ecosystems::python::detect::env::{exe_names, is_executable};

use super::compilation::database::{
    CompilationDatabase, DatabaseDiscovery, DatabaseLocation, locate_database,
};

pub(crate) const CLANG_FORMAT: &str = "clang-format";
pub(crate) const CLANG_TIDY: &str = "clang-tidy";
pub(crate) const CLANG: &str = "clang";
pub(crate) const CTEST: &str = "ctest";
pub(crate) const CMAKE: &str = "cmake";

const FORMAT_TIMEOUT: Duration = Duration::from_secs(30);
const LINT_TIMEOUT: Duration = Duration::from_secs(60);
const TYPECHECK_TIMEOUT: Duration = Duration::from_secs(60);
const TEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Detects configured C/C++ tools for `project` using the process `PATH`.
pub(crate) fn detect(project: &Project) -> Toolchain {
    detect_with_path(project, &process_path_dirs())
}

/// Detects configured C/C++ tools for `project` using an explicit `path_dirs` list.
pub(crate) fn detect_with_path(project: &Project, path_dirs: &[PathBuf]) -> Toolchain {
    let (cfg, _) = load_project(&project.root);
    let mut state = DetectState::default();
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

enum ValidatedDb {
    Ready(DatabaseLocation, CompilationDatabase),
    Unavailable(String),
}

fn resolve_valid_database(root: &Path, cfg: &CppConfig) -> ValidatedDb {
    match locate_database(root, cfg) {
        DatabaseDiscovery::Found(loc) => match CompilationDatabase::load(&loc) {
            Ok(db) => ValidatedDb::Ready(loc, db),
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
    let ValidatedDb::Ready(loc, _) = db else {
        if let ValidatedDb::Unavailable(reason) = db {
            state.notes.push(ToolNote::new(
                CheckKind::Lint,
                format!("clang-tidy skipped: {reason}"),
            ));
        }
        return;
    };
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
    let ValidatedDb::Ready(_, compdb) = db else {
        if let ValidatedDb::Unavailable(reason) = db {
            state.notes.push(ToolNote::new(
                CheckKind::Typecheck,
                format!("clang syntax check skipped: {reason}"),
            ));
        }
        return;
    };
    let preferred = preferred_clang_driver(compdb);
    let fallback = if preferred == "clang++" {
        "clang"
    } else {
        "clang++"
    };
    let found = find_on_path(path_dirs, preferred).or_else(|| find_on_path(path_dirs, fallback));
    match found {
        Some(program) => state.tools.push(Tool {
            name: CLANG.into(),
            kind: CheckKind::Typecheck,
            command: CommandSpec::new(
                program.to_string_lossy(),
                vec![Arg::Literal("-fsyntax-only".into()), Arg::Targets],
                root,
                TYPECHECK_TIMEOUT,
            ),
        }),
        None => state.missing.push(MissingTool::new(
            CLANG,
            CheckKind::Typecheck,
            "install clang (LLVM) and ensure clang or clang++ is on PATH",
        )),
    }
}

fn preferred_clang_driver(db: &CompilationDatabase) -> &'static str {
    let has_cxx = db.unique_entries().iter().any(|entry| {
        entry
            .arguments
            .first()
            .is_some_and(|prog| prog.to_ascii_lowercase().contains("clang++"))
    });
    if has_cxx { "clang++" } else { "clang" }
}

fn detect_ctest(root: &Path, cfg: &CppConfig, path_dirs: &[PathBuf], state: &mut DetectState) {
    if cfg.tests != Some(CppTestRunner::Ctest) || cfg.test.is_empty() {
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

fn process_path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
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

        fn bin(&self, name: &str) {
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
            #[cfg(not(unix))]
            drop(path);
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
    fn unconfigured_project_detects_no_tools_even_when_all_binaries_exist() {
        let dir = Dir::new("no-surprises");
        dir.bin("clang-format");
        dir.bin("clang-tidy");
        dir.bin("clang");
        dir.bin("clang++");
        dir.bin("cmake");
        dir.bin("ctest");
        dir.write("build/compile_commands.json", "[]");

        let chain = detect_with_path(&dir.project(), &[dir.0.join("bin")]);

        assert!(chain.tools().is_empty());
        assert!(chain.missing().is_empty());
        assert!(chain.notes().is_empty());
    }

    #[test]
    fn clang_tidy_without_compile_commands_emits_note_instead_of_tool_or_error() {
        let dir = Dir::new("tidy-note");
        dir.write(".clang-tidy", "Checks: '*'\n");
        dir.bin("clang-tidy");

        let chain = detect_with_path(&dir.project(), &[dir.0.join("bin")]);

        assert!(chain.tools().is_empty());
        assert!(chain.missing().is_empty());
        assert_eq!(chain.notes().len(), 1);
        assert_eq!(chain.notes()[0].kind, CheckKind::Lint);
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

        let chain = detect_with_path(&dir.project(), &[dir.0.join("bin")]);

        let tool_names: Vec<&str> = chain.tools().iter().map(|t| t.name.as_str()).collect();
        let missing_names: Vec<&str> = chain.missing().iter().map(|m| m.name.as_str()).collect();
        assert_eq!(tool_names, vec!["clang-format", "clang-tidy", "clang"]);
        assert_eq!(missing_names, vec!["ctest"]);
    }

    #[test]
    fn missing_format_tidy_typecheck_and_cmake_binaries_report_missing_tools() {
        let dir = Dir::new("missing-bins");
        dir.write(".clang-format", "BasedOnStyle: LLVM\n");
        dir.write("build/compile_commands.json", "[]");
        dir.write(
            ".hookah.toml",
            r#"
[cpp]
lint = "clang-tidy"
typecheck = "clang"
tests = "ctest"
[[cpp.test]]
sources = ["src/a.cpp"]
target = "a_test"
names = ["A.Works"]
"#,
        );
        dir.bin("ctest");

        let chain = detect_with_path(&dir.project(), &[dir.0.join("bin")]);

        let missing: Vec<&str> = chain.missing().iter().map(|m| m.name.as_str()).collect();
        assert!(chain.tools().is_empty());
        assert_eq!(
            missing,
            vec!["clang-format", "clang-tidy", "clang", "cmake"]
        );
    }

    #[test]
    fn typecheck_prefers_clangxx_for_cxx_db_and_falls_back_to_available_driver() {
        let dir = Dir::new("clang-driver");
        dir.write(
            "build/compile_commands.json",
            r#"[{"directory":"/b","file":"/b/a.cpp","arguments":["/usr/bin/clang++","/b/a.cpp"]}]"#,
        );
        dir.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
        dir.bin("clang++");
        dir.bin("clang");

        let both = detect_with_path(&dir.project(), &[dir.0.join("bin")]);

        let dir_fb = Dir::new("clang-fallback");
        dir_fb.write(
            "build/compile_commands.json",
            r#"[{"directory":"/b","file":"/b/a.cpp","arguments":["/usr/bin/clang++","/b/a.cpp"]}]"#,
        );
        dir_fb.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
        dir_fb.bin("clang");

        let fallback = detect_with_path(&dir_fb.project(), &[dir_fb.0.join("bin")]);

        assert!(both.tools()[0].command.program.ends_with("clang++"));
        assert!(fallback.tools()[0].command.program.ends_with("clang"));
        assert!(!fallback.tools()[0].command.program.ends_with("clang++"));
    }

    #[test]
    fn invalid_explicit_and_ambiguous_databases_emit_semantic_notes() {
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

        let invalid = detect_with_path(&invalid_dir.project(), &[]);
        let explicit = detect_with_path(&explicit_dir.project(), &[]);
        let ambig = detect_with_path(&ambig_dir.project(), &[]);

        assert!(invalid.notes()[0].text.contains("is invalid"));
        assert_eq!(invalid.notes()[0].kind, CheckKind::Typecheck);
        assert!(
            explicit.notes()[0]
                .text
                .contains("out/compile_commands.json")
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

        let ready_chain = detect_with_path(&ready.project(), &[ready.0.join("bin")]);
        let empty_chain = detect_with_path(&empty.project(), &[empty.0.join("bin")]);

        assert_eq!(ready_chain.tools().len(), 1);
        assert_eq!(ready_chain.tools()[0].name, "ctest");
        assert!(empty_chain.tools().is_empty());
        assert!(empty_chain.missing().is_empty());
    }

    #[test]
    fn detect_delegates_to_process_path_dirs() {
        let dir = Dir::new("detect-env");
        dir.write(".clang-tidy", "Checks: '*'\n");

        let chain = detect(&dir.project());
        let dirs = process_path_dirs();

        assert_eq!(chain.notes().len(), 1);
        assert!(!dirs.is_empty());
        assert!(dirs.iter().any(|p| !p.as_os_str().is_empty()));
    }
}
