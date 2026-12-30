//! C++ baseline coverage, deduplication, and 32/33-TU boundary tests.

pub(crate) mod tidy_leak;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

use hookah_adapters::config::env::Host;
use hookah_adapters::ecosystems::Ecosystems;
use hookah_adapters::ecosystems::cache::CacheConfig;
use hookah_adapters::fs::FsLocator;
use hookah_adapters::slop::ConfiguredSlopAnalyzer;
use hookah_adapters::store::baseline::FileBaselineStore;
use hookah_application::error::PortError;
use hookah_application::ports::{BaselineState, BaselineStore, CheckRunner, Ports};
use hookah_application::usecases::baseline::ComputeBaseline;
use hookah_application::usecases::check_edit::CheckEdit;
use hookah_application::usecases::check_session::CheckSession;
use hookah_application::usecases::request::{EditRequest, Outcome, StopRequest};
use hookah_domain::toolchain::{CheckKind, CommandSpec};
use hookah_domain::verdict::Verdict;

use super::{NoopPorts, SingleLineChanges, Tree};

struct KeyedTidyRunner {
    responses: BTreeMap<String, String>,
    calls: RefCell<Vec<Vec<String>>>,
}

impl KeyedTidyRunner {
    fn new(responses: BTreeMap<String, String>) -> Self {
        Self {
            responses,
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl CheckRunner for KeyedTidyRunner {
    fn run(
        &self,
        spec: &CommandSpec,
        targets: &[String],
    ) -> Result<hookah_application::ports::ProcessOutput, PortError> {
        let args = spec.expand_args(targets);
        let key = args.last().map(String::as_str).unwrap_or("");
        let stdout = self.responses.get(key).cloned().unwrap_or_default();
        self.calls.borrow_mut().push(args);
        Ok(hookah_application::ports::ProcessOutput {
            exit_code: Some(0),
            stdout,
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        })
    }
}

fn build_tu_baseline_project(label: &str, tu_count: usize, compiler: &str) -> Tree {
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
            "arguments": [compiler, "-I", inc.to_string_lossy(), f.to_string_lossy()]
        }));
    }
    tree.write(
        "build/compile_commands.json",
        &serde_json::Value::Array(entries).to_string(),
    );
    tree
}

pub(crate) fn require_live_clangxx() -> PathBuf {
    let exe = if cfg!(windows) {
        "clang++.exe"
    } else {
        "clang++"
    };
    std::env::var_os("PATH")
        .and_then(|pv| {
            std::env::split_paths(&pv)
                .map(|d| d.join(exe))
                .find(|p| p.is_file())
        })
        .expect("requires live C/C++ host tool clang++ on PATH")
}

pub(crate) struct BaselineEnv {
    pub(crate) detector: Ecosystems,
    pub(crate) slop: ConfiguredSlopAnalyzer,
    pub(crate) baselines: FileBaselineStore,
    pub(crate) locator: FsLocator,
    pub(crate) noop: NoopPorts,
}

impl BaselineEnv {
    pub(crate) fn new(tree: &Tree, path_env: String) -> Self {
        Self {
            detector: Ecosystems::with_cache_and_host(
                CacheConfig::from_lookup(|_| Some("1".into())),
                Host {
                    var: Box::new(move |k| (k == "PATH").then(|| path_env.clone())),
                    windows: cfg!(windows),
                },
            ),
            slop: ConfiguredSlopAnalyzer::new(Host {
                var: Box::new(|_| None),
                windows: cfg!(windows),
            }),
            baselines: FileBaselineStore::in_dir(tree.0.join(".cache")),
            locator: FsLocator::with_home(None),
            noop: NoopPorts,
        }
    }

    pub(crate) fn ports<'a>(
        &'a self,
        runner: &'a dyn CheckRunner,
        changes: &'a dyn hookah_application::ports::ChangeSource,
    ) -> Ports<'a> {
        Ports {
            locator: &self.locator,
            detector: &self.detector,
            runner,
            changes,
            hasher: &self.noop,
            baselines: &self.baselines,
            spawner: &self.noop,
            statuses: &self.noop,
            slop: &self.slop,
        }
    }
}

struct TuBaselineFixture {
    tree: Tree,
    tu_count: usize,
    env: BaselineEnv,
    f0: PathBuf,
    h0: PathBuf,
}

impl TuBaselineFixture {
    fn new(label: &str, tu_count: usize, live_clangxx: bool) -> Self {
        let (compiler, path_env) = if live_clangxx {
            let clangxx = require_live_clangxx();
            let dir = clangxx.parent().unwrap().to_path_buf();
            (clangxx.to_string_lossy().into_owned(), Some(dir))
        } else {
            ("clang++".into(), None)
        };
        let tree = build_tu_baseline_project(label, tu_count, &compiler);
        let joined_path = match path_env {
            Some(dir) => std::env::join_paths([tree.0.join("bin"), dir])
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            None => tree.0.join("bin").to_string_lossy().into_owned(),
        };
        let env = BaselineEnv::new(&tree, joined_path);
        let f0 = tree.0.join("src/f0.cpp");
        let h0 = tree.0.join("include/f0.hpp");
        Self {
            tree,
            tu_count,
            env,
            f0,
            h0,
        }
    }

    fn build_responses(&self, extra_header_line: Option<u32>) -> BTreeMap<String, String> {
        let mut responses = BTreeMap::new();
        for i in 0..self.tu_count {
            let tu = self.tree.0.join(format!("src/f{i}.cpp"));
            let tu_key = tu.to_string_lossy().into_owned();
            let mut stdout = format!(
                "{tu_key}:10:5: warning: use nullptr [modernize-use-nullptr]\n\
                 {}:10:5: warning: use nullptr [modernize-use-nullptr]\n",
                self.h0.display()
            );
            if let Some(line) = extra_header_line {
                stdout.push_str(&format!(
                    "{}:{line}:5: warning: use nullptr [modernize-use-nullptr]\n",
                    self.h0.display()
                ));
            }
            responses.insert(tu_key, stdout);
        }
        responses
    }

    fn runner(&self, extra_header_line: Option<u32>) -> KeyedTidyRunner {
        KeyedTidyRunner::new(self.build_responses(extra_header_line))
    }

    fn compute_claimed_baseline(&self, session: &str) {
        let runner = self.runner(None);
        let changes = SingleLineChanges {
            files: vec![self.f0.clone()],
            line: 1,
        };
        self.env.baselines.begin(&self.tree.0, session).unwrap();
        let claim = self
            .env
            .baselines
            .claim(&self.tree.0, session)
            .unwrap()
            .unwrap();
        ComputeBaseline::new(self.env.ports(&runner, &changes))
            .run_claimed(&self.tree.0, session, Some(&claim.generation))
            .unwrap();
    }

    fn compute_baseline(&self, session: &str) {
        let runner = self.runner(None);
        let changes = SingleLineChanges {
            files: vec![self.f0.clone(), self.h0.clone()],
            line: 1,
        };
        ComputeBaseline::new(self.env.ports(&runner, &changes))
            .run(&self.tree.0, session)
            .unwrap();
    }

    fn run_edit(&self, session: &str) -> Outcome {
        let runner = self.runner(None);
        let changes = SingleLineChanges {
            files: vec![self.f0.clone()],
            line: 1,
        };
        CheckEdit::new(self.env.ports(&runner, &changes), 20)
            .run(&EditRequest::new(&self.f0, &self.tree.0).with_session(Some(session.into())))
    }

    fn run_stop(&self, session: &str, extra_header_line: Option<u32>) -> (Outcome, usize) {
        let runner = self.runner(extra_header_line);
        let changes = SingleLineChanges {
            files: vec![self.f0.clone(), self.h0.clone()],
            line: 1,
        };
        let outcome = CheckSession::new(self.env.ports(&runner, &changes), 20)
            .run(&StopRequest::new(&self.tree.0).with_session(Some(session.into())));
        let calls = runner.calls.borrow().len();
        (outcome, calls)
    }
}

#[test]
fn baseline_at_33_tus_skips_clang_tidy_and_keeps_slop_snapshot() {
    let fx = TuBaselineFixture::new("tu-33-cov", 33, false);

    fx.compute_claimed_baseline("s33");

    let BaselineState::Ready(base) = fx.env.baselines.state(&fx.tree.0, "s33") else {
        panic!("expected ready baseline with slop snapshot at 33 TUs");
    };
    assert!(!base.covers_kind(CheckKind::Lint));
    assert!(base.slop().is_some());
}

#[test]
fn edit_after_33_tu_baseline_uses_changed_lines_and_passes_clean_line() {
    let fx = TuBaselineFixture::new("tu-33-edit", 33, false);
    fx.compute_claimed_baseline("s33");

    let edit = fx.run_edit("s33");

    assert_eq!(edit.verdict, Verdict::Pass);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_baseline_at_32_tus_covers_lint() {
    let fx = TuBaselineFixture::new("tu-32-cov", 32, true);

    fx.compute_baseline("s32");

    let BaselineState::Ready(base) = fx.env.baselines.state(&fx.tree.0, "s32") else {
        panic!("expected ready baseline at 32 TUs");
    };
    assert!(base.covers_kind(CheckKind::Lint));
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_stop_at_32_tus_dedups_source_and_header_against_baseline() {
    let fx = TuBaselineFixture::new("tu-32-dedup", 32, true);
    fx.compute_baseline("s32");

    let (stop_clean, call_count) = fx.run_stop("s32", None);

    assert_eq!(call_count, 1);
    assert_eq!(stop_clean.verdict, Verdict::Pass);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_stop_at_32_tus_reports_new_header_warning_beyond_baseline() {
    let fx = TuBaselineFixture::new("tu-32-new", 32, true);
    fx.compute_baseline("s32");

    let (stop_new, _) = fx.run_stop("s32", Some(15));

    assert!(matches!(
        stop_new.verdict,
        Verdict::Fail(ref report)
            if report.findings().len() == 1 && report.findings()[0].location.line == Some(15)
    ));
}
