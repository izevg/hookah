//! C and C++ ecosystem adapter (Wave 1 foundation stub).
//!
//! Full tool detection, compilation database indexing, semantic diagnostics parsing, and
//! ordered CMake/CTest test preparation land in Wave 2A inside this module.

use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::{ProcessOutput, ToolchainDetector};
use hookah_domain::finding::Finding;
use hookah_domain::project::Project;
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::toolchain::{MutationSelection, TestSelection, Tool, Toolchain};

/// C and C++ toolchain detector and output parser.
#[derive(Debug, Default)]
pub struct CppEcosystem;

impl CppEcosystem {
    /// Creates a new C/C++ ecosystem adapter.
    pub fn new() -> Self {
        Self
    }
}

impl ToolchainDetector for CppEcosystem {
    fn detect(&self, _project: &Project) -> Result<Toolchain, PortError> {
        Ok(Toolchain::default())
    }

    fn classify(&self, project: &Project, file: &Path, _changed: &ChangedLines) -> FileRole {
        let rel = project
            .relative(file)
            .unwrap_or_else(|_| file.to_path_buf());
        if is_test_path(&rel) {
            FileRole::Test
        } else {
            FileRole::Source
        }
    }

    fn select_tests(
        &self,
        _project: &Project,
        _changed: &[PathBuf],
    ) -> Result<TestSelection, PortError> {
        Ok(TestSelection::None)
    }

    fn select_mutants(
        &self,
        _project: &Project,
        _changed_tests: &[PathBuf],
        _changed_sources: &[PathBuf],
    ) -> MutationSelection {
        MutationSelection::None
    }

    fn parse(
        &self,
        _project: &Project,
        _tool: &Tool,
        _output: &ProcessOutput,
    ) -> Result<Vec<Finding>, PortError> {
        Ok(Vec::new())
    }
}

fn is_test_path(path: &Path) -> bool {
    let dirs = path.parent().unwrap_or_else(|| Path::new(""));
    if dirs
        .iter()
        .any(|part| part == "tests" || part == "test" || part == "__tests__")
    {
        return true;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    name.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use hookah_domain::project::Ecosystem;
    use hookah_domain::toolchain::{CheckKind, CommandSpec};
    use std::time::Duration;

    use super::*;

    fn cpp_project() -> Project {
        Project {
            root: PathBuf::from("/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        }
    }

    #[test]
    fn stub_detect_select_and_parse_return_empty_defaults() {
        let eco = CppEcosystem::new();
        let proj = cpp_project();
        let tool = Tool {
            name: "clang-tidy".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new("clang-tidy", vec![], "/proj", Duration::from_secs(5)),
        };

        let toolchain = eco.detect(&proj).unwrap();
        let tests = eco
            .select_tests(&proj, &[PathBuf::from("/proj/src/foo.cpp")])
            .unwrap();
        let mutants = eco.select_mutants(
            &proj,
            &[PathBuf::from("/proj/tests/foo_test.cpp")],
            &[PathBuf::from("/proj/src/foo.cpp")],
        );
        let findings = eco.parse(&proj, &tool, &ProcessOutput::default()).unwrap();

        assert!(toolchain.is_empty());
        assert_eq!(tests, TestSelection::None);
        assert_eq!(mutants, MutationSelection::None);
        assert!(findings.is_empty());
    }

    #[test]
    fn classify_recognizes_conservative_cpp_test_names_and_directories() {
        let eco = CppEcosystem::new();
        let proj = cpp_project();
        let changed = ChangedLines::All;

        let test_roles = (
            eco.classify(&proj, Path::new("/proj/tests/foo.cpp"), &changed),
            eco.classify(&proj, Path::new("/proj/test/bar.c"), &changed),
            eco.classify(&proj, Path::new("/proj/src/foo_test.cpp"), &changed),
            eco.classify(&proj, Path::new("/proj/src/foo_tests.cc"), &changed),
            eco.classify(&proj, Path::new("/proj/src/test_foo.c"), &changed),
            eco.classify(&proj, Path::new("/proj/src/FooTest.cxx"), &changed),
            eco.classify(&proj, Path::new("/proj/src/FooTests.hpp"), &changed),
        );
        let source_roles = (
            eco.classify(&proj, Path::new("/proj/src/foo.cpp"), &changed),
            eco.classify(&proj, Path::new("/proj/include/foo.hpp"), &changed),
            eco.classify(&proj, Path::new("/proj/src/contest.cpp"), &changed),
        );

        assert_eq!(
            test_roles,
            (
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
                FileRole::Test,
            )
        );
        assert_eq!(
            source_roles,
            (FileRole::Source, FileRole::Source, FileRole::Source)
        );
    }
}
