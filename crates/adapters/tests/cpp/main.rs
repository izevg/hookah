//! C/C++ ecosystem integration tests through the registry, filesystem locator, and CheckSession.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod cmake_barrier;
mod compilation;
mod diagnostics;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use hookah_adapters::ecosystems::Ecosystems;
use hookah_adapters::fs::FsLocator;
use hookah_application::error::PortError;
use hookah_application::ports::{
    BaselineSpawner, BaselineState, BaselineStore, ChangeSource, CheckRunner, ContentHasher, Ports,
    ProjectLocator, SlopAnalyzer, SlopTarget, StatusStore, ToolchainDetector,
};
use hookah_application::usecases::check_session::CheckSession;
use hookah_application::usecases::request::StopRequest;
use hookah_domain::finding::baseline::Baseline;
use hookah_domain::project::{Ecosystem, Project, locate_project};
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::slop::{FileSlop, ProjectSlop, SlopConfig};
use hookah_domain::status::{RecordedStatus, Status};
use hookah_domain::toolchain::{
    CheckKind, CommandSpec, MutationSelection, TestPreparation, TestSelection, Tool, Toolchain,
};
use hookah_domain::verdict::Verdict;

pub(crate) const WS: &str = if cfg!(windows) { "C:/ws" } else { "/ws" };

pub(crate) fn rooted(text: &str) -> String {
    text.replace("/ws", WS)
}

pub(crate) fn abs(path: &str) -> PathBuf {
    if cfg!(windows) && path.starts_with('/') {
        PathBuf::from(format!("C:{path}"))
    } else {
        PathBuf::from(path)
    }
}

pub(crate) struct Tree(pub(crate) PathBuf);

impl Tree {
    pub(crate) fn new(label: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "cpp-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(&path).unwrap();
        Self(dunce::canonicalize(path).unwrap())
    }

    pub(crate) fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.0.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    pub(crate) fn project(&self) -> Project {
        Project {
            root: self.0.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct StaticChanges {
    files: Vec<PathBuf>,
}

impl ChangeSource for StaticChanges {
    fn changed_lines(&self, _: &Path, _: &Path) -> Result<ChangedLines, PortError> {
        Ok(ChangedLines::All)
    }
    fn line_count(&self, _: &Path) -> Result<usize, PortError> {
        Ok(10)
    }
    fn changed_files(&self, _: &Path) -> Result<Vec<PathBuf>, PortError> {
        Ok(self.files.clone())
    }
}

struct NoopPorts;

impl ContentHasher for NoopPorts {
    fn content_hash(&self, _: &Path) -> Result<u64, PortError> {
        Ok(0)
    }
}

impl BaselineStore for NoopPorts {
    fn state(&self, _: &Path, _: &str) -> BaselineState {
        BaselineState::Absent
    }
    fn begin(&self, _: &Path, _: &str) -> Result<bool, PortError> {
        Ok(false)
    }
    fn save(&self, _: &Path, _: &str, _: &Baseline) -> Result<(), PortError> {
        Ok(())
    }
    fn fail(&self, _: &Path, _: &str, _: &str) -> Result<(), PortError> {
        Ok(())
    }
}

impl BaselineSpawner for NoopPorts {
    fn spawn(&self, _: &Path, _: &str) -> Result<(), PortError> {
        Ok(())
    }
}

impl StatusStore for NoopPorts {
    fn record(&self, _: &Path, _: &Status) -> Result<(), PortError> {
        Ok(())
    }
    fn latest(&self, _: &Path) -> Option<RecordedStatus> {
        None
    }
}

impl SlopAnalyzer for NoopPorts {
    fn resolve_target(&self, _: &Path, path: &Path) -> Result<SlopTarget, PortError> {
        Ok(SlopTarget::Directory(path.to_path_buf()))
    }
    fn analyze_file(
        &self,
        _: &Project,
        _: &Path,
        _: bool,
        _: &SlopConfig,
    ) -> Result<FileSlop, PortError> {
        Ok(FileSlop::default())
    }
    fn analyze_project(&self, _: &Project, _: &SlopConfig) -> Result<ProjectSlop, PortError> {
        Ok(ProjectSlop::default())
    }
}

pub(crate) struct CtestInjectedDetector {
    pub(crate) inner: Ecosystems,
    pub(crate) ctest_program: String,
}

impl ToolchainDetector for CtestInjectedDetector {
    fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
        Ok(Toolchain::new(vec![Tool {
            name: "ctest".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new(
                &self.ctest_program,
                vec![],
                &project.root,
                std::time::Duration::from_secs(120),
            ),
        }]))
    }

    fn classify(&self, project: &Project, file: &Path, changed: &ChangedLines) -> FileRole {
        self.inner.classify(project, file, changed)
    }

    fn select_tests(&self, p: &Project, c: &[PathBuf]) -> Result<TestSelection, PortError> {
        self.inner.select_tests(p, c)
    }

    fn select_mutants(&self, p: &Project, t: &[PathBuf], s: &[PathBuf]) -> MutationSelection {
        self.inner.select_mutants(p, t, s)
    }

    fn specialize(&self, p: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
        self.inner.specialize(p, tool, targets)
    }

    fn prepare_tests(
        &self,
        p: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Result<TestPreparation, PortError> {
        self.inner.prepare_tests(p, tool, targets)
    }

    fn finalize_tests(
        &self,
        p: &Project,
        tool: &Tool,
        targets: &[String],
        inspect_outputs: &[hookah_application::ports::ProcessOutput],
    ) -> Result<Vec<Tool>, PortError> {
        self.inner.finalize_tests(p, tool, targets, inspect_outputs)
    }

    fn parse(
        &self,
        p: &Project,
        tool: &Tool,
        out: &hookah_application::ports::ProcessOutput,
    ) -> Result<Vec<hookah_domain::finding::Finding>, PortError> {
        self.inner.parse(p, tool, out)
    }
}

pub(crate) fn run_session(
    locator: &dyn ProjectLocator,
    detector: &dyn ToolchainDetector,
    runner: &dyn CheckRunner,
    changed: Vec<PathBuf>,
    root: &Path,
) -> Verdict {
    run_session_detailed(locator, detector, runner, changed, root)
        .outcome
        .verdict
}

pub(crate) fn run_session_detailed(
    locator: &dyn ProjectLocator,
    detector: &dyn ToolchainDetector,
    runner: &dyn CheckRunner,
    changed: Vec<PathBuf>,
    root: &Path,
) -> hookah_application::usecases::request::CheckRun {
    let changes = StaticChanges { files: changed };
    let noop = NoopPorts;
    let ports = Ports {
        locator,
        detector,
        runner,
        changes: &changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &noop,
    };
    CheckSession::new(ports, 20).run_detailed(
        &StopRequest::new(root),
        &hookah_domain::light::CheckPolicy::assist(),
    )
}

#[test]
fn discovers_cpp_project_from_cmake_manifest_and_classifies_explicit_test_sources() {
    let tree = Tree::new("discover");
    tree.write(
        "CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.21)\nproject(demo)\n",
    );
    tree.write(
        ".hookah.toml",
        r#"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = ["src/math.cpp", "include/math.hpp"]
test_sources = ["specs/math_verify.cpp"]
target = "math_test"
names = ["Math.Adds"]
"#,
    );
    let src = tree.write("src/math.cpp", "int add(int a, int b) { return a + b; }\n");
    let test_file = tree.write("specs/math_verify.cpp", "int main() { return 0; }\n");

    let manifests = FsLocator::with_home(None).manifests_above(&src).unwrap();
    let project = locate_project(&src, &manifests).unwrap();
    let adapter = Ecosystems::from_env();
    let src_role = adapter.classify(&project, &src, &ChangedLines::All);
    let test_role = adapter.classify(&project, &test_file, &ChangedLines::All);
    let selected = adapter
        .select_tests(&project, std::slice::from_ref(&src))
        .unwrap();
    let mutants = adapter.select_mutants(&project, &[test_file], &[src]);

    assert_eq!(project.ecosystem, Ecosystem::Cpp);
    assert_eq!(src_role, FileRole::Source);
    assert_eq!(test_role, FileRole::Test);
    assert_eq!(selected, TestSelection::Targets(vec!["Math.Adds".into()]));
    assert_eq!(mutants, MutationSelection::None);
}

#[test]
fn unconfigured_cpp_project_selects_no_tests() {
    let tree = Tree::new("unconfigured");
    tree.write("CMakeLists.txt", "project(empty)\n");
    let src = tree.write("src/main.cpp", "int main() { return 0; }\n");
    let adapter = Ecosystems::from_env();

    let selected = adapter.select_tests(&tree.project(), &[src]).unwrap();

    assert_eq!(selected, TestSelection::None);
}
