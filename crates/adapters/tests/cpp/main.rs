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

    pub(crate) fn bin(&self, name: &str) -> PathBuf {
        let exe = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        };
        let path = self.write(&format!("bin/{exe}"), "");
        mark_executable(&path);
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

#[cfg(unix)]
pub(crate) fn mark_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
pub(crate) fn mark_executable(_path: &Path) {}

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

    fn select_tests_with_coverage(
        &self,
        p: &Project,
        c: &[PathBuf],
    ) -> Result<hookah_application::ports::TestSelectionOutcome, PortError> {
        self.inner.select_tests_with_coverage(p, c)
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

    fn parse_with_coverage(
        &self,
        p: &Project,
        tool: &Tool,
        out: &hookah_application::ports::ProcessOutput,
    ) -> Result<hookah_application::ports::ParseOutcome, PortError> {
        self.inner.parse_with_coverage(p, tool, out)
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
        let _ = tree.bin(name);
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
fn explicit_test_sources_are_classified_as_tests_in_slop_audit() {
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
                output_incomplete: false,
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
    let js_file = tree.write("src/app.js", "export function app() { return 3; }\n");
    let _ = tree.bin("polyscan");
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
        files: vec![cpp_file, c_file, tpp_file, js_file],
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
    assert_eq!(calls.len(), 3, "unexpected Polyscan calls: {calls:?}");
    for call in calls.iter() {
        let normalized: Vec<String> = call.iter().map(|a| a.replace('\\', "/")).collect();
        assert!(
            normalized.ends_with(&["src/a.cpp".to_owned()]),
            "expected trailing src/a.cpp, got {normalized:?}"
        );
        assert!(
            !normalized.iter().any(|a| {
                a.ends_with(".c") || a.ends_with(".tpp") || a.ends_with(".js") || a == "."
            }),
            "unrelated or unbounded arg leaked to Polyscan: {normalized:?}"
        );
    }

    // Generated-only tree under configured build_dir must suppress Polyscan completely.
    let gen_tree = Tree::new("polyscan-gen-only");
    gen_tree.write("CMakeLists.txt", "project(genonly)\n");
    gen_tree.write("polyscan.toml", "[thresholds]\n");
    gen_tree.write(
        ".hookah.toml",
        "[cpp]\nbuild_dir = \"generated/obj\"\n[slop]\nmode = \"warn\"\n[slop.external]\nenabled = true\nengines = [\"polyscan\"]\n",
    );
    let gen_cpp = gen_tree.write("generated/obj/a.cpp", "int g() { return 1; }\n");
    let _ = gen_tree.bin("polyscan");
    let gen_bin = gen_tree.0.join("bin").to_string_lossy().into_owned();
    let gen_bin2 = gen_bin.clone();
    let gen_det = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| gen_bin.clone())),
            windows: cfg!(windows),
        },
    );
    let gen_slop = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(move |k| (k == "PATH").then(|| gen_bin2.clone())),
        windows: cfg!(windows),
    });
    let gen_changes = StaticChanges {
        files: vec![gen_cpp],
    };
    let gen_runner = RecordingRunner {
        calls: RefCell::new(Vec::new()),
    };
    let gen_ports = Ports {
        locator: &locator,
        detector: &gen_det,
        runner: &gen_runner,
        changes: &gen_changes,
        hasher: &noop,
        baselines: &noop,
        spawner: &noop,
        statuses: &noop,
        slop: &gen_slop,
    };
    let _ = AuditSlop::new(gen_ports)
        .run(&SlopRequest {
            root: gen_tree.0.clone(),
            ..SlopRequest::default()
        })
        .unwrap();
    let _ = AuditSlop::new(gen_ports)
        .run(&SlopRequest {
            root: gen_tree.0.clone(),
            changed: true,
            ..SlopRequest::default()
        })
        .unwrap();
    ComputeBaseline::new(gen_ports)
        .run(&gen_tree.0, "sess-gen")
        .unwrap();
    assert!(
        gen_runner.calls.borrow().is_empty(),
        "expected zero Polyscan calls on generated-only tree, got: {:?}",
        gen_runner.calls.borrow()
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
                output_incomplete: false,
            })
        }
    }

    let build_project = |label: &str, tu_count: usize| {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(bench)\n");
        tree.write(".clang-tidy", "Checks: 'modernize-use-nullptr'\n");
        tree.write(".hookah.toml", "[slop]\nmode = \"warn\"\n");
        let _ = tree.bin("clang-tidy");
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
    assert!(baselines33.begin(&tree33.0, "s33").unwrap());
    let claim33 = baselines33
        .claim(&tree33.0, "s33")
        .unwrap()
        .expect("pre-edit claim for s33");
    ComputeBaseline::new(ports33)
        .run_claimed(&tree33.0, "s33", Some(&claim33.generation))
        .unwrap();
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
    let mut dirs32 = vec![tree32.0.join("bin")];
    if let Some(sys_path) = std::env::var_os("PATH") {
        dirs32.extend(std::env::split_paths(&sys_path));
    }
    let has_real_clangxx = dirs32.iter().any(|dir| {
        let exe = if cfg!(windows) {
            "clang++.exe"
        } else {
            "clang++"
        };
        dir.join(exe).is_file()
    });
    let joined_path32 = std::env::join_paths(&dirs32)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let detector32 = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| joined_path32.clone())),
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
    let changed_files32 = if has_real_clangxx {
        vec![f0_32.clone(), h0_32.clone()]
    } else {
        vec![f0_32.clone()]
    };
    let changes32 = LineChanges {
        files: changed_files32,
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

    if has_real_clangxx {
        // Stop with a second genuinely new warning in header -> reports exactly 1 new warning!
        *runner32.extra_new_warning.borrow_mut() = true;
        let stop_new = CheckSession::new(ports32, 20)
            .run(&StopRequest::new(&tree32.0).with_session(Some("s32".into())));
        assert!(matches!(
            stop_new.verdict,
            Verdict::Fail(ref report) if report.findings().len() == 1 && report.findings()[0].location.line == Some(15)
        ));
    }
}

#[test]
fn missing_then_restored_database_marks_lint_uncovered_until_complete_baseline() {
    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::session::LineRange;

    struct LineThreeChanges {
        file: PathBuf,
    }
    impl ChangeSource for LineThreeChanges {
        fn changed_lines(&self, _: &Path, _: &Path) -> Result<ChangedLines, PortError> {
            Ok(ChangedLines::Ranges(vec![LineRange::new(3, 3).unwrap()]))
        }
        fn line_count(&self, _: &Path) -> Result<usize, PortError> {
            Ok(10)
        }
        fn changed_files(&self, _: &Path) -> Result<Vec<PathBuf>, PortError> {
            Ok(vec![self.file.clone()])
        }
    }

    struct PreexistingWarnRunner;
    impl CheckRunner for PreexistingWarnRunner {
        fn run(
            &self,
            spec: &CommandSpec,
            targets: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            let args = spec.expand_args(targets);
            let tu = args.last().cloned().unwrap_or_default();
            Ok(hookah_application::ports::ProcessOutput {
                exit_code: Some(0),
                stdout: format!("{tu}:2:5: warning: use nullptr [modernize-use-nullptr]\n"),
                stderr: String::new(),
                timed_out: false,
                output_incomplete: false,
            })
        }
    }

    let tree = Tree::new("missing-then-restored-db");
    tree.write("CMakeLists.txt", "project(restore)\n");
    tree.write(".clang-tidy", "Checks: 'modernize-use-nullptr'\n");
    tree.write(".hookah.toml", "[slop]\nmode = \"warn\"\n");
    let _ = tree.bin("clang-tidy");
    let a = tree.write("src/a.cpp", "// 1\nint* p = 0;\n// 3\n");
    let bin = tree.0.join("bin").to_string_lossy().into_owned();
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| bin.clone())),
            windows: cfg!(windows),
        },
    );
    let slop = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(|_| None),
        windows: cfg!(windows),
    });
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let locator = FsLocator::with_home(None);
    let changes = LineThreeChanges { file: a.clone() };
    let noop = NoopPorts;
    let runner = PreexistingWarnRunner;
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &runner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };

    // SessionStart baseline runs WITHOUT compile_commands.json: slop saves a ready baseline,
    // and detection-time skipped clang-tidy MUST mark Lint uncovered.
    ComputeBaseline::new(ports).run(&tree.0, "sess-m4").unwrap();
    let BaselineState::Ready(base) = baselines.state(&tree.0, "sess-m4") else {
        panic!("expected ready baseline with uncovered Lint");
    };
    assert!(!base.covers_kind(CheckKind::Lint));

    // Restore valid compile_commands.json and edit only comment on line 3: must NOT block on
    // pre-existing line 2 warning because Lint falls back to changed-line filtering.
    tree.write(
        "build/compile_commands.json",
        &serde_json::json!([{
            "directory": tree.0.join("build").to_string_lossy(),
            "file": a.to_string_lossy(),
            "arguments": ["clang++", "-c", a.to_string_lossy()]
        }])
        .to_string(),
    );
    let edit = CheckEdit::new(ports, 20)
        .run(&EditRequest::new(&a, &tree.0).with_session(Some("sess-m4".into())));
    assert_eq!(edit.verdict, Verdict::Pass);
}

#[test]
fn parent_audits_preserve_nested_project_explicit_test_roles_same_and_mixed_ecosystems() {
    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_application::usecases::slop::{AuditSlop, SlopRequest};

    struct UnusedRunner;
    impl CheckRunner for UnusedRunner {
        fn run(
            &self,
            _: &CommandSpec,
            _: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            Ok(hookah_application::ports::ProcessOutput::default())
        }
    }

    for (label, parent_manifest, parent_content) in [
        ("same-cmake", "CMakeLists.txt", "project(parent)\n"),
        ("mixed-node", "package.json", "{ \"name\": \"parent\" }\n"),
    ] {
        let tree = Tree::new(label);
        tree.write(parent_manifest, parent_content);
        tree.write("child/CMakeLists.txt", "project(child)\n");
        tree.write(
            "child/.hookah.toml",
            r#"
[slop]
mode = "warn"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = ["prod.cpp"]
test_sources = ["a.cpp"]
target = "a_unit"
names = ["A.Works"]
"#,
        );
        tree.write("child/prod.cpp", "int prod() { return 1; }\n");
        let child_test = tree.write("child/a.cpp", "int main() { return 0; }\n");

        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            Host {
                var: Box::new(|_| None),
                windows: cfg!(windows),
            },
        );
        let slop = ConfiguredSlopAnalyzer::new(Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        });
        let locator = FsLocator::with_home(None);
        let changes = StaticChanges {
            files: vec![child_test],
        };
        let noop = NoopPorts;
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

        let full = AuditSlop::new(ports)
            .run(&SlopRequest {
                root: tree.0.clone(),
                ..SlopRequest::default()
            })
            .unwrap();
        let changed = AuditSlop::new(ports)
            .run(&SlopRequest {
                root: tree.0.clone(),
                changed: true,
                ..SlopRequest::default()
            })
            .unwrap();
        let single = AuditSlop::new(ports)
            .run(&SlopRequest {
                root: tree.0.clone(),
                paths: vec![PathBuf::from("child/a.cpp")],
                ..SlopRequest::default()
            })
            .unwrap();

        let full_a = full
            .files
            .iter()
            .find(|f| f.path == Path::new("child/a.cpp"))
            .unwrap();
        let full_prod = full
            .files
            .iter()
            .find(|f| f.path == Path::new("child/prod.cpp"))
            .unwrap();
        let changed_a = changed
            .files
            .iter()
            .find(|f| f.path == Path::new("child/a.cpp"))
            .unwrap();

        assert!(full_a.is_test, "{label}: full audit lost child test role");
        assert!(!full_prod.is_test, "{label}: prod misclassified");
        assert!(
            changed_a.is_test,
            "{label}: changed audit lost child test role"
        );
        assert!(
            single.files[0].is_test,
            "{label}: single-file audit lost child test role"
        );
    }
}

#[test]
fn explicit_test_sources_drive_role_dependent_behavior_in_edit_stop_and_baseline() {
    use std::cell::RefCell;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_edit::CheckEdit;
    use hookah_application::usecases::request::EditRequest;
    use hookah_domain::slop::warning;

    let duplicated_body = concat!(
        "int compute(int x, int y, int z) {\n",
        "  int total = x + y;\n",
        "  if (total > z) { total -= z; } else { total += z * 2; }\n",
        "  int step = (x ^ y) | (z & 7);\n",
        "  for (int i = 0; i < step; ++i) {\n",
        "    if ((i & 1) == 0) { total = (total << 1) + i; } else { total = (total >> 1) - i; }\n",
        "  }\n",
        "  switch (total & 3) {\n",
        "    case 0: total = total * 3 + x; break;\n",
        "    case 1: total = total / 2 - y; break;\n",
        "    case 2: total = (total % 5) + z; break;\n",
        "    default: total = ~total ^ step; break;\n",
        "  }\n",
        "  while (total > 1000) { total -= (x > 0 ? x : 17); }\n",
        "  int arr[4] = {x, y, z, total};\n",
        "  return arr[0] + arr[1] * 2 - arr[2] + arr[3];\n",
        "}\n",
    );

    let make_tree = |label: &str, declare_test_source: bool| {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(roles)\n");
        let mapping = if declare_test_source {
            r#"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = ["src/prod.cpp"]
test_sources = ["src/a.cpp"]
target = "a_unit"
names = ["A.Works"]
"#
        } else {
            ""
        };
        tree.write(
            ".hookah.toml",
            &format!("[slop]\nmode = \"block\"\n{mapping}"),
        );
        tree.write("src/prod.cpp", duplicated_body);
        let a = tree.write("src/a.cpp", duplicated_body);
        (tree, a)
    };

    struct UnusedRunner;
    impl CheckRunner for UnusedRunner {
        fn run(
            &self,
            _: &CommandSpec,
            _: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            Ok(hookah_application::ports::ProcessOutput::default())
        }
    }

    // Dedicated SlopAnalyzer wrapper for CheckEdit that delegates to ConfiguredSlopAnalyzer,
    // records the exact `is_test` role computed by CheckEdit -> Ecosystems::classify, and emits a
    // visible production-only finding when `!is_test` so CheckEdit's verdict reflects the role.
    struct EditRoleObserver {
        inner: ConfiguredSlopAnalyzer,
        observed_is_test: RefCell<Option<bool>>,
    }
    impl SlopAnalyzer for EditRoleObserver {
        fn config_for(&self, project: &Project) -> SlopConfig {
            self.inner.config_for(project)
        }
        fn resolve_target(&self, root: &Path, path: &Path) -> Result<SlopTarget, PortError> {
            self.inner.resolve_target(root, path)
        }
        fn analyze_file(
            &self,
            project: &Project,
            path: &Path,
            is_test: bool,
            config: &SlopConfig,
        ) -> Result<FileSlop, PortError> {
            *self.observed_is_test.borrow_mut() = Some(is_test);
            let mut file = self.inner.analyze_file(project, path, is_test, config)?;
            if !is_test {
                file.findings.push(warning(
                    Path::new("src/a.cpp"),
                    1,
                    "slop/prod-only-check",
                    "production role observed",
                ));
            }
            Ok(file)
        }
        fn analyze_project(
            &self,
            project: &Project,
            config: &SlopConfig,
        ) -> Result<ProjectSlop, PortError> {
            self.inner.analyze_project(project, config)
        }
    }

    let run_all = |label: &str, declare_test_source: bool| {
        let (tree, a) = make_tree(label, declare_test_source);
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            Host {
                var: Box::new(|_| None),
                windows: cfg!(windows),
            },
        );
        let slop_real = ConfiguredSlopAnalyzer::new(Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        });
        let edit_observer = EditRoleObserver {
            inner: ConfiguredSlopAnalyzer::new(Host {
                var: Box::new(|_| None),
                windows: cfg!(windows),
            }),
            observed_is_test: RefCell::new(None),
        };
        let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
        let locator = FsLocator::with_home(None);
        let changes = StaticChanges {
            files: vec![a.clone()],
        };
        let noop = NoopPorts;
        let runner = UnusedRunner;
        let edit_ports = Ports {
            locator: &locator,
            detector: &detector,
            runner: &runner,
            changes: &changes,
            hasher: &noop,
            baselines: &baselines,
            spawner: &noop,
            statuses: &noop,
            slop: &edit_observer,
        };
        let real_ports = Ports {
            slop: &slop_real,
            ..edit_ports
        };
        let edit = CheckEdit::new(edit_ports, 20).run(&EditRequest::new(&a, &tree.0));
        let edit_is_test = *edit_observer.observed_is_test.borrow();
        let stop = CheckSession::new(real_ports, 20).run(&StopRequest::new(&tree.0));
        ComputeBaseline::new(real_ports)
            .run(&tree.0, "s-role")
            .unwrap();
        let BaselineState::Ready(base) = baselines.state(&tree.0, "s-role") else {
            panic!("expected ready baseline");
        };
        let base_dup_count = base
            .counts()
            .filter(|(fp, _)| fp.as_str().contains("slop/duplication"))
            .count();
        let edit_has_prod_finding = edit.notices.iter().any(|notice| {
            matches!(notice, hookah_domain::verdict::Notice::Advisory(text) if text.contains("slop/prod-only-check"))
        });
        let stop_has_dup_advisory = stop.notices.iter().any(|notice| {
            matches!(notice, hookah_domain::verdict::Notice::Advisory(text) if text.contains("slop/duplication"))
        });
        (
            edit_has_prod_finding,
            edit_is_test,
            stop_has_dup_advisory,
            base_dup_count,
        )
    };

    let (edit_as_prod, edit_flag_prod, stop_adv_prod, base_dup_prod) =
        run_all("role-as-prod", false);
    let (edit_as_test, edit_flag_test, stop_adv_test, base_dup_test) =
        run_all("role-as-test", true);

    assert_eq!(edit_flag_prod, Some(false));
    assert!(edit_as_prod);
    assert_eq!(edit_flag_test, Some(true));
    assert!(!edit_as_test);

    assert!(stop_adv_prod);
    assert!(!stop_adv_test);

    assert!(base_dup_prod > 0);
    assert_eq!(base_dup_test, 0);
}

#[test]
fn slop_audit_handles_utf8_comments_headers_and_spliced_literals_end_to_end() {
    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_application::usecases::slop::{AuditSlop, SlopRequest};

    struct UnusedRunner;
    impl CheckRunner for UnusedRunner {
        fn run(
            &self,
            _: &CommandSpec,
            _: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            Ok(hookah_application::ports::ProcessOutput::default())
        }
    }

    let tree = Tree::new("utf8-and-spliced");
    tree.write("CMakeLists.txt", "project(utf8)\n");
    tree.write("include/é.h", "// café\n/* café */\nint cafe_val();\n");
    let src = tree.write(
        "src/a.cpp",
        concat!(
            "#include <é.h>\n",
            "//é\n",
            "/*é*/\n",
            "const char* a = R\\\n\"(line1\nline2)\";\n",
            "const char* b = \"\\\\\nn\";\n",
            "const char* c = \"\\\\\r\nn\";\r\n",
            "int main() { return 0; }\n",
        ),
    );
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        },
    );
    let slop = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(|_| None),
        windows: cfg!(windows),
    });
    let locator = FsLocator::with_home(None);
    let changes = StaticChanges { files: vec![src] };
    let noop = NoopPorts;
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

    assert!(
        !audit.evidence.partial(),
        "expected complete parse, got partial"
    );
    assert_eq!(audit.files.len(), 2);
}

#[test]
fn colocated_package_json_and_cmake_role_classification_independent_of_sibling_order() {
    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_application::usecases::slop::{AuditSlop, SlopRequest};

    struct UnusedRunner;
    impl CheckRunner for UnusedRunner {
        fn run(
            &self,
            _: &CommandSpec,
            _: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            Ok(hookah_application::ports::ProcessOutput::default())
        }
    }

    for (label, js_name) in [("r3-m8-ajs", "a.js"), ("r3-m8-zjs", "z.js")] {
        let tree = Tree::new(label);
        tree.write("package.json", "{}\n");
        tree.write("sub/package.json", "{}\n");
        tree.write("sub/CMakeLists.txt", "project(sub)\n");
        tree.write(
            "sub/.hookah.toml",
            r#"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = ["prod.cpp"]
test_sources = ["t.cpp"]
target = "t_unit"
names = ["T.Runs"]
"#,
        );
        let js_file = tree.write(
            &format!("sub/{js_name}"),
            "export function f() { return 1; }\n",
        );
        let cpp_test = tree.write("sub/t.cpp", "int check() { return 0; }\n");
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            Host {
                var: Box::new(|_| None),
                windows: cfg!(windows),
            },
        );
        let slop = ConfiguredSlopAnalyzer::new(Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        });
        let locator = FsLocator::with_home(None);
        let changes = StaticChanges {
            files: vec![js_file, cpp_test],
        };
        let noop = NoopPorts;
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

        let full = AuditSlop::new(ports)
            .run(&SlopRequest {
                root: tree.0.clone(),
                ..SlopRequest::default()
            })
            .unwrap();
        let changed = AuditSlop::new(ports)
            .run(&SlopRequest {
                root: tree.0.clone(),
                changed: true,
                ..SlopRequest::default()
            })
            .unwrap();
        let single = AuditSlop::new(ports)
            .run(&SlopRequest {
                root: tree.0.clone(),
                paths: vec![PathBuf::from("sub/t.cpp")],
                ..SlopRequest::default()
            })
            .unwrap();

        for (mode, audit) in [("full", full), ("changed", changed), ("single", single)] {
            let row = audit
                .files
                .iter()
                .find(|f| f.path == Path::new("sub/t.cpp"))
                .unwrap();
            assert!(
                row.is_test,
                "{label} ({mode}): sub/t.cpp must be classified as test regardless of {js_name}"
            );
        }
    }
}

#[test]
fn colocated_cmake_and_node_root_preserves_node_polyscan_baseline() {
    use std::cell::RefCell;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::usecases::baseline::ComputeBaseline;

    struct RecordingPolyscan {
        calls: RefCell<Vec<Vec<String>>>,
    }
    impl CheckRunner for RecordingPolyscan {
        fn run(
            &self,
            spec: &CommandSpec,
            targets: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            self.calls.borrow_mut().push(spec.expand_args(targets));
            Ok(hookah_application::ports::ProcessOutput {
                exit_code: Some(0),
                stdout: r#"{"summary":{"health_score":100},"findings":[]}"#.into(),
                stderr: String::new(),
                timed_out: false,
                output_incomplete: false,
            })
        }
    }

    let make_polyscan_bin = |tree: &Tree| -> Host {
        let exe = if cfg!(windows) {
            "polyscan.exe"
        } else {
            "polyscan"
        };
        let bin = tree.write(&format!("bin/{exe}"), "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        drop(bin);
        let dir = tree.0.join("bin").to_string_lossy().into_owned();
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| dir.clone())),
            windows: cfg!(windows),
        }
    };

    for (label, cpp_rel) in [
        ("r3-m9-generated", "generated/obj/a.cpp"),
        ("r3-m9-real", "a.cpp"),
    ] {
        let tree = Tree::new(label);
        tree.write("CMakeLists.txt", "project(mixed)\n");
        tree.write("package.json", "{}\n");
        tree.write("polyscan.toml", "[thresholds]\n");
        tree.write(
            ".hookah.toml",
            "[cpp]\nbuild_dir = \"generated/obj\"\n[slop]\nmode = \"warn\"\n[slop.external]\nenabled = true\n",
        );
        tree.write("app.js", "export function app() { return 1; }\n");
        tree.write(cpp_rel, "int a() { return 0; }\n");

        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            make_polyscan_bin(&tree),
        );
        let slop = ConfiguredSlopAnalyzer::new(make_polyscan_bin(&tree));
        let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
        let locator = FsLocator::with_home(None);
        let changes = StaticChanges { files: vec![] };
        let noop = NoopPorts;
        let runner = RecordingPolyscan {
            calls: RefCell::new(Vec::new()),
        };
        let ports = Ports {
            locator: &locator,
            detector: &detector,
            runner: &runner,
            changes: &changes,
            hasher: &noop,
            baselines: &baselines,
            spawner: &noop,
            statuses: &noop,
            slop: &slop,
        };

        ComputeBaseline::new(ports).run(&tree.0, "s-m9").unwrap();
        let calls = runner.calls.borrow();
        assert_eq!(
            calls.len(),
            1,
            "{label}: Node Polyscan baseline must run once, got: {calls:?}"
        );
        assert!(
            calls[0].last().map(String::as_str) == Some("."),
            "{label}: expected whole-project '.' Polyscan baseline covering app.js, got: {:?}",
            calls[0]
        );
    }
}

#[test]
fn parent_with_source_and_generated_only_child_excludes_child_generated_in_all_modes() {
    use std::cell::RefCell;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::check_session::CheckSession;
    use hookah_application::usecases::request::StopRequest;
    use hookah_application::usecases::slop::{AuditSlop, SlopRequest};

    struct RecordingPolyscan {
        calls: RefCell<Vec<Vec<String>>>,
    }
    impl CheckRunner for RecordingPolyscan {
        fn run(
            &self,
            spec: &CommandSpec,
            targets: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            self.calls.borrow_mut().push(spec.expand_args(targets));
            Ok(hookah_application::ports::ProcessOutput {
                exit_code: Some(0),
                stdout: r#"{"summary":{"health_score":100},"findings":[]}"#.into(),
                stderr: String::new(),
                timed_out: false,
                output_incomplete: false,
            })
        }
    }

    let tree = Tree::new("r3-m10-nested");
    tree.write("CMakeLists.txt", "project(parent)\n");
    tree.write("polyscan.toml", "[thresholds]\n");
    tree.write(
        ".hookah.toml",
        "[slop]\nmode = \"warn\"\n[slop.external]\nenabled = true\n",
    );
    let parent_a = tree.write("a.cpp", "int parent_fn() { return 0; }\n");
    tree.write("child/CMakeLists.txt", "project(child)\n");
    tree.write(
        "child/.hookah.toml",
        "[cpp]\nbuild_dir = \"generated/obj\"\n",
    );
    let child_gen = tree.write("child/generated/obj/a.cpp", "int gen_fn() { return 1; }\n");

    let exe = if cfg!(windows) {
        "polyscan.exe"
    } else {
        "polyscan"
    };
    let bin = tree.write(&format!("bin/{exe}"), "");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    drop(bin);
    let make_host = || {
        let dir = tree.0.join("bin").to_string_lossy().into_owned();
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| dir.clone())),
            windows: cfg!(windows),
        }
    };

    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        make_host(),
    );
    let slop = ConfiguredSlopAnalyzer::new(make_host());
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let locator = FsLocator::with_home(None);
    let changes = StaticChanges {
        files: vec![parent_a, child_gen],
    };
    let noop = NoopPorts;
    let runner = RecordingPolyscan {
        calls: RefCell::new(Vec::new()),
    };
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &runner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };

    // 1. Full audit
    AuditSlop::new(ports)
        .run(&SlopRequest {
            root: tree.0.clone(),
            ..SlopRequest::default()
        })
        .unwrap();
    // 2. Changed audit
    AuditSlop::new(ports)
        .run(&SlopRequest {
            root: tree.0.clone(),
            changed: true,
            ..SlopRequest::default()
        })
        .unwrap();
    // 3. Stop phase
    CheckSession::new(ports, 20).run(&StopRequest::new(&tree.0));
    // 4. Parent baseline
    ComputeBaseline::new(ports).run(&tree.0, "s-m10").unwrap();

    let calls = runner.calls.borrow();
    assert_eq!(
        calls.len(),
        4,
        "expected 4 polyscan calls (full, changed, stop, baseline), got: {calls:?}"
    );
    for (idx, argv) in calls.iter().enumerate() {
        assert!(
            argv.contains(&"a.cpp".to_owned()),
            "call {idx} missing parent a.cpp: {argv:?}"
        );
        assert!(
            !argv.iter().any(|arg| arg.contains("generated/obj")),
            "call {idx} leaked child generated/obj/a.cpp: {argv:?}"
        );
    }
}

#[test]
fn colocated_node_and_cmake_stop_runs_both_ecosystems_in_both_filename_orders() {
    use std::cell::RefCell;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::process::ProcessRunner;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_domain::light::CheckPolicy;

    let Some(clangxx) = [
        "/opt/homebrew/opt/llvm/bin/clang++",
        "/usr/local/opt/llvm/bin/clang++",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
    .or_else(|| {
        std::env::var_os("PATH").and_then(|pv| {
            std::env::split_paths(&pv)
                .map(|d| {
                    d.join(if cfg!(windows) {
                        "clang++.exe"
                    } else {
                        "clang++"
                    })
                })
                .find(|p| p.is_file())
        })
    }) else {
        return;
    };

    struct DispatchRunner {
        polyscan_calls: RefCell<Vec<Vec<String>>>,
        clang_calls: RefCell<Vec<Vec<String>>>,
    }
    impl CheckRunner for DispatchRunner {
        fn run(
            &self,
            spec: &CommandSpec,
            targets: &[String],
        ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
            let args = spec.expand_args(targets);
            if spec.program.contains("polyscan") {
                self.polyscan_calls.borrow_mut().push(args);
                return Ok(hookah_application::ports::ProcessOutput {
                    exit_code: Some(0),
                    stdout: r#"{"summary":{"health_score":100},"files":[]}"#.into(),
                    stderr: String::new(),
                    timed_out: false,
                    output_incomplete: false,
                });
            }
            self.clang_calls.borrow_mut().push(args);
            ProcessRunner.run(spec, targets)
        }
    }

    for (label, js_name) in [("first", "a.js"), ("last", "z.js")] {
        let tree = Tree::new(&format!("r4-b4-{label}"));
        tree.write("package.json", "{ \"name\": \"mixed\" }\n");
        tree.write("CMakeLists.txt", "project(mixed LANGUAGES CXX)\n");
        tree.write("polyscan.toml", "[thresholds]\n");
        tree.write(
            ".hookah.toml",
            concat!(
                "[cpp]\n",
                "typecheck = \"clang\"\n",
                "[slop]\n",
                "mode = \"warn\"\n",
                "[slop.external]\n",
                "enabled = true\n",
                "engines = [\"polyscan\"]\n",
            ),
        );
        let js_file = tree.write(js_name, "export function ok() { return 1; }\n");
        let cpp_file = tree.write("t.cpp", "int n = missing;\n");
        tree.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": tree.0.to_string_lossy(),
                "file": cpp_file.to_string_lossy(),
                "arguments": [clangxx.to_string_lossy(), "-c", cpp_file.to_string_lossy()]
            }])
            .to_string(),
        );
        let _ = tree.bin("polyscan");
        let bin_dir = tree.0.join("bin");
        let llvm_dir = clangxx.parent().unwrap().to_path_buf();
        let combined_path = std::env::join_paths([bin_dir, llvm_dir])
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let make_host = || {
            let p = combined_path.clone();
            Host {
                var: Box::new(move |k| (k == "PATH").then(|| p.clone())),
                windows: cfg!(windows),
            }
        };

        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            make_host(),
        );
        let slop = ConfiguredSlopAnalyzer::new(make_host());
        let locator = FsLocator::with_home(None);
        let changes = StaticChanges {
            files: vec![js_file, cpp_file],
        };
        let noop = NoopPorts;
        let runner = DispatchRunner {
            polyscan_calls: RefCell::new(Vec::new()),
            clang_calls: RefCell::new(Vec::new()),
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

        let run = CheckSession::new(ports, 20)
            .run_detailed(&StopRequest::new(&tree.0), &CheckPolicy::strict());

        assert!(
            matches!(
                run.outcome.verdict,
                Verdict::Fail(ref rep) if rep.findings().iter().any(|f| {
                    f.location.path == Path::new("t.cpp")
                        && f.location.line == Some(1)
                        && f.message.contains("missing")
                })
            ),
            "R4-B4 ({js_name}): expected t.cpp:1 missing finding in strict stop, got: {run:?}"
        );
        let clang_calls = runner.clang_calls.borrow();
        assert_eq!(
            clang_calls.len(),
            1,
            "R4-B4 ({js_name}): clang must run once for t.cpp only: {clang_calls:?}"
        );
        assert!(
            !clang_calls[0].iter().any(|a| a.contains(js_name)),
            "R4-B4 ({js_name}): clang must not inspect {js_name}: {clang_calls:?}"
        );
        let poly_args: Vec<String> = runner
            .polyscan_calls
            .borrow()
            .iter()
            .flatten()
            .cloned()
            .collect();
        assert!(
            poly_args.iter().any(|a| a == js_name),
            "R4-B4 ({js_name}): Polyscan must cover {js_name}: {poly_args:?}"
        );
        assert!(
            poly_args.iter().any(|a| a == "t.cpp"),
            "R4-B4 ({js_name}): Polyscan must cover t.cpp: {poly_args:?}"
        );
    }
}

#[test]
fn polyscan_ownership_matches_fs_locator_for_standalone_child_and_build_fragments() {
    use std::cell::RefCell;

    use hookah_adapters::config::env::Host;
    use hookah_adapters::ecosystems::cache::CacheConfig;
    use hookah_adapters::slop::ConfiguredSlopAnalyzer;
    use hookah_adapters::store::baseline::FileBaselineStore;
    use hookah_application::usecases::baseline::ComputeBaseline;
    use hookah_application::usecases::slop::{AuditSlop, SlopRequest};

    struct RecordingPolyscan {
        calls: RefCell<Vec<Vec<String>>>,
    }
    impl CheckRunner for RecordingPolyscan {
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
                output_incomplete: false,
            })
        }
    }

    let run_four_modes = |tree: &Tree, changed_files: Vec<PathBuf>| -> Vec<Vec<String>> {
        let _ = tree.bin("polyscan");
        let make_host = || {
            let dir = tree.0.join("bin").to_string_lossy().into_owned();
            Host {
                var: Box::new(move |k| (k == "PATH").then(|| dir.clone())),
                windows: cfg!(windows),
            }
        };
        let detector = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            make_host(),
        );
        let slop = ConfiguredSlopAnalyzer::new(make_host());
        let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
        let locator = FsLocator::with_home(None);
        let changes = StaticChanges {
            files: changed_files,
        };
        let noop = NoopPorts;
        let runner = RecordingPolyscan {
            calls: RefCell::new(Vec::new()),
        };
        let ports = Ports {
            locator: &locator,
            detector: &detector,
            runner: &runner,
            changes: &changes,
            hasher: &noop,
            baselines: &baselines,
            spawner: &noop,
            statuses: &noop,
            slop: &slop,
        };
        AuditSlop::new(ports)
            .run(&SlopRequest {
                root: tree.0.clone(),
                ..SlopRequest::default()
            })
            .unwrap();
        AuditSlop::new(ports)
            .run(&SlopRequest {
                root: tree.0.clone(),
                changed: true,
                ..SlopRequest::default()
            })
            .unwrap();
        CheckSession::new(ports, 20).run(&StopRequest::new(&tree.0));
        ComputeBaseline::new(ports).run(&tree.0, "s-r4-m8").unwrap();
        runner.calls.into_inner()
    };

    // Counterexample 1: standalone child/.hookah.toml with [cpp] build_dir = "generated/obj" (no CMakeLists.txt).
    let standalone = Tree::new("r4-m8-standalone");
    standalone.write("CMakeLists.txt", "project(parent)\n");
    standalone.write("polyscan.toml", "[thresholds]\n");
    standalone.write(
        ".hookah.toml",
        "[slop]\nmode = \"warn\"\n[slop.external]\nenabled = true\nengines = [\"polyscan\"]\n",
    );
    let parent_a = standalone.write("a.cpp", "int a() { return 1; }\n");
    standalone.write(
        "child/.hookah.toml",
        "[cpp]\nbuild_dir = \"generated/obj\"\n",
    );
    let child_gen = standalone.write("child/generated/obj/a.cpp", "int g() { return 2; }\n");
    let standalone_calls = run_four_modes(&standalone, vec![parent_a, child_gen]);
    assert_eq!(
        standalone_calls.len(),
        4,
        "standalone: {standalone_calls:?}"
    );
    for (idx, argv) in standalone_calls.iter().enumerate() {
        assert!(
            argv.contains(&"a.cpp".to_owned()),
            "R4-M8 standalone call {idx} missing a.cpp: {argv:?}"
        );
        assert!(
            !argv.iter().any(|arg| arg.contains("generated/obj")),
            "R4-M8 standalone call {idx} leaked child/generated/obj/a.cpp: {argv:?}"
        );
    }

    // Counterexample 2: child CMakeLists.txt fragment (add_library only) and meson.build fragment.
    let fragments = Tree::new("r4-m8-fragments");
    fragments.write("CMakeLists.txt", "project(parent)\n");
    fragments.write("polyscan.toml", "[thresholds]\n");
    fragments.write(
        ".hookah.toml",
        "[slop]\nmode = \"warn\"\n[slop.external]\nenabled = true\nengines = [\"polyscan\"]\n",
    );
    let frag_a = fragments.write("a.cpp", "int a() { return 1; }\n");
    fragments.write("sub_cmake/CMakeLists.txt", "add_library(b b.cpp)\n");
    let frag_b = fragments.write("sub_cmake/b.cpp", "int b() { return 2; }\n");
    fragments.write("sub_meson/meson.build", "executable('c', 'c.cpp')\n");
    let frag_c = fragments.write("sub_meson/c.cpp", "int c() { return 3; }\n");
    let frag_calls = run_four_modes(&fragments, vec![frag_a, frag_b, frag_c]);
    assert_eq!(frag_calls.len(), 4, "fragments: {frag_calls:?}");
    for (idx, argv) in frag_calls.iter().enumerate() {
        let norm: Vec<String> = argv.iter().map(|s| s.replace('\\', "/")).collect();
        for expected in ["a.cpp", "sub_cmake/b.cpp", "sub_meson/c.cpp"] {
            assert!(
                norm.contains(&expected.to_owned()),
                "R4-M8 fragment call {idx} omitted {expected}: {norm:?}"
            );
        }
    }
}
