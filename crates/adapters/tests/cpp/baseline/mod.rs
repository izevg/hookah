//! C++ baseline coverage, deduplication, and 32/33-TU boundary tests.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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
use hookah_application::usecases::request::{EditRequest, StopRequest};
use hookah_domain::toolchain::{CheckKind, CommandSpec};
use hookah_domain::verdict::Verdict;

use super::{NoopPorts, SingleLineChanges, Tree};

struct KeyedTidyRunner {
    responses: BTreeMap<String, String>,
    calls: RefCell<Vec<Vec<String>>>,
}

impl KeyedTidyRunner {
    fn for_tu_range(
        tree: &Tree,
        tu_count: usize,
        header: &Path,
        extra_header_line: Option<u32>,
    ) -> Self {
        let mut responses = BTreeMap::new();
        for i in 0..tu_count {
            let tu = tree.0.join(format!("src/f{i}.cpp"));
            let tu_key = tu.to_string_lossy().into_owned();
            let mut stdout = format!(
                "{tu_key}:10:5: warning: use nullptr [modernize-use-nullptr]\n\
                 {}:10:5: warning: use nullptr [modernize-use-nullptr]\n",
                header.display()
            );
            if let Some(line) = extra_header_line {
                stdout.push_str(&format!(
                    "{}:{line}:5: warning: use nullptr [modernize-use-nullptr]\n",
                    header.display()
                ));
            }
            responses.insert(tu_key, stdout);
        }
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

fn setup_33_tu_harness(
    label: &str,
) -> (
    Tree,
    Ecosystems,
    ConfiguredSlopAnalyzer,
    FileBaselineStore,
    PathBuf,
    KeyedTidyRunner,
) {
    let tree = build_tu_baseline_project(label, 33, "clang++");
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
    let f0 = tree.0.join("src/f0.cpp");
    let h0 = tree.0.join("include/f0.hpp");
    let runner = KeyedTidyRunner::for_tu_range(&tree, 33, &h0, None);
    (tree, detector, slop, baselines, f0, runner)
}

fn setup_32_tu_harness(
    label: &str,
) -> (
    Tree,
    Ecosystems,
    ConfiguredSlopAnalyzer,
    FileBaselineStore,
    PathBuf,
    PathBuf,
) {
    let clangxx = require_live_clangxx();
    let tree = build_tu_baseline_project(label, 32, &clangxx.to_string_lossy());
    let joined_path =
        std::env::join_paths([tree.0.join("bin"), clangxx.parent().unwrap().to_path_buf()])
            .unwrap()
            .to_string_lossy()
            .into_owned();
    let detector = Ecosystems::with_cache_and_host(
        CacheConfig::from_lookup(|_| Some("1".into())),
        Host {
            var: Box::new(move |k| (k == "PATH").then(|| joined_path.clone())),
            windows: cfg!(windows),
        },
    );
    let slop = ConfiguredSlopAnalyzer::new(Host {
        var: Box::new(|_| None),
        windows: cfg!(windows),
    });
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let f0 = tree.0.join("src/f0.cpp");
    let h0 = tree.0.join("include/f0.hpp");
    (tree, detector, slop, baselines, f0, h0)
}

#[test]
fn baseline_at_33_tus_skips_clang_tidy_and_keeps_slop_snapshot() {
    let (tree, detector, slop, baselines, f0, runner) = setup_33_tu_harness("tu-33-cov");
    let locator = FsLocator::with_home(None);
    let changes = SingleLineChanges {
        files: vec![f0],
        line: 1,
    };
    let noop = NoopPorts;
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
    baselines.begin(&tree.0, "s33").unwrap();
    let claim = baselines.claim(&tree.0, "s33").unwrap().unwrap();

    ComputeBaseline::new(ports)
        .run_claimed(&tree.0, "s33", Some(&claim.generation))
        .unwrap();

    let BaselineState::Ready(base) = baselines.state(&tree.0, "s33") else {
        panic!("expected ready baseline with slop snapshot at 33 TUs");
    };
    assert!(!base.covers_kind(CheckKind::Lint));
    assert!(base.slop().is_some());
}

#[test]
fn edit_after_33_tu_baseline_uses_changed_lines_and_passes_clean_line() {
    let (tree, detector, slop, baselines, f0, runner) = setup_33_tu_harness("tu-33-edit");
    let locator = FsLocator::with_home(None);
    let changes = SingleLineChanges {
        files: vec![f0.clone()],
        line: 1,
    };
    let noop = NoopPorts;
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
    baselines.begin(&tree.0, "s33").unwrap();
    let claim = baselines.claim(&tree.0, "s33").unwrap().unwrap();
    ComputeBaseline::new(ports)
        .run_claimed(&tree.0, "s33", Some(&claim.generation))
        .unwrap();

    let edit = CheckEdit::new(ports, 20)
        .run(&EditRequest::new(&f0, &tree.0).with_session(Some("s33".into())));

    assert_eq!(edit.verdict, Verdict::Pass);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_baseline_at_32_tus_covers_lint() {
    let (tree, detector, slop, baselines, f0, h0) = setup_32_tu_harness("tu-32-cov");
    let locator = FsLocator::with_home(None);
    let changes = SingleLineChanges {
        files: vec![f0, h0.clone()],
        line: 1,
    };
    let noop = NoopPorts;
    let runner = KeyedTidyRunner::for_tu_range(&tree, 32, &h0, None);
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

    ComputeBaseline::new(ports).run(&tree.0, "s32").unwrap();

    let BaselineState::Ready(base) = baselines.state(&tree.0, "s32") else {
        panic!("expected ready baseline at 32 TUs");
    };
    assert!(base.covers_kind(CheckKind::Lint));
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_stop_at_32_tus_dedups_source_and_header_against_baseline() {
    let (tree, detector, slop, baselines, f0, h0) = setup_32_tu_harness("tu-32-dedup");
    let locator = FsLocator::with_home(None);
    let changes = SingleLineChanges {
        files: vec![f0, h0.clone()],
        line: 1,
    };
    let noop = NoopPorts;
    let base_runner = KeyedTidyRunner::for_tu_range(&tree, 32, &h0, None);
    let base_ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &base_runner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };
    ComputeBaseline::new(base_ports)
        .run(&tree.0, "s32")
        .unwrap();

    let stop_runner = KeyedTidyRunner::for_tu_range(&tree, 32, &h0, None);
    let stop_ports = Ports {
        runner: &stop_runner,
        ..base_ports
    };
    let stop_clean = CheckSession::new(stop_ports, 20)
        .run(&StopRequest::new(&tree.0).with_session(Some("s32".into())));

    assert_eq!(stop_runner.calls.borrow().len(), 1);
    assert_eq!(stop_clean.verdict, Verdict::Pass);
}

#[test]
#[ignore = "requires live C/C++ host tools"]
fn real_stop_at_32_tus_reports_new_header_warning_beyond_baseline() {
    let (tree, detector, slop, baselines, f0, h0) = setup_32_tu_harness("tu-32-new");
    let locator = FsLocator::with_home(None);
    let changes = SingleLineChanges {
        files: vec![f0, h0.clone()],
        line: 1,
    };
    let noop = NoopPorts;
    let base_runner = KeyedTidyRunner::for_tu_range(&tree, 32, &h0, None);
    let base_ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &base_runner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };
    ComputeBaseline::new(base_ports)
        .run(&tree.0, "s32")
        .unwrap();

    let new_runner = KeyedTidyRunner::for_tu_range(&tree, 32, &h0, Some(15));
    let new_ports = Ports {
        runner: &new_runner,
        ..base_ports
    };
    let stop_new = CheckSession::new(new_ports, 20)
        .run(&StopRequest::new(&tree.0).with_session(Some("s32".into())));

    assert!(matches!(
        stop_new.verdict,
        Verdict::Fail(ref report)
            if report.findings().len() == 1 && report.findings()[0].location.line == Some(15)
    ));
}
