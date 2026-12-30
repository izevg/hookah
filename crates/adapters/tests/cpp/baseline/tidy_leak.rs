//! Isolated child-process leak verification for temporary normalized `compile_commands.json`
//! directories allocated during partial `clang-tidy` baseline specialization (B7 & B8).

use std::cell::RefCell;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hookah_adapters::ecosystems::Ecosystems;
use hookah_adapters::ecosystems::cache::CacheConfig;
use hookah_adapters::fs::FsLocator;
use hookah_adapters::process::ProcessRunner;
use hookah_adapters::store::baseline::FileBaselineStore;
use hookah_adapters::store::cache_dir::project_cache_dir;
use hookah_application::ports::{BaselineState, BaselineStore, Ports};
use hookah_application::usecases::baseline::ComputeBaseline;
use hookah_domain::toolchain::CheckKind;

use super::super::compilation::{llvm_host_path, require_llvm_bin};
use super::super::{NoopPorts, StaticChanges, Tree};

const PARTIAL_BASELINE_CACHE_ENV: &str = "HOOKAH_TEST_PARTIAL_BASELINE_ISOLATED_CACHE";
const PARTIAL_BASELINE_MARKER_ENV: &str = "HOOKAH_TEST_PARTIAL_BASELINE_MARKER";
const PARTIAL_BASELINE_SENTINEL: &str = "completed-ok";

#[derive(Debug, Clone)]
struct TidyCleanupObservation {
    p_dir: Option<PathBuf>,
    pre_cleanup_db: Option<Result<String, ErrorKind>>,
    post_cleanup_meta: Option<Result<(), ErrorKind>>,
}

struct PassiveTidySpecObserver {
    inner: Ecosystems,
    specializations: RefCell<Vec<(Vec<Option<PathBuf>>, usize)>>,
    cleanups: RefCell<Vec<TidyCleanupObservation>>,
}

fn extract_p_dir_arg(args: &[String]) -> Option<PathBuf> {
    args.windows(2)
        .find(|pair| pair[0] == "-p")
        .map(|pair| PathBuf::from(&pair[1]))
}

impl hookah_application::ports::ToolchainDetector for PassiveTidySpecObserver {
    fn detect(
        &self,
        project: &hookah_domain::project::Project,
    ) -> Result<hookah_domain::toolchain::Toolchain, hookah_application::error::PortError> {
        self.inner.detect(project)
    }

    fn classify(
        &self,
        project: &hookah_domain::project::Project,
        file: &Path,
        changed: &hookah_domain::session::ChangedLines,
    ) -> hookah_domain::session::FileRole {
        self.inner.classify(project, file, changed)
    }

    fn select_tests(
        &self,
        p: &hookah_domain::project::Project,
        c: &[PathBuf],
    ) -> Result<hookah_domain::toolchain::TestSelection, hookah_application::error::PortError> {
        self.inner.select_tests(p, c)
    }

    fn select_mutants(
        &self,
        p: &hookah_domain::project::Project,
        t: &[PathBuf],
        s: &[PathBuf],
    ) -> hookah_domain::toolchain::MutationSelection {
        self.inner.select_mutants(p, t, s)
    }

    fn baseline_targets_with_coverage(
        &self,
        p: &hookah_domain::project::Project,
        tool: &hookah_domain::toolchain::Tool,
    ) -> hookah_application::ports::BaselineTargets {
        self.inner.baseline_targets_with_coverage(p, tool)
    }

    fn specialize_with_coverage(
        &self,
        p: &hookah_domain::project::Project,
        tool: &hookah_domain::toolchain::Tool,
        targets: &[String],
    ) -> hookah_domain::toolchain::Specialization {
        let spec = self.inner.specialize_with_coverage(p, tool, targets);
        let p_dirs = spec
            .commands
            .iter()
            .map(|item| extract_p_dir_arg(&item.tool.command.expand_args(&item.covered)))
            .collect();
        self.specializations
            .borrow_mut()
            .push((p_dirs, spec.skipped.len()));
        spec
    }

    fn cleanup_tool(
        &self,
        p: &hookah_domain::project::Project,
        tool: &hookah_domain::toolchain::Tool,
    ) {
        let p_dir = extract_p_dir_arg(&tool.command.expand_args(&[]));
        let pre_cleanup_db = p_dir.as_ref().map(|dir| {
            std::fs::read_to_string(dir.join("compile_commands.json")).map_err(|e| e.kind())
        });
        self.inner.cleanup_tool(p, tool);
        let post_cleanup_meta = p_dir
            .as_ref()
            .map(|dir| std::fs::metadata(dir).map(|_| ()).map_err(|e| e.kind()));
        self.cleanups.borrow_mut().push(TidyCleanupObservation {
            p_dir,
            pre_cleanup_db,
            post_cleanup_meta,
        });
    }

    fn parse(
        &self,
        p: &hookah_domain::project::Project,
        tool: &hookah_domain::toolchain::Tool,
        out: &hookah_application::ports::ProcessOutput,
    ) -> Result<Vec<hookah_domain::finding::Finding>, hookah_application::error::PortError> {
        self.inner.parse(p, tool, out)
    }
}

struct ChildObservations {
    cache_dir: PathBuf,
    cache_inside_isolated: bool,
    ready_uncovered_lint: bool,
    specs: Vec<(Vec<Option<PathBuf>>, usize)>,
    cleanups: Vec<TidyCleanupObservation>,
    spec_p_dir: Option<PathBuf>,
    matching_cleanup: Option<TidyCleanupObservation>,
    pre_cleanup_json: Option<serde_json::Value>,
    leaked: Vec<String>,
}

fn setup_partial_baseline_tree() -> (Tree, PathBuf, PathBuf) {
    let tree = Tree::new("r3-n1-leak");
    tree.write("CMakeLists.txt", "project(n1)\n");
    tree.write(".clang-tidy", "Checks: '-*,modernize-use-nullptr'\n");
    tree.write(".hookah.toml", "[slop]\nmode = \"warn\"\n");
    let a = tree.write("a.cpp", "int ok() { return 0; }\n");
    let b = tree.write("b.cpp", "int other() { return 1; }\n");
    tree.write(
        "compile_commands.json",
        &serde_json::json!([
            {"directory": ".", "file": "a.cpp", "arguments": ["clang++", "-c", "a.cpp"]},
            {"directory": ".", "file": "b.cpp", "arguments": ["clang++", "-c", "a.cpp"]}
        ])
        .to_string(),
    );
    (tree, a, b)
}

fn collect_partial_baseline_observations(isolated_root: &Path) -> ChildObservations {
    let tidy_bin = require_llvm_bin("clang-tidy");
    let (tree, a, b) = setup_partial_baseline_tree();
    let cache_dir = project_cache_dir(&tree.0)
        .expect("isolated HOOKAH_CACHE_DIR must create writable project cache dir");
    let cache_inside_isolated = cache_dir.starts_with(isolated_root);
    let detector = PassiveTidySpecObserver {
        inner: Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            llvm_host_path(&tidy_bin),
        ),
        specializations: RefCell::new(Vec::new()),
        cleanups: RefCell::new(Vec::new()),
    };
    let locator = FsLocator::with_home(None);
    let baselines = FileBaselineStore::in_dir(tree.0.join(".cache"));
    let changes = StaticChanges { files: vec![a, b] };
    let noop = NoopPorts;
    let slop = hookah_adapters::slop::ConfiguredSlopAnalyzer::new(llvm_host_path(&tidy_bin));
    let ports = Ports {
        locator: &locator,
        detector: &detector,
        runner: &ProcessRunner,
        changes: &changes,
        hasher: &noop,
        baselines: &baselines,
        spawner: &noop,
        statuses: &noop,
        slop: &slop,
    };

    ComputeBaseline::new(ports).run(&tree.0, "s-n1").unwrap();
    let state = baselines.state(&tree.0, "s-n1");
    let specs = detector.specializations.borrow().clone();
    let cleanups = detector.cleanups.borrow().clone();
    let leaked: Vec<String> = std::fs::read_dir(&cache_dir)
        .expect("project cache dir must be readable after partial baseline")
        .map(|entry| {
            entry
                .expect("project cache dir entry must be readable")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with("tidy-db-"))
        .collect();
    let spec_p_dir = specs
        .iter()
        .filter(|(_, skipped)| *skipped > 0)
        .flat_map(|(dirs, _)| dirs.iter().flatten())
        .find(|dir| {
            dir.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("tidy-db-"))
        })
        .cloned();
    let matching_cleanup = spec_p_dir
        .as_ref()
        .and_then(|dir| cleanups.iter().find(|obs| obs.p_dir.as_ref() == Some(dir)))
        .cloned();
    let pre_cleanup_json = matching_cleanup
        .as_ref()
        .and_then(|obs| obs.pre_cleanup_db.as_ref())
        .and_then(|res| res.as_ref().ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
    let ready_uncovered_lint = matches!(
        &state,
        BaselineState::Ready(base) if !base.covers_kind(CheckKind::Lint)
    );
    ChildObservations {
        cache_dir,
        cache_inside_isolated,
        ready_uncovered_lint,
        specs,
        cleanups,
        spec_p_dir,
        matching_cleanup,
        pre_cleanup_json,
        leaked,
    }
}

fn run_partial_baseline_child(isolated_root: &Path, marker_path: &Path) {
    let obs = collect_partial_baseline_observations(isolated_root);

    assert!(
        obs.cache_inside_isolated,
        "project_cache_dir {} must reside inside isolated cache {}",
        obs.cache_dir.display(),
        isolated_root.display()
    );
    assert!(
        obs.ready_uncovered_lint,
        "expected ready baseline with uncovered Lint"
    );
    assert!(
        obs.spec_p_dir
            .as_ref()
            .is_some_and(|dir| dir.starts_with(&obs.cache_dir)),
        "expected partial specialization to allocate tidy-db-* under {}: {:?}",
        obs.cache_dir.display(),
        obs.specs
    );
    assert!(
        obs.matching_cleanup.is_some(),
        "expected cleanup_tool to receive exact specialized tidy-db-* dir {:?}: {:?}",
        obs.spec_p_dir,
        obs.cleanups
    );
    assert!(
        obs.pre_cleanup_json
            .as_ref()
            .and_then(serde_json::Value::as_array)
            .is_some_and(|rows| !rows.is_empty()),
        "expected readable non-empty JSON compile_commands.json before cleanup: {:?}",
        obs.matching_cleanup
    );
    assert_eq!(
        obs.matching_cleanup
            .as_ref()
            .and_then(|entry| entry.post_cleanup_meta),
        Some(Err(ErrorKind::NotFound)),
        "expected tidy-db-* dir to be removed immediately by cleanup_tool: {:?}",
        obs.matching_cleanup
    );
    assert!(
        obs.leaked.is_empty(),
        "leaked tidy-db-* cache dirs after partial baseline: {:?}",
        obs.leaked
    );
    std::fs::write(marker_path, PARTIAL_BASELINE_SENTINEL)
        .expect("write child completion sentinel");
}

pub(crate) fn run_partial_baseline_leak_check_isolated(test_module_path: &str) {
    if let (Some(isolated_root), Some(marker_path)) = (
        std::env::var_os(PARTIAL_BASELINE_CACHE_ENV).map(PathBuf::from),
        std::env::var_os(PARTIAL_BASELINE_MARKER_ENV).map(PathBuf::from),
    ) {
        run_partial_baseline_child(&isolated_root, &marker_path);
        return;
    }

    let _ = require_llvm_bin("clang-tidy");
    let isolated_tree = Tree::new("r3-n1-leak-cache");
    let isolated_cache = isolated_tree.0.join("cache");
    let marker_path = isolated_tree.0.join("child-completed.marker");
    std::fs::create_dir_all(&isolated_cache).expect("create isolated cache root");
    let module_prefix = test_module_path
        .split_once("::")
        .map_or(test_module_path, |(_, rest)| rest);
    let exact_filter = format!(
        "{module_prefix}::partial_baseline_with_relative_directory_rows_leaks_zero_tidy_db_dirs"
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", &exact_filter])
        .env(PARTIAL_BASELINE_CACHE_ENV, &isolated_cache)
        .env(PARTIAL_BASELINE_MARKER_ENV, &marker_path)
        .env("HOOKAH_CACHE_DIR", &isolated_cache)
        .output()
        .expect("spawn isolated cache child test");
    let marker = std::fs::read_to_string(&marker_path).ok();

    assert!(
        output.status.success(),
        "isolated cache child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        marker.as_deref(),
        Some(PARTIAL_BASELINE_SENTINEL),
        "isolated cache child did not execute and complete its assertions:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
