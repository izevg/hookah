//! Native source analysis for the sloppiness port.

mod analyze;
mod clones;
mod comments;
mod escapes;
pub mod evidence;
mod lexer;
mod structure;

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;
use std::{collections::BTreeMap, fs};

use hookah_application::error::PortError;
use hookah_application::ports::{SlopAnalyzer, SlopTarget};
use hookah_domain::project::Project;
use hookah_domain::session::FileRole;
use hookah_domain::slop::{
    AnalysisState, FileSlop, NativeEvidence, ProjectSlop, SlopConfig, SlopMode,
};

use evidence::{Language, SlopEvidence};

/// Source analyzer that reads files directly and runs no external tools.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeSlopAnalyzer;

/// In-memory input to the same native pipeline used by the filesystem analyzer.
pub struct SourceInput<'a> {
    pub path: &'a Path,
    pub role: FileRole,
    pub language: Language,
    pub text: &'a str,
}

/// Measure a set of peer files without filesystem or process access.
///
/// Paths must be unique relative paths after removing current-directory components.
pub fn analyze_sources(
    sources: &[SourceInput<'_>],
    config: &SlopConfig,
) -> Result<(ProjectSlop, SlopEvidence), PortError> {
    let mut contents = BTreeMap::new();
    let mut entries = Vec::with_capacity(sources.len());
    for source in sources {
        let path = canonical_relative(source.path)?;
        if contents.insert(path.clone(), source.text).is_some() {
            return Err(PortError::new(format!(
                "Duplicate source path: {}",
                path.display()
            )));
        }
        entries.push(SourceFile {
            path,
            language: source.language,
            is_test: source.role == FileRole::Test,
        });
    }
    Ok(analyze::scan(entries, config, |path| {
        contents
            .get(path)
            .copied()
            .ok_or_else(|| PortError::new("Source input unavailable"))
    }))
}

fn canonical_relative(path: &Path) -> Result<PathBuf, PortError> {
    let mut relative = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => relative.push(name),
            Component::CurDir => {}
            _ => {
                return Err(PortError::new(format!(
                    "Expected a relative source path: {}",
                    path.display()
                )));
            }
        }
    }
    if relative.as_os_str().is_empty() {
        return Err(PortError::new("Source path is empty"));
    }
    Ok(relative)
}

impl NativeSlopAnalyzer {
    /// Scan the project and return both the port projection and native evidence.
    pub fn analyze_project_with_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<(ProjectSlop, SlopEvidence), PortError> {
        if config.mode == SlopMode::Off {
            return Ok((ProjectSlop::default(), SlopEvidence::default()));
        }
        let discovery = discover(&project.root, config)?;
        Ok(analyze::scan(discovery.files, config, |path| {
            read(&project.root.join(path))
        }))
    }
}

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
        self.analyze_file_evidence(project, file, is_test, config)
            .map(|(file, _)| file)
    }

    fn analyze_file_evidence(
        &self,
        project: &Project,
        file: &Path,
        is_test: bool,
        config: &SlopConfig,
    ) -> Result<(FileSlop, NativeEvidence), PortError> {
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
            return Ok((
                FileSlop {
                    path: path.into(),
                    is_test,
                    state: AnalysisState::Unsupported,
                    ..FileSlop::default()
                },
                NativeEvidence::new(),
            ));
        };
        if config.mode == SlopMode::Off
            || path.ancestors().skip(1).any(|ancestor| {
                ancestor
                    .file_name()
                    .is_some_and(|name| !walkable(&name.to_string_lossy()))
            })
        {
            return Ok((
                FileSlop {
                    path: path.into(),
                    is_test,
                    ..FileSlop::default()
                },
                NativeEvidence::new(),
            ));
        }
        let absolute = project.root.join(path);
        let metadata =
            fs::symlink_metadata(&absolute).map_err(|error| io_error(&absolute, &error))?;
        if !metadata.is_file() {
            return Ok((
                FileSlop {
                    path: path.into(),
                    is_test,
                    ..FileSlop::default()
                },
                NativeEvidence::new(),
            ));
        }
        let source = read(&absolute)?;
        let (file, evidence) =
            analyze::file_with_evidence(path, is_test, language, &source, config);
        let facts = evidence.project(std::slice::from_ref(&file));
        Ok((file, facts))
    }

    fn analyze_project(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<ProjectSlop, PortError> {
        self.analyze_project_with_evidence(project, config)
            .map(|(report, _)| report)
    }

    fn analyze_project_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        let (report, evidence) = self.analyze_project_with_evidence(project, config)?;
        let facts = evidence.project(&report.files);
        Ok((report, facts))
    }

    fn analyze_baseline_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
        pre_edit_at: Option<SystemTime>,
    ) -> Result<(ProjectSlop, NativeEvidence, bool), PortError> {
        let Some(epoch) = pre_edit_at else {
            return self
                .analyze_project_evidence(project, config)
                .map(|(report, native)| (report, native, false));
        };
        let discovery = discover(&project.root, config)?;
        let paths: Vec<_> = discovery
            .files
            .iter()
            .filter(|file| !file.is_test && file.language != Language::Ui)
            .map(|file| project.root.join(&file.path))
            .chain(discovery.directories)
            .collect();
        let coherent_before = paths.iter().all(|path| observed_at(path, epoch));
        let (report, evidence) = analyze::scan(discovery.files, config, |path| {
            read(&project.root.join(path))
        });
        let coherent = coherent_before && paths.iter().all(|path| observed_at(path, epoch));
        let facts = evidence.project(&report.files);
        Ok((report, facts, coherent))
    }
}

fn observed_at(path: &Path, epoch: SystemTime) -> bool {
    fs::symlink_metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| modified <= epoch)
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

#[derive(Default)]
struct Discovery {
    files: Vec<SourceFile>,
    directories: Vec<PathBuf>,
}

fn discover(root: &Path, config: &SlopConfig) -> Result<Discovery, PortError> {
    let mut dirs = vec![PathBuf::new()];
    let mut discovery = Discovery::default();
    while let Some(dir) = dirs.pop() {
        let absolute = root.join(&dir);
        discovery.directories.push(absolute.clone());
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
                discovery.files.push(SourceFile {
                    is_test: is_test(&path, language),
                    language,
                    path,
                });
            }
        }
    }
    Ok(discovery)
}

fn walkable(name: &str) -> bool {
    !name.starts_with('.')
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
    fn unreadable_test_peer_retains_its_path_role_and_missing_evidence() {
        let fixture = Fixture::new("unreadable-peer");
        let path = Path::new("bad.test.ts");
        fs::write(fixture.path().join(path), [0xff]).unwrap();
        let project = Project {
            root: fixture.path().into(),
            ecosystem: Ecosystem::Node,
            manifests: Vec::new(),
        };

        let (legacy, evidence) = NativeSlopAnalyzer
            .analyze_project_with_evidence(&project, &SlopConfig::default())
            .unwrap();

        assert_eq!(legacy.files[0].path, path);
        assert!(legacy.files[0].is_test);
        assert!(matches!(
            legacy.files[0].state,
            AnalysisState::Incomplete(_)
        ));
        assert!(evidence.files[path].structure_incomplete);
        assert_eq!(evidence.clone_buckets[0].role, FileRole::Test);
        assert_eq!(
            evidence.clone_buckets[0].status,
            evidence::CloneBucketStatus::IncompletePeer
        );
        assert_eq!(evidence.clone_buckets[0].unavailable_peers, [0]);
        assert_eq!(evidence.clone_buckets[0].coverage, Some(vec![None]));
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
                "let a = 1;\nlet b = 2;\nlet c = 3;\n",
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
