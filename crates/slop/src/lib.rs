//! Native source analysis for the sloppiness port.

#![forbid(unsafe_code)]

mod analyze;
mod clones;
mod comments;
mod escapes;
pub mod evidence;
mod lexer;
mod structure;

use std::path::{Component, Path, PathBuf};
use std::{collections::BTreeMap, fs};

use hookah_application::error::PortError;
use hookah_application::ports::slop::branch::SourceSnapshot;
use hookah_application::ports::{BaselineClaim, SlopAnalyzer, SlopTarget};
use hookah_domain::project::Project;
use hookah_domain::session::FileRole;
use hookah_domain::slop::{
    AnalysisState, FileSlop, NativeEvidence, ProjectSlop, SlopConfig, SlopMode,
};

pub use analyze::manifest::{
    DirectoryIdentity, capture_pre_edit_manifest, capture_pre_edit_manifest_at,
    capture_pre_edit_manifest_with_identity, directory_identity,
};
#[doc(hidden)]
pub use clones::probe as budget_probe;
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

/// Measure a snapshot with the same path classification and unreadable-peer handling as a project.
pub fn analyze_snapshot(
    snapshot: &SourceSnapshot,
    config: &SlopConfig,
) -> (ProjectSlop, NativeEvidence) {
    let entries = snapshot.keys().filter_map(|path| {
        let language = snapshot_language(path)?;
        if language == Language::Ui && !config.rules.ui_a11y {
            return None;
        }
        Some(SourceFile {
            path: path.clone(),
            language,
            is_test: is_test(path, language),
        })
    });
    let (report, evidence) = analyze::scan(entries.collect(), config, |path| {
        snapshot
            .get(path)
            .ok_or_else(|| PortError::new("Snapshot source unavailable"))?
            .as_deref()
            .map_err(|error| {
                PortError::new(format!("{}: {error}", hookah_domain::path::slashed(path)))
            })
    });
    let native = evidence.project(&report.files);
    (report, native)
}

/// Classifies a branch path before the analyzer applies configured rules.
pub fn snapshot_language(path: &Path) -> Option<Language> {
    if !path
        .parent()?
        .components()
        .all(|part| matches!(part, Component::Normal(name) if name.to_str().is_some_and(walkable)))
    {
        return None;
    }
    language_for_path(path)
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
        self.analyze_project_with_evidence_and_roles(project, config, None)
    }

    fn analyze_project_with_evidence_and_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        is_test_override: Option<&dyn Fn(&Path) -> bool>,
    ) -> Result<(ProjectSlop, SlopEvidence), PortError> {
        if config.mode == SlopMode::Off {
            return Ok((ProjectSlop::default(), SlopEvidence::default()));
        }
        let discovery = discover_with_roles(&project.root, config, is_test_override)?;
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

    fn analyze_project_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<ProjectSlop, PortError> {
        self.analyze_project_with_evidence_and_roles(project, config, Some(is_test_override))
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

    fn analyze_project_evidence_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        let (report, evidence) =
            self.analyze_project_with_evidence_and_roles(project, config, Some(is_test_override))?;
        let facts = evidence.project(&report.files);
        Ok((report, facts))
    }

    fn analyze_baseline_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
        claim: Option<&BaselineClaim>,
    ) -> Result<(ProjectSlop, NativeEvidence, bool), PortError> {
        let (report, evidence, coherent) =
            analyze::manifest::analyze_baseline(&project.root, config, claim)?;
        let facts = evidence.project(&report.files);
        Ok((report, facts, coherent))
    }

    fn analyze_baseline_evidence_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        claim: Option<&BaselineClaim>,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<(ProjectSlop, NativeEvidence, bool), PortError> {
        let (report, evidence, coherent) = analyze::manifest::analyze_baseline_with_roles(
            &project.root,
            config,
            claim,
            Some(is_test_override),
        )?;
        let facts = evidence.project(&report.files);
        Ok((report, facts, coherent))
    }
}

pub(crate) struct SourceFile {
    path: PathBuf,
    language: Language,
    is_test: bool,
}

pub(crate) fn read(path: &Path) -> Result<String, PortError> {
    fs::read_to_string(path).map_err(|error| io_error(path, &error))
}

pub(crate) fn io_error(path: &Path, error: &std::io::Error) -> PortError {
    PortError::new(format!("Could not read {}: {error}", path.display()))
}

#[derive(Default)]
pub(crate) struct Discovery {
    pub(crate) files: Vec<SourceFile>,
    pub(crate) dirs: Vec<PathBuf>,
}

#[cfg(test)]
pub(crate) fn discover(root: &Path, config: &SlopConfig) -> Result<Discovery, PortError> {
    discover_with_roles(root, config, None)
}

pub(crate) fn discover_with_roles(
    root: &Path,
    config: &SlopConfig,
    is_test_override: Option<&dyn Fn(&Path) -> bool>,
) -> Result<Discovery, PortError> {
    Ok(discover_with_limit(root, config, None, is_test_override)?.unwrap_or_default())
}

pub(crate) fn discover_bounded(
    root: &Path,
    config: &SlopConfig,
    max_non_ui_files: usize,
) -> Result<Option<Discovery>, PortError> {
    discover_with_limit(root, config, Some(max_non_ui_files), None)
}

fn discover_with_limit(
    root: &Path,
    config: &SlopConfig,
    max_non_ui_files: Option<usize>,
    is_test_override: Option<&dyn Fn(&Path) -> bool>,
) -> Result<Option<Discovery>, PortError> {
    let mut dirs = vec![PathBuf::new()];
    let mut discovery = Discovery::default();
    let mut non_ui_count = 0usize;
    while let Some(dir) = dirs.pop() {
        discovery.dirs.push(dir.clone());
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
                continue;
            }
            let Some(language) = kind
                .is_file()
                .then(|| source_language(&path, config))
                .flatten()
            else {
                continue;
            };
            non_ui_count += usize::from(language != Language::Ui);
            if max_non_ui_files.is_some_and(|limit| non_ui_count > limit) {
                return Ok(None);
            }
            discovery.files.push(SourceFile {
                is_test: is_test(&path, language)
                    || is_test_override.is_some_and(|check| check(&path)),
                language,
                path,
            });
        }
    }
    Ok(Some(discovery))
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
    let language = language_for_path(path)?;
    (language != Language::Ui || config.rules.ui_a11y).then_some(language)
}

fn language_for_path(path: &Path) -> Option<Language> {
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
    use hookah_domain::project::Ecosystem;
    match Language::from_extension(path.extension()?.to_str()?)? {
        Language::Swift => Ecosystem::Swift.can_check(path).then_some(Language::Swift),
        Language::CSharp => Ecosystem::CSharp
            .can_check(path)
            .then_some(Language::CSharp),
        language => Some(language),
    }
}

fn is_test(path: &Path, language: Language) -> bool {
    use hookah_domain::project::Ecosystem;
    let ecosystem = match language {
        Language::Cpp => Ecosystem::Cpp,
        Language::Swift => Ecosystem::Swift,
        Language::CSharp => Ecosystem::CSharp,
        Language::Node => Ecosystem::Node,
        Language::Python => Ecosystem::Python,
        Language::Rust => Ecosystem::Rust,
        Language::Java => Ecosystem::Java,
        Language::Php => Ecosystem::Php,
        Language::Ui => return false,
    };
    hookah_domain::session::is_test_path(path, ecosystem)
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
    fn role_aware_analyzer_ports_project_the_overridden_role() {
        let fixture = Fixture::new("role-aware-ports");
        let path = Path::new("checks.cpp");
        fs::write(fixture.path().join(path), "int example() { return 1; }\n").unwrap();
        let project = Project {
            root: fixture.path().into(),
            ecosystem: Ecosystem::Cpp,
            manifests: Vec::new(),
        };
        let config = SlopConfig::default();
        let test_override = |candidate: &Path| candidate == path;

        let project_report = NativeSlopAnalyzer
            .analyze_project_with_roles(&project, &config, &test_override)
            .unwrap();
        let (with_evidence, evidence) = NativeSlopAnalyzer
            .analyze_project_evidence_with_roles(&project, &config, &test_override)
            .unwrap();
        let (baseline, baseline_evidence, coherent) = NativeSlopAnalyzer
            .analyze_baseline_evidence_with_roles(&project, &config, None, &test_override)
            .unwrap();

        let roles = [&project_report, &with_evidence, &baseline].map(|report| {
            report
                .files
                .iter()
                .map(|file| (file.path.as_path(), file.is_test))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            roles,
            [vec![(path, true)], vec![(path, true)], vec![(path, true)]]
        );
        assert!(evidence.get(path).is_some());
        assert_eq!(baseline_evidence, evidence);
        assert!(!coherent);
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
        assert!(evidence.files[path].source_unavailable);
        assert_eq!(evidence.clone_buckets[0].role, FileRole::Test);
        assert_eq!(
            evidence.clone_buckets[0].status,
            evidence::CloneBucketStatus::IncompletePeer
        );
        assert_eq!(evidence.clone_buckets[0].unavailable_peers, [0]);
        assert_eq!(evidence.clone_buckets[0].coverage, Some(vec![None]));
    }

    #[test]
    fn project_port_returns_native_observations() {
        let fixture = Fixture::new("project-evidence");
        let path = Path::new("example.rs");
        fs::write(fixture.path().join(path), "fn run() { todo!(); }").unwrap();
        let project = Project {
            root: fixture.path().into(),
            ecosystem: Ecosystem::Rust,
            manifests: Vec::new(),
        };

        let (_, native) = NativeSlopAnalyzer
            .analyze_project_evidence(&project, &SlopConfig::default())
            .unwrap();

        assert_eq!(
            native.get(path).unwrap().observations.placeholders[0].kind,
            evidence::PlaceholderKind::RustTodo
        );
    }

    #[test]
    fn baseline_port_preserves_evidence_and_certifies_only_a_matching_claim() {
        let fixture = Fixture::new("baseline-evidence");
        let path = Path::new("example.rs");
        fs::write(fixture.path().join(path), "fn run() { todo!(); }").unwrap();
        let project = Project {
            root: fixture.path().into(),
            ecosystem: Ecosystem::Rust,
            manifests: Vec::new(),
        };
        let claim = BaselineClaim {
            generation: "g1".into(),
            pre_edit_at: Some(std::time::SystemTime::now()),
            pre_edit_manifest: capture_pre_edit_manifest(&project.root),
        };
        let config = SlopConfig::default();

        let (_, native, coherent) = NativeSlopAnalyzer
            .analyze_baseline_evidence(&project, &config, Some(&claim))
            .unwrap();
        let (_, _, unclaimed) = NativeSlopAnalyzer
            .analyze_baseline_evidence(&project, &config, None)
            .unwrap();

        assert!(coherent);
        assert!(!unclaimed);
        assert_eq!(
            native.get(path).unwrap().observations.placeholders[0].kind,
            evidence::PlaceholderKind::RustTodo
        );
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

        let (report, _) = analyze::file_with_evidence(
            Path::new("include/box.hpp"),
            false,
            Language::Cpp,
            source,
            &SlopConfig::default(),
        );

        assert_eq!(report.state, AnalysisState::Complete);
        assert_eq!(report.sloc, 7);
        assert_eq!(report.comment_lines, 1);
        let names: Vec<&str> = report.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Box", "get"]);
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

    #[test]
    fn cpp_project_evidence_vector_v2_reports_complete_families_and_review_sites() {
        use hookah_domain::slop::{EvidenceStatus, EvidenceVector};

        let fixture = Fixture::new("cpp-ev-v2");
        let a = concat!(
            "// TODO\n",
            "#pragma clang diagnostic ignored \"-Wunused-variable\"\n",
            "int compute(int x, int y) {\n",
            "    int unused = 0; // NOLINT\n",
            "    try { work(x, y); } catch (...) {}\n",
            "    if (x > 0 && y > 0) {\n",
            "        return x * 2 + y * 3 + 7;\n",
            "    }\n",
            "    return x - y;\n",
            "}\n",
            "void stub() { throw UnsupportedOperationException(\"later\"); }\n",
        );
        let b = concat!(
            "int compute_copy(int a, int b) {\n",
            "    if (a > 0 && b > 0) {\n",
            "        return a * 2 + b * 3 + 7;\n",
            "    }\n",
            "    return a - b;\n",
            "}\n",
        );
        fs::create_dir_all(fixture.path().join("src")).unwrap();
        fs::write(fixture.path().join("src/a.cpp"), a).unwrap();
        fs::write(fixture.path().join("src/b.cpp"), b).unwrap();
        let project = Project {
            root: fixture.path().into(),
            ecosystem: Ecosystem::Cpp,
            manifests: Vec::new(),
        };
        let config = SlopConfig {
            thresholds: SlopThresholds {
                min_clone_tokens: 14,
                min_clone_lines: 3,
                ..Default::default()
            },
            ..Default::default()
        };
        let (report, native) = NativeSlopAnalyzer
            .analyze_project_evidence(&project, &config)
            .unwrap();
        let vector = EvidenceVector::from_project(&report, &native, &config, None);

        assert!(!vector.partial());
        assert_eq!(vector.structural.coverage.status, EvidenceStatus::Complete);
        assert_eq!(vector.duplication.coverage.status, EvidenceStatus::Complete);
        assert_eq!(vector.review.coverage.status, EvidenceStatus::Complete);
        assert_eq!(vector.structural.files, 2);
        assert_eq!(vector.structural.functions, 3);
        assert!(vector.duplication.counts.duplicated_lines > 0);
        assert_eq!(vector.buckets.len(), 1);
        assert_eq!(vector.buckets[0].language, "cpp");
        assert_eq!(vector.review.counts.handlers, 1);
        assert_eq!(vector.review.counts.placeholders, 1);
        assert_eq!(vector.review.counts.suppressions, 2);
        assert_eq!(vector.review.counts.comment_spans, 1);
        assert_eq!(vector.review.counts.sites(), 4);
    }

    #[test]
    fn snapshot_projects_csharp_evidence_and_test_roles() {
        use hookah_domain::slop::EvidenceVector;
        let source = "#pragma warning disable CS0168\nclass Billing {
            void Pay() { try { Run(); } catch (Exception) {} }
            int Total() => throw new NotImplementedException();
        }";
        let snapshot = SourceSnapshot::from([
            (PathBuf::from("src/Billing.cs"), Ok(source.to_owned())),
            (
                PathBuf::from("Billing.Tests/Checks.cs"),
                Ok(source.to_owned()),
            ),
        ]);
        let config = SlopConfig::default();

        let (report, native) = analyze_snapshot(&snapshot, &config);
        let vector = EvidenceVector::from_project(&report, &native, &config, None);
        let roles = report
            .files
            .iter()
            .map(|file| (file.path.as_path(), file.is_test))
            .collect::<Vec<_>>();

        assert_eq!(
            roles,
            [
                (Path::new("Billing.Tests/Checks.cs"), true),
                (Path::new("src/Billing.cs"), false)
            ]
        );
        assert!(!vector.partial());
        assert_eq!(vector.structural.functions, 2);
        assert_eq!(vector.buckets[0].language, "csharp");
        assert_eq!(vector.review.counts.handlers, 1);
        assert_eq!(vector.review.counts.placeholders, 1);
        assert_eq!(vector.review.counts.suppressions, 1);
    }

    #[test]
    fn snapshot_projects_swift_evidence_and_test_roles() {
        use hookah_domain::slop::EvidenceVector;
        let source = "// swiftlint:disable all\nfunc pay() { do { try run() } catch {} }\nfunc total() { fatalError() }";
        let snapshot = SourceSnapshot::from([
            (
                PathBuf::from("Sources/Billing.swift"),
                Ok(source.to_owned()),
            ),
            (PathBuf::from("Tests/Checks.swift"), Ok(source.to_owned())),
            (PathBuf::from("Pods/Library.swift"), Ok(source.to_owned())),
        ]);
        let config = SlopConfig::default();

        let (report, native) = analyze_snapshot(&snapshot, &config);
        let vector = EvidenceVector::from_project(&report, &native, &config, None);
        let roles: Vec<_> = report
            .files
            .iter()
            .map(|file| (file.path.as_path(), file.is_test))
            .collect();

        assert_eq!(
            roles,
            [
                (Path::new("Sources/Billing.swift"), false),
                (Path::new("Tests/Checks.swift"), true)
            ]
        );
        assert!(!vector.partial());
        assert_eq!(vector.structural.functions, 2);
        assert_eq!(vector.buckets[0].language, "swift");
        assert_eq!(vector.review.counts.handlers, 1);
        assert_eq!(vector.review.counts.placeholders, 1);
        assert_eq!(vector.review.counts.suppressions, 1);
    }

    #[test]
    fn snapshot_language_and_analyze_snapshot_filter_walkable_and_ui_rules() {
        assert_eq!(
            snapshot_language(Path::new("src/lib.rs")),
            Some(Language::Rust)
        );
        assert_eq!(snapshot_language(Path::new("node_modules/a.ts")), None);
        assert_eq!(snapshot_language(Path::new(".git/a.rs")), None);

        let snapshot = std::collections::BTreeMap::from([
            (
                PathBuf::from("src/lib.rs"),
                Ok("pub fn ok(x: i32) -> i32 { x + 1 }\n".to_owned()),
            ),
            (
                PathBuf::from("web/index.html"),
                Ok("<img src=\"a.png\">\n".to_owned()),
            ),
            (
                PathBuf::from("node_modules/skip.ts"),
                Ok("export const x = 1;\n".to_owned()),
            ),
        ]);

        let mut no_ui = SlopConfig::default();
        no_ui.rules.ui_a11y = false;
        let (report_no_ui, _) = analyze_snapshot(&snapshot, &no_ui);
        let paths_no_ui: Vec<_> = report_no_ui
            .files
            .iter()
            .map(|f| f.path.as_path())
            .collect();
        assert_eq!(paths_no_ui, vec![Path::new("src/lib.rs")]);

        let mut with_ui = SlopConfig::default();
        with_ui.rules.ui_a11y = true;
        let (report_with_ui, _) = analyze_snapshot(&snapshot, &with_ui);
        let paths_with_ui: Vec<_> = report_with_ui
            .files
            .iter()
            .map(|f| f.path.as_path())
            .collect();
        assert_eq!(
            paths_with_ui,
            vec![Path::new("src/lib.rs"), Path::new("web/index.html")]
        );
    }
}
