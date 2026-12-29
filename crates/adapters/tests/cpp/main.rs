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

    fn specialize_with_coverage(
        &self,
        p: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> hookah_domain::toolchain::Specialization {
        self.inner.specialize_with_coverage(p, tool, targets)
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

    fn cleanup_tool(&self, p: &Project, tool: &Tool) {
        self.inner.cleanup_tool(p, tool);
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

#[test]
fn strict_policy_fails_closed_for_partial_empty_malformed_and_missing_compile_commands() {
    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_domain::light::CheckPolicy;
    use hookah_domain::verdict::CheckStatus;

    struct FakeOkRunner;
    impl CheckRunner for FakeOkRunner {
        fn run(
            &self,
            _: &CommandSpec,
            _: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            Ok(hookah_application::ports::ProcessOutput {
                exit_code: Some(0),
                ..Default::default()
            })
        }
    }

    let make_bin = |tree: &Tree, name: &str| {
        let exe = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        };
        let path = tree.write(&format!("bin/{exe}"), "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    };

    let run_case = |tree: &Tree, changed: Vec<PathBuf>, policy: &CheckPolicy| {
        let bin = tree.0.join("bin").to_string_lossy().into_owned();
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            Host {
                var: Box::new(move |k| (k == "PATH").then(|| bin.clone())),
                windows: cfg!(windows),
            },
        );
        let locator = FsLocator::with_home(None);
        let changes = StaticChanges { files: changed };
        let noop = NoopPorts;
        let runner = FakeOkRunner;
        let ports = Ports {
            locator: &locator,
            detector: &detector,
            runner: &runner,
            changes: &changes,
            hasher: &noop,
            baselines: &noop,
            spawner: &noop,
            statuses: &noop,
            slop: &noop,
        };
        CheckSession::new(ports, 20).run_detailed(&StopRequest::new(&tree.0), policy)
    };

    let mut strict_req = CheckPolicy::strict();
    strict_req.required_checks = vec![CheckKind::Typecheck];
    let strict_default = CheckPolicy::strict();

    // 1. Partial compile_commands.json (a.cpp covered, b.cpp uncovered)
    let partial = Tree::new("strict-partial");
    partial.write("CMakeLists.txt", "project(p)\n");
    partial.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    make_bin(&partial, "clang++");
    let a = partial.write("src/a.cpp", "int a() { return 0; }\n");
    let b = partial.write("src/b.cpp", "int b() { return missing; }\n");
    partial.write(
        "build/compile_commands.json",
        &serde_json::json!([{
            "directory": partial.0.join("build").to_string_lossy(),
            "file": a.to_string_lossy(),
            "arguments": ["clang++", a.to_string_lossy()]
        }])
        .to_string(),
    );
    let partial_strict = run_case(&partial, vec![a.clone(), b.clone()], &strict_req);
    let partial_assist = run_case(&partial, vec![a, b], &CheckPolicy::assist());
    assert!(matches!(partial_strict.outcome.verdict, Verdict::Fail(_)));
    assert_eq!(partial_assist.outcome.verdict, Verdict::Pass);
    assert!(
        partial_strict
            .checks
            .iter()
            .any(|c| c.status == CheckStatus::Pass && c.scope == vec!["src/a.cpp"])
    );
    assert!(
        partial_strict
            .checks
            .iter()
            .any(|c| c.status == CheckStatus::Skipped && c.scope == vec!["src/b.cpp"])
    );

    // 2. Empty compile_commands.json
    let empty = Tree::new("strict-empty");
    empty.write("CMakeLists.txt", "project(p)\n");
    empty.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    make_bin(&empty, "clang++");
    let e_src = empty.write("src/a.cpp", "int a() { return 0; }\n");
    empty.write("build/compile_commands.json", "[]");
    let empty_strict = run_case(&empty, vec![e_src], &strict_req);
    assert!(matches!(empty_strict.outcome.verdict, Verdict::Fail(_)));

    // 3. Malformed compile_commands.json (fails even under default strict requirements)
    let malformed = Tree::new("strict-malformed");
    malformed.write("CMakeLists.txt", "project(p)\n");
    malformed.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    make_bin(&malformed, "clang++");
    let m_src = malformed.write("src/a.cpp", "int a() { return 0; }\n");
    malformed.write("build/compile_commands.json", "{ not json");
    let mal_strict = run_case(&malformed, vec![m_src.clone()], &strict_default);
    let mal_assist = run_case(&malformed, vec![m_src], &CheckPolicy::assist());
    assert!(matches!(mal_strict.outcome.verdict, Verdict::Fail(_)));
    assert_eq!(mal_assist.outcome.verdict, Verdict::Pass);

    // 4. Missing compile_commands.json
    let missing = Tree::new("strict-missing");
    missing.write("CMakeLists.txt", "project(p)\n");
    missing.write(".hookah.toml", "[cpp]\ntypecheck = \"clang\"\n");
    make_bin(&missing, "clang++");
    let miss_src = missing.write("src/a.cpp", "int a() { return 0; }\n");
    let miss_strict = run_case(&missing, vec![miss_src], &strict_default);
    assert!(matches!(miss_strict.outcome.verdict, Verdict::Fail(_)));
}

#[test]
fn explicit_test_sources_are_classified_as_tests_in_edit_stop_and_slop_audit() {
    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_application::usecases::slop::{AuditSlop, SlopRequest};

    let tree = Tree::new("slop-test-role");
    tree.write("CMakeLists.txt", "project(demo)\n");
    tree.write(
        ".hookah.toml",
        r#"
[slop]
mode = "warn"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = ["src/prod.cpp"]
test_sources = ["src/a.cpp"]
target = "a_unit"
names = ["A.Works"]
"#,
    );
    tree.write("src/prod.cpp", "int prod() { return 1; }\n");
    let custom_test = tree.write("src/a.cpp", "int main() { return 0; }\n");

    let host = Host {
        var: Box::new(|_| None),
        windows: cfg!(windows),
    };
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        },
    );
    let slop = ConfiguredSlopAnalyzer::new(host);
    let locator = FsLocator::with_home(None);
    let changes = StaticChanges {
        files: vec![custom_test.clone()],
    };
    let noop = NoopPorts;
    struct UnusedRunner;
    impl CheckRunner for UnusedRunner {
        fn run(
            &self,
            _: &CommandSpec,
            _: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            Ok(hookah_application::ports::ProcessOutput {
                exit_code: Some(0),
                ..Default::default()
            })
        }
    }
    let runner = UnusedRunner;
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &runner,
        changes: &changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };

    let audit = AuditSlop::new(ports)
        .run(&SlopRequest {
            root: tree.0.clone(),
            ..SlopRequest::default()
        })
        .unwrap();
    let single_audit = AuditSlop::new(ports)
        .run(&SlopRequest {
            root: tree.0.clone(),
            paths: vec![PathBuf::from("src/a.cpp")],
            ..SlopRequest::default()
        })
        .unwrap();

    let a_row = audit
        .files
        .iter()
        .find(|f| f.path == Path::new("src/a.cpp"))
        .unwrap();
    let prod_row = audit
        .files
        .iter()
        .find(|f| f.path == Path::new("src/prod.cpp"))
        .unwrap();
    assert!(a_row.is_test);
    assert!(!prod_row.is_test);
    assert!(single_audit.files[0].is_test);
}

#[test]
fn polyscan_receives_only_supported_cpp_files_in_audit_changed_and_baseline() {
    use std::cell::RefCell;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::slop::{AuditSlop, SlopRequest};

    struct RecordingRunner {
        calls: RefCell<Vec<Vec<String>>>,
    }
    impl CheckRunner for RecordingRunner {
        fn run(
            &self,
            spec: &CommandSpec,
            targets: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            self.calls.borrow_mut().push(spec.expand_args(targets));
            Ok(hookah_application::ports::ProcessOutput {
                exit_code: Some(0),
                stdout: r#"{"summary":{"health_score":100},"files":[]}"#.into(),
                stderr: String::new(),
                timed_out: false,
            })
        }
    }

    let tree = Tree::new("polyscan-cpp-filter");
    tree.write("CMakeLists.txt", "project(mixed)\n");
    tree.write("polyscan.toml", "[thresholds]\n");
    tree.write(
        ".hookah.toml",
        "[slop]\nmode = \"warn\"\n[slop.external]\nenabled = true\nengines = [\"polyscan\"]\n",
    );
    let cpp_file = tree.write("src/a.cpp", "int a() { return 1; }\n");
    let c_file = tree.write("src/b.c", "int b(void) { return 2; }\n");
    let tpp_file = tree.write(
        "include/c.tpp",
        "template<class T> T f(T x) { return x; }\n",
    );
    let exe = if cfg!(windows) {
        "polyscan.exe"
    } else {
        "polyscan"
    };
    let bin_file = tree.write(&format!("bin/{exe}"), "");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin_file, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let bin_dir = tree.0.join("bin").to_string_lossy().into_owned();
    let bin_dir2 = bin_dir.clone();
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| bin_dir.clone())),
            windows: cfg!(windows),
        },
    );
    let slop = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(move |k| (k == "PATH").then(|| bin_dir2.clone())),
        windows: cfg!(windows),
    });
    let locator = FsLocator::with_home(None);
    let changes = StaticChanges {
        files: vec![cpp_file, c_file, tpp_file],
    };
    let noop = NoopPorts;
    let runner = RecordingRunner {
        calls: RefCell::new(Vec::new()),
    };
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &runner,
        changes: &changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };

    let _ = AuditSlop::new(ports)
        .run(&SlopRequest {
            root: tree.0.clone(),
            ..SlopRequest::default()
        })
        .unwrap();
    let _ = AuditSlop::new(ports)
        .run(&SlopRequest {
            root: tree.0.clone(),
            changed: true,
            ..SlopRequest::default()
        })
        .unwrap();
    ComputeBaseline::new(ports)
        .run(&tree.0, "sess-poly")
        .unwrap();

    let calls = runner.calls.borrow();
    assert_eq!(calls.len(), 3);
    assert!(calls[0].ends_with(&["src/a.cpp".to_owned()]));
    assert!(calls[1].ends_with(&["src/a.cpp".to_owned()]));
    assert!(calls[2].ends_with(&["src/a.cpp".to_owned()]));
    assert!(
        !calls[0]
            .iter()
            .any(|a| a.ends_with(".c") || a.ends_with(".tpp") || a == ".")
    );
    assert!(
        !calls[1]
            .iter()
            .any(|a| a.ends_with(".c") || a.ends_with(".tpp") || a == ".")
    );
    assert!(
        !calls[2]
            .iter()
            .any(|a| a.ends_with(".c") || a.ends_with(".tpp") || a == ".")
    );
}

#[test]
fn baseline_at_32_vs_33_tus_with_slop_and_source_header_session_dedup() {
    use std::cell::RefCell;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::session::LineRange;

    struct LineChanges {
        files: Vec<PathBuf>,
        line: u32,
    }
    impl ChangeSource for LineChanges {
        fn changed_lines(&self, _: &Path, _: &Path) -> Result<ChangedLines, PortError> {
            Ok(ChangedLines::Ranges(vec![
                LineRange::new(self.line, self.line).unwrap(),
            ]))
        }
        fn line_count(&self, _: &Path) -> Result<usize, PortError> {
            Ok(20)
        }
        fn changed_files(&self, _: &Path) -> Result<Vec<PathBuf>, PortError> {
            Ok(self.files.clone())
        }
    }

    struct TidyMockRunner {
        extra_new_warning: RefCell<bool>,
        calls: RefCell<Vec<Vec<String>>>,
    }
    impl CheckRunner for TidyMockRunner {
        fn run(
            &self,
            spec: &CommandSpec,
            targets: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            let args = spec.expand_args(targets);
            self.calls.borrow_mut().push(args.clone());
            let mut stdout = String::new();
            if let Some(tu) = args.last() {
                stdout.push_str(&format!(
                    "{tu}:10:5: warning: use nullptr [modernize-use-nullptr]\n"
                ));
                if args.iter().any(|a| a.starts_with("--header-filter=")) {
                    let hdr = Path::new(tu)
                        .parent()
                        .unwrap()
                        .parent()
                        .unwrap()
                        .join("include/f0.hpp");
                    stdout.push_str(&format!(
                        "{}:10:5: warning: use nullptr [modernize-use-nullptr]\n",
                        hdr.display()
                    ));
                    if *self.extra_new_warning.borrow() {
                        stdout.push_str(&format!(
                            "{}:15:5: warning: use nullptr [modernize-use-nullptr]\n",
                            hdr.display()
                        ));
                    }
                }
            }
            Ok(hookah_application::ports::ProcessOutput {
                exit_code: Some(0),
                stdout,
                stderr: String::new(),
                timed_out: false,
            })
        }
    }

    let build_project = |label: &str, tu_count: usize| {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(bench)\n");
        tree.write(".clang-tidy", "Checks: 'modernize-use-nullptr'\n");
        tree.write(".hookah.toml", "[slop]\nmode = \"warn\"\n");
        let exe = if cfg!(windows) {
            "clang-tidy.exe"
        } else {
            "clang-tidy"
        };
        let bin_file = tree.write(&format!("bin/{exe}"), "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin_file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        tree.write("include/f0.hpp", "int* hp = 0;\n");
        let inc = tree.0.join("include");
        let build_dir = tree.0.join("build");
        let mut entries = Vec::new();
        for i in 0..tu_count {
            let content = if i == 0 {
                "#include \"f0.hpp\"\n// line2\nint* p = 0;\n"
            } else {
                "int* p = 0;\n"
            };
            let f = tree.write(&format!("src/f{i}.cpp"), content);
            entries.push(serde_json::json!({
                "directory": build_dir.to_string_lossy(),
                "file": f.to_string_lossy(),
                "arguments": ["clang++", "-I", inc.to_string_lossy(), f.to_string_lossy()]
            }));
        }
        tree.write(
            "build/compile_commands.json",
            &serde_json::Value::Array(entries).to_string(),
        );
        tree
    };

    // Case A: 33 TUs -> clang-tidy omitted from baseline (marked uncovered), slop snapshot saved,
    // comment-only edit on line 1 falls back to changed-lines filter and passes!
    let tree33 = build_project("tu-33", 33);
    let bin33 = tree33.0.join("bin").to_string_lossy().into_owned();
    let detector33 = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| bin33.clone())),
            windows: cfg!(windows),
        },
    );
    let slop33 = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(|_| None),
        windows: cfg!(windows),
    });
    let baselines33 = FileBaselineStore::in_dir(tree33.0.join(".cache"));
    let locator = FsLocator::with_home(None);
    let f0_33 = tree33.0.join("src/f0.cpp");
    let changes33 = LineChanges {
        files: vec![f0_33.clone()],
        line: 1,
    };
    let noop = NoopPorts;
    let runner33 = TidyMockRunner {
        extra_new_warning: RefCell::new(false),
        calls: RefCell::new(Vec::new()),
    };
    let ports33 = Ports {
        locator: &locator,
        detector: &detector33,
        runner: &runner33,
        changes: &changes33,
        hasher: &noop,
        baselines: &baselines33,
        spawner: &noop,
        statuses: &noop,
        slop: &slop33,
    };
    ComputeBaseline::new(ports33).run(&tree33.0, "s33").unwrap();
    let BaselineState::Ready(base33) = baselines33.state(&tree33.0, "s33") else {
        panic!("expected ready baseline with slop snapshot at 33 TUs");
    };
    assert!(!base33.covers_kind(CheckKind::Lint));
    assert!(base33.slop().is_some());
    let edit33 = CheckEdit::new(ports33, 20)
        .run(&EditRequest::new(&f0_33, &tree33.0).with_session(Some("s33".into())));
    assert_eq!(edit33.verdict, Verdict::Pass);

    // Case B: 32 TUs -> clang-tidy runs full baseline (including f0.hpp via equivalent coverage);
    // stop checking both f0.cpp + f0.hpp runs clang-tidy ONCE (not twice!) and suppresses old
    // warnings while reporting a second genuinely new warning.
    let tree32 = build_project("tu-32", 32);
    let bin32 = tree32.0.join("bin").to_string_lossy().into_owned();
    let detector32 = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| bin32.clone())),
            windows: cfg!(windows),
        },
    );
    let slop32 = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(|_| None),
        windows: cfg!(windows),
    });
    let baselines32 = FileBaselineStore::in_dir(tree32.0.join(".cache"));
    let f0_32 = tree32.0.join("src/f0.cpp");
    let h0_32 = tree32.0.join("include/f0.hpp");
    let changes32 = LineChanges {
        files: vec![f0_32.clone(), h0_32.clone()],
        line: 1,
    };
    let runner32 = TidyMockRunner {
        extra_new_warning: RefCell::new(false),
        calls: RefCell::new(Vec::new()),
    };
    let ports32 = Ports {
        locator: &locator,
        detector: &detector32,
        runner: &runner32,
        changes: &changes32,
        hasher: &noop,
        baselines: &baselines32,
        spawner: &noop,
        statuses: &noop,
        slop: &slop32,
    };
    ComputeBaseline::new(ports32).run(&tree32.0, "s32").unwrap();
    let BaselineState::Ready(base32) = baselines32.state(&tree32.0, "s32") else {
        panic!("expected ready baseline at 32 TUs");
    };
    assert!(base32.covers_kind(CheckKind::Lint));
    runner32.calls.borrow_mut().clear();

    // Stop with unchanged warnings across source + header -> runs ONCE and passes!
    let stop_clean = CheckSession::new(ports32, 20)
        .run(&StopRequest::new(&tree32.0).with_session(Some("s32".into())));
    assert_eq!(runner32.calls.borrow().len(), 1);
    assert_eq!(stop_clean.verdict, Verdict::Pass);

    // Stop with a second genuinely new warning in header -> reports exactly 1 new warning!
    *runner32.extra_new_warning.borrow_mut() = true;
    let stop_new = CheckSession::new(ports32, 20)
        .run(&StopRequest::new(&tree32.0).with_session(Some("s32".into())));
    assert!(matches!(
        stop_new.verdict,
        Verdict::Fail(ref report) if report.findings().len() == 1 && report.findings()[0].location.line == Some(15)
    ));
}
