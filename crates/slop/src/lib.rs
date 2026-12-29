//! Native source analysis for the sloppiness port.

mod analyze;
mod clones;
mod comments;
mod escapes;
mod lexer;
mod structure;

use std::fs;
use std::path::{Component, Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::{SlopAnalyzer, SlopTarget};
use hookah_domain::project::Project;
use hookah_domain::slop::{AnalysisState, FileSlop, ProjectSlop, SlopConfig, SlopMode};

use lexer::Language;

/// Source analyzer that reads files directly and runs no external tools.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeSlopAnalyzer;

impl SlopAnalyzer for NativeSlopAnalyzer {
    fn resolve_target(&self, root: &Path, path: &Path) -> Result<SlopTarget, PortError> {
        let absolute = root.join(path);
        let resolved =
            dunce::canonicalize(&absolute).map_err(|error| io_error(&absolute, &error))?;
        let relative = resolved.strip_prefix(root).map_err(|_| {
            PortError::new(format!(
                "Path is outside the audit root: {}",
                absolute.display()
            ))
        })?;
        let metadata = fs::metadata(&resolved).map_err(|error| io_error(&resolved, &error))?;
        if metadata.is_dir() {
            return Ok(SlopTarget::Directory(relative.into()));
        }
        if metadata.is_file() {
            let test = relative
                .extension()
                .and_then(|ext| ext.to_str())
                .and_then(Language::from_extension)
                .is_some_and(|language| is_test(relative, language));
            return Ok(SlopTarget::File {
                path: relative.into(),
                is_test: test,
            });
        }
        Err(PortError::new(format!(
            "Path is neither a file nor a directory: {}",
            absolute.display()
        )))
    }

    fn analyze_file(
        &self,
        project: &Project,
        file: &Path,
        is_test: bool,
        config: &SlopConfig,
    ) -> Result<FileSlop, PortError> {
        let path = if file.is_absolute() {
            file.strip_prefix(&project.root).map_err(|_| {
                PortError::new(format!("File is outside the project: {}", file.display()))
            })?
        } else {
            file
        };
        if path
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
        {
            return Err(PortError::new(format!(
                "File is outside the project: {}",
                file.display()
            )));
        }
        let Some(language) = source_language(path, config) else {
            return Ok(FileSlop {
                path: path.into(),
                is_test,
                state: AnalysisState::Unsupported,
                ..FileSlop::default()
            });
        };
        if config.mode == SlopMode::Off
            || path.ancestors().skip(1).any(|ancestor| {
                ancestor
                    .file_name()
                    .is_some_and(|name| !walkable(&name.to_string_lossy()))
            })
        {
            return Ok(FileSlop {
                path: path.into(),
                is_test,
                ..FileSlop::default()
            });
        }
        let absolute = project.root.join(path);
        let metadata =
            fs::symlink_metadata(&absolute).map_err(|error| io_error(&absolute, &error))?;
        if !metadata.is_file() {
            return Ok(FileSlop {
                path: path.into(),
                is_test,
                ..FileSlop::default()
            });
        }
        let source = read(&absolute)?;
        Ok(analyze::file(path, is_test, language, &source, config))
    }

    fn analyze_project(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<ProjectSlop, PortError> {
        self.analyze_project_with_roles(project, config, &|_| false)
    }

    fn analyze_project_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<ProjectSlop, PortError> {
        if config.mode == SlopMode::Off {
            return Ok(ProjectSlop::default());
        }
        let entries = discover(&project.root, config, is_test_override)?;
        analyze::project(entries, config, |path| read(&project.root.join(path)))
    }
}

struct SourceFile {
    path: PathBuf,
    language: Language,
    is_test: bool,
}

fn read(path: &Path) -> Result<String, PortError> {
    fs::read_to_string(path).map_err(|error| io_error(path, &error))
}

fn io_error(path: &Path, error: &std::io::Error) -> PortError {
    PortError::new(format!("Could not read {}: {error}", path.display()))
}

fn discover(
    root: &Path,
    config: &SlopConfig,
    is_test_override: &dyn Fn(&Path) -> bool,
) -> Result<Vec<SourceFile>, PortError> {
    let mut dirs = vec![PathBuf::new()];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        let absolute = root.join(&dir);
        for entry in fs::read_dir(&absolute).map_err(|error| io_error(&absolute, &error))? {
            let entry = entry.map_err(|error| io_error(&absolute, &error))?;
            let name = entry.file_name();
            if !walkable(&name.to_string_lossy()) {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|error| io_error(&entry.path(), &error))?;
            let path = dir.join(name);
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file()
                && let Some(language) = source_language(&path, config)
            {
                files.push(SourceFile {
                    is_test: is_test(&path, language) || is_test_override(&path),
                    language,
                    path,
                });
            }
        }
    }
    Ok(files)
}

fn walkable(name: &str) -> bool {
    !name.starts_with('.')
        && !name.starts_with("cmake-build-")
        && !matches!(
            name,
            "node_modules"
                | "target"
                | "dist"
                | "build"
                | "out"
                | "coverage"
                | "venv"
                | "__pycache__"
                | "vendor"
                | "CMakeFiles"
                | "_deps"
        )
}

fn source_language(path: &Path, config: &SlopConfig) -> Option<Language> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with('.')
        || name.contains(".generated.")
        || name.contains(".min.")
        || name.ends_with(".d.ts")
        || name.ends_with(".d.mts")
        || name.ends_with(".d.cts")
    {
        return None;
    }
    let language = Language::from_extension(path.extension()?.to_str()?)?;
    (language != Language::Ui || config.rules.ui_a11y).then_some(language)
}

fn is_test(path: &Path, language: Language) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let dirs = path.parent().unwrap_or_else(|| Path::new(""));
    if dirs
        .iter()
        .any(|part| part == "tests" || part == "__tests__")
    {
        return true;
    }
    match language {
        Language::Cpp => is_cpp_test(name, stem, dirs),
        Language::Node => stem.ends_with(".test") || stem.ends_with(".spec"),
        Language::Python => name.starts_with("test_") || stem.ends_with("_test"),
        Language::Rust => stem.ends_with("_test"),
        Language::Java => {
            stem.ends_with("Test")
                || stem.ends_with("IT")
                || dirs
                    .ancestors()
                    .any(|dir| dir.ends_with(Path::new("src/test")))
        }
        Language::Php => {
            name == "Pest.php"
                || name.ends_with("Test.php")
                || dirs.iter().any(|part| part == "test")
        }
        Language::Ui => false,
    }
}

fn is_cpp_test(name: &str, stem: &str, dirs: &Path) -> bool {
    stem.ends_with("_test")
        || stem.ends_with("_tests")
        || name.starts_with("test_")
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
        || dirs.iter().any(|part| part == "test")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use hookah_domain::project::Ecosystem;
    use hookah_domain::slop::{SlopRules, SlopThresholds};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("hookah-slop-{name}-{unique}"));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolves_targets_and_reports_unreadable_paths() {
        let fixture = Fixture::new("targets");
        let root = dunce::canonicalize(fixture.path()).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        let path = Path::new("src/check.test.ts");
        fs::write(
            root.join(path),
            "function check(value: any) { return value; }",
        )
        .unwrap();

        assert_eq!(
            NativeSlopAnalyzer
                .resolve_target(&root, Path::new("src"))
                .unwrap(),
            SlopTarget::Directory("src".into())
        );
        assert_eq!(
            NativeSlopAnalyzer
                .resolve_target(&root, &root.join(path))
                .unwrap(),
            SlopTarget::File {
                path: path.into(),
                is_test: true,
            }
        );
        let missing = NativeSlopAnalyzer
            .resolve_target(&root, Path::new("missing.ts"))
            .unwrap_err();
        assert!(missing.to_string().contains("Could not read"));
        assert!(missing.to_string().contains("missing.ts"));
    }

    #[test]
    fn skipped_files_keep_the_requested_identity_and_status() {
        let fixture = Fixture::new("skipped");
        fs::create_dir(fixture.path().join("folder.rs")).unwrap();
        let project = Project {
            root: fixture.path().into(),
            ecosystem: Ecosystem::Rust,
            manifests: Vec::new(),
        };
        let enabled = SlopConfig::default();
        let disabled = SlopConfig {
            mode: SlopMode::Off,
            ..SlopConfig::default()
        };

        for (name, config, state) in [
            ("readme.txt", &enabled, AnalysisState::Unsupported),
            ("missing.rs", &disabled, AnalysisState::NotApplicable),
            (
                "src/target/missing.rs",
                &enabled,
                AnalysisState::NotApplicable,
            ),
            ("folder.rs", &enabled, AnalysisState::NotApplicable),
        ] {
            let path = Path::new(name);
            let report = NativeSlopAnalyzer
                .analyze_file(&project, path, true, config)
                .unwrap();
            assert_eq!(
                report,
                FileSlop {
                    path: path.into(),
                    is_test: true,
                    state,
                    ..FileSlop::default()
                }
            );
        }
        assert_eq!(
            NativeSlopAnalyzer
                .analyze_project(&project, &disabled)
                .unwrap(),
            ProjectSlop::default()
        );
    }

    #[test]
    fn classifies_source_names_before_analysis() {
        let mut config = SlopConfig::default();
        for name in [
            ".hidden.rs",
            "api.generated.py",
            "bundle.min.js",
            "types.d.ts",
            "types.d.mts",
            "types.d.cts",
            "README.md",
            "style.css",
        ] {
            assert_eq!(source_language(Path::new(name), &config), None, "{name}");
        }
        assert_eq!(
            source_language(Path::new("lib.rs"), &config),
            Some(Language::Rust)
        );
        for name in ["Invoice.php", "invoice.phtml"] {
            assert_eq!(
                source_language(Path::new(name), &config),
                Some(Language::Php),
                "{name}"
            );
        }
        config.rules.ui_a11y = true;
        assert_eq!(
            source_language(Path::new("style.css"), &config),
            Some(Language::Ui)
        );
    }

    #[test]
    fn ecosystem_test_names_are_recognized_without_a_test_directory() {
        for (language, name) in [
            (Language::Node, "checkout.test.ts"),
            (Language::Node, "checkout.spec.ts"),
            (Language::Python, "test_checkout.py"),
            (Language::Python, "checkout_test.py"),
            (Language::Rust, "checkout_test.rs"),
            (Language::Java, "CheckoutTest.java"),
            (Language::Php, "CheckoutTest.php"),
            (Language::Php, "Pest.php"),
            (Language::Php, "app/test/checkout.phtml"),
            (Language::Java, "CheckoutIT.java"),
            (Language::Java, "app/src/test/java/Checkout.java"),
        ] {
            assert!(is_test(Path::new(name), language), "{name}");
        }
        assert!(!is_test(Path::new("style.css"), Language::Ui));
    }

    #[test]
    fn cpp_test_filenames_and_directories_are_classified_consistently() {
        let recognized = (
            is_test(Path::new("src/foo_test.cpp"), Language::Cpp),
            is_test(Path::new("src/foo_tests.cc"), Language::Cpp),
            is_test(Path::new("src/test_foo.c"), Language::Cpp),
            is_test(Path::new("src/FooTest.cxx"), Language::Cpp),
            is_test(Path::new("src/FooTests.hpp"), Language::Cpp),
            is_test(Path::new("tests/helper.cpp"), Language::Cpp),
            is_test(Path::new("pkg/test/helper.c"), Language::Cpp),
        );
        let production = (
            is_test(Path::new("src/foo.cpp"), Language::Cpp),
            is_test(Path::new("include/foo.hpp"), Language::Cpp),
            is_test(Path::new("src/contest.cpp"), Language::Cpp),
        );

        assert_eq!(recognized, (true, true, true, true, true, true, true));
        assert_eq!(production, (false, false, false));
    }

    #[test]
    fn cpp_file_analysis_measures_sloc_and_comments_without_bogus_functions() {
        let source = concat!(
            "template <typename T>\n",
            "struct Box {\n",
            "    Box() : value{0} {}\n",
            "    ~Box() = default;\n",
            "    auto get() const noexcept -> T { return value; }\n",
            "    T value;\n",
            "};\n",
            "// trailing comment\n",
        );

        let report = analyze::file(
            Path::new("include/box.hpp"),
            false,
            Language::Cpp,
            source,
            &SlopConfig::default(),
        );

        assert_eq!(report.state, AnalysisState::Complete);
        assert_eq!(report.sloc, 7);
        assert_eq!(report.comment_lines, 1);
        assert!(report.functions.is_empty());
        assert!(report.findings.is_empty());
    }

    #[test]
    fn test_directories_apply_across_ecosystems() {
        for (language, file) in [
            (Language::Node, "checkout.ts"),
            (Language::Python, "checkout.py"),
            (Language::Rust, "checkout.rs"),
            (Language::Java, "Checkout.java"),
            (Language::Php, "Checkout.php"),
        ] {
            for dir in ["tests", "__tests__"] {
                assert!(
                    is_test(
                        &Path::new("subproject").join(dir).join("nested").join(file),
                        language
                    ),
                    "{language:?} {dir}"
                );
            }
            assert!(!is_test(
                &Path::new("fixtures/contests").join(file),
                language
            ));
        }
    }

    #[test]
    fn discovers_sources_and_separates_test_clone_sets() {
        let fixture = Fixture::new("discovery");
        let files = [
            ("src/f.ts", "let x = 1;\nlet y = 2;\nlet z = 3;\n"),
            ("src/f.spec.ts", "let x = 1;\nlet y = 2;\nlet z = 3;\n"),
            (
                "__tests__/second.jsx",
                "let a = 4;\nlet b = 5;\nlet c = 6;\n",
            ),
            ("src/generated.generated.ts", ""),
            ("src/types.d.ts", ""),
            ("src/vendor/package.js", ""),
            ("node_modules/pkg/index.js", ""),
            (".hidden/file.py", ""),
            ("target/f.rs", ""),
            ("index.min.js", ""),
            ("pkg/tests/a.py", "def a():\n    return 1\n"),
            ("src/sample_test.rs", "fn a() {}\n"),
            ("app/src/test/java/Suite.java", "class Suite {}\n"),
            (
                "src/app.tsx",
                "export const App = () => <div onClick={click}>click</div>;\n",
            ),
            ("src/style.css", "button { outline: none; }"),
        ];
        for (path, data) in files {
            let path = fixture.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        let project = Project {
            root: fixture.path().into(),
            ecosystem: Ecosystem::Node,
            manifests: Vec::new(),
        };
        let mut config = SlopConfig {
            thresholds: SlopThresholds {
                min_clone_tokens: 15,
                ..Default::default()
            },
            ..Default::default()
        };
        let report = NativeSlopAnalyzer
            .analyze_project(&project, &config)
            .unwrap();
        assert_eq!(report.files.len(), 7);
        assert_eq!(report.files.iter().filter(|f| f.is_test).count(), 5);
        assert!(report.production_clones.is_empty());
        assert_eq!(report.test_clones.len(), 1);
        assert_eq!(report.test_duplicated_lines, 6);
        assert_eq!(report.duplication_state, AnalysisState::Complete);
        config.rules = SlopRules {
            ui_a11y: true,
            ..config.rules
        };
        let report = NativeSlopAnalyzer
            .analyze_project(&project, &config)
            .unwrap();
        assert_eq!(report.files.len(), 8);
        assert_eq!(
            report
                .files
                .iter()
                .flat_map(|f| &f.findings)
                .filter(|f| f
                    .rule
                    .as_deref()
                    .is_some_and(|rule| rule.starts_with("slop/ui-")))
                .count(),
            2
        );
    }

    #[test]
    fn edit_port_accepts_relative_and_absolute_paths_and_rejects_parent_traversal() {
        let fixture = Fixture::new("edit");
        let absolute = fixture.path().join("check.py");
        fs::write(&absolute, "def check(v):\n    return v is not None\n").unwrap();
        let project = Project {
            root: fixture.path().into(),
            ecosystem: Ecosystem::Python,
            manifests: Vec::new(),
        };
        let analyzer: &dyn SlopAnalyzer = &NativeSlopAnalyzer;
        let config = SlopConfig::default();
        let relative = analyzer
            .analyze_file(&project, Path::new("check.py"), true, &config)
            .unwrap();
        assert_eq!(
            relative,
            analyzer
                .analyze_file(&project, &absolute, true, &config)
                .unwrap()
        );
        assert!(relative.is_test);
        assert_eq!(relative.functions[0].name, "check");
        assert!(
            analyzer
                .analyze_file(&project, Path::new("../check.py"), false, &config)
                .is_err()
        );
    }
}
