//! C and C++ ecosystem adapter.
//!
//! Supports configured `clang-format`, `clang-tidy`, opt-in `clang -fsyntax-only` via a
//! validated `compile_commands.json`, and CMake/CTest execution behind an ordered build and
//! post-build registration barrier.

pub(crate) mod compilation;
mod detect;
pub(crate) mod output;
mod specialize;
pub(crate) mod tests;

use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::{ProcessOutput, ToolchainDetector};
use hookah_domain::finding::Finding;
use hookah_domain::project::Project;
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::toolchain::{
    MutationSelection, TestPreparation, TestSelection, Tool, Toolchain,
};

use crate::config::cpp::load_project;

use compilation::database::{CompilationDatabase, DatabaseDiscovery, locate_database};
use detect::{CLANG, CLANG_TIDY};

const BASELINE_TU_LIMIT: usize = 32;

/// C and C++ toolchain detector and output parser.
#[derive(Debug, Default)]
pub struct CppEcosystem;

impl CppEcosystem {
    /// Creates a new C/C++ ecosystem adapter.
    pub fn new() -> Self {
        Self
    }

    /// Returns bounded project-relative TUs from a validated `compile_commands.json` for baseline
    /// checks. Never returns `.`; falls back to empty when no valid DB exists or TU count exceeds
    /// the limit.
    pub(crate) fn baseline_targets(project: &Project, tool: &Tool) -> Vec<String> {
        if !matches!(tool.name.as_str(), CLANG_TIDY | CLANG) {
            return Vec::new();
        }
        let (cfg, _) = load_project(&project.root);
        let DatabaseDiscovery::Found(loc) = locate_database(&project.root, &cfg) else {
            return Vec::new();
        };
        let Ok(db) = CompilationDatabase::load(&loc) else {
            return Vec::new();
        };
        db.project_tus(&project.root, BASELINE_TU_LIMIT)
    }
}

impl ToolchainDetector for CppEcosystem {
    fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
        Ok(detect::detect(project))
    }

    fn classify(&self, project: &Project, file: &Path, _changed: &ChangedLines) -> FileRole {
        tests::classify(project, file)
    }

    fn select_tests(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelection, PortError> {
        tests::select_tests(project, changed)
    }

    fn select_mutants(
        &self,
        _project: &Project,
        _changed_tests: &[PathBuf],
        _changed_sources: &[PathBuf],
    ) -> MutationSelection {
        MutationSelection::None
    }

    fn specialize(&self, project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
        specialize::specialize(project, tool, targets)
    }

    fn prepare_tests(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Result<TestPreparation, PortError> {
        tests::prepare_tests(project, tool, targets)
    }

    fn finalize_tests(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
        inspect_outputs: &[ProcessOutput],
    ) -> Result<Vec<Tool>, PortError> {
        tests::finalize_tests(project, tool, targets, inspect_outputs)
    }

    fn parse(
        &self,
        project: &Project,
        tool: &Tool,
        output: &ProcessOutput,
    ) -> Result<Vec<Finding>, PortError> {
        output::parse(project, tool, output)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod unit_tests {
    use hookah_domain::project::Ecosystem;

    use crate::ecosystems::testing::abs;

    use super::*;

    #[test]
    fn select_mutants_always_returns_none() {
        let eco = CppEcosystem::new();
        let proj = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };

        let mutants = eco.select_mutants(
            &proj,
            &[abs("/ws/proj/tests/foo_test.cpp")],
            &[abs("/ws/proj/src/foo.cpp")],
        );

        assert_eq!(mutants, MutationSelection::None);
    }

    #[test]
    fn classify_recognizes_conservative_cpp_test_names_and_directories() {
        let eco = CppEcosystem::new();
        let proj = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let changed = ChangedLines::All;

        let test_roles = (
            eco.classify(&proj, &abs("/ws/proj/tests/foo.cpp"), &changed),
            eco.classify(&proj, &abs("/ws/proj/test/bar.c"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/foo_test.cpp"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/foo_tests.cc"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/test_foo.c"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/FooTest.cxx"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/FooTests.hpp"), &changed),
        );
        let source_roles = (
            eco.classify(&proj, &abs("/ws/proj/src/foo.cpp"), &changed),
            eco.classify(&proj, &abs("/ws/proj/include/foo.hpp"), &changed),
            eco.classify(&proj, &abs("/ws/proj/src/contest.cpp"), &changed),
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

    #[test]
    fn baseline_targets_returns_tus_only_for_semantic_cpp_tools_with_valid_db() {
        let dir = std::env::temp_dir().join(format!("hookah-cpp-mod-{}", std::process::id()));
        let build = dir.join("build");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(&build).unwrap();
        let src = dir.join("src/a.cpp");
        std::fs::write(&src, "int a() { return 0; }\n").unwrap();
        std::fs::write(
            build.join("compile_commands.json"),
            serde_json::json!([{
                "directory": build.to_string_lossy(),
                "file": src.to_string_lossy(),
                "arguments": ["clang++", src.to_string_lossy()],
            }])
            .to_string(),
        )
        .unwrap();
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let fmt = Tool {
            name: "clang-format".into(),
            kind: hookah_domain::toolchain::CheckKind::Format,
            command: hookah_domain::toolchain::CommandSpec::new(
                "clang-format",
                vec![],
                &dir,
                std::time::Duration::from_secs(10),
            ),
        };
        let tidy = Tool {
            name: CLANG_TIDY.into(),
            kind: hookah_domain::toolchain::CheckKind::Lint,
            command: hookah_domain::toolchain::CommandSpec::new(
                "clang-tidy",
                vec![],
                &dir,
                std::time::Duration::from_secs(10),
            ),
        };

        let fmt_targets = CppEcosystem::baseline_targets(&proj, &fmt);
        let tidy_targets = CppEcosystem::baseline_targets(&proj, &tidy);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(fmt_targets.is_empty());
        assert_eq!(tidy_targets, vec!["src/a.cpp"]);
    }
}
