use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use hookah_application::ports::ProcessOutput;
use hookah_domain::toolchain::CommandSpec;

use super::*;

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) build: PathBuf,
}

impl Fixture {
    pub(super) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "hookah-ninja-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let root = dunce::canonicalize(root).unwrap();
        let build = root.join("build");
        fs::create_dir(&build).unwrap();
        Self { root, build }
    }

    pub(super) fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.build.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    pub(super) fn snapshot(&self, manifest: &str) -> NinjaSnapshot {
        let path = self.write("build.ninja", manifest);
        NinjaSnapshot::load(&self.build, path).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub(super) struct ToolRunner(pub(super) Result<ProcessOutput, PortError>);

impl CheckRunner for ToolRunner {
    fn run(&self, _: &CommandSpec, _: &[String]) -> Result<ProcessOutput, PortError> {
        self.0.clone()
    }
}

pub(super) fn successful_output(stdout: &str) -> ProcessOutput {
    ProcessOutput {
        exit_code: Some(0),
        stdout: stdout.into(),
        stderr: String::new(),
        timed_out: false,
        output_incomplete: false,
    }
}

#[test]
fn snapshot_starts_with_current_fingerprint() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot("build app: LINK\n");

    assert!(snapshot.fingerprint_matches());
}

#[test]
fn fingerprint_detects_change_in_transitively_loaded_manifest() {
    let fixture = Fixture::new();
    fixture.write("first.ninja", "subninja nested/second.ninja\n");
    fixture.write("nested/second.ninja", "build app: LINK\n");
    let snapshot = fixture.snapshot("include first.ninja\n");
    fixture.write("nested/second.ninja", "build updated: LINK\n");

    assert!(!snapshot.fingerprint_matches());
}

#[test]
fn fingerprint_detects_a_dependency_log_created_after_loading() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot("build app: LINK\n");
    fixture.write(".ninja_deps", "new dependency log");

    assert!(!snapshot.fingerprint_matches());
}

#[test]
fn compdb_load_returns_the_compile_command_by_output() {
    let fixture = Fixture::new();
    let mut snapshot = fixture.snapshot("build main.o: CXX_COMPILER__ main.cpp\n");
    let runner = ToolRunner(Ok(successful_output(
        r#"[{"directory":"","command":"c++ -c main.cpp","output":"main.o"}]"#,
    )));

    let compdb = snapshot.ensure_compdb(&fixture.build, &runner).unwrap();

    assert_eq!(
        compdb,
        &HashMap::from([(
            "rel:main.o".into(),
            (fixture.build.clone(), "c++ -c main.cpp".into())
        )])
    );
}

#[test]
fn compdb_cache_reuses_the_loaded_database() {
    let fixture = Fixture::new();
    let mut snapshot = fixture.snapshot("build main.o: CXX_COMPILER__ main.cpp\n");
    let expected = HashMap::from([(
        "rel:main.o".into(),
        (fixture.build.clone(), "c++ -c main.cpp".into()),
    )]);
    snapshot.compdb = Some(expected.clone());
    let runner = ToolRunner(Err(PortError::new("Ninja is unavailable")));

    let compdb = snapshot.ensure_compdb(&fixture.build, &runner).unwrap();

    assert_eq!(compdb, &expected);
}

const ALIAS_CHAIN: &str = concat!(
    "build app: phony step1\n",
    "build step1: phony step2\n",
    "build step2: phony step3\n",
    "build step3: phony step4\n",
    "build step4: phony step5\n",
    "build step5: phony step6\n",
    "build step6: phony step7\n",
    "build step7: phony step8 limit\n",
    "build step8: phony too-deep\n",
    "build limit: LINK\n",
    "build too-deep: LINK\n",
);

#[test]
fn artifact_verification_rejects_output_beyond_alias_depth_limit() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(ALIAS_CHAIN);
    let mapped = fixture.build.join("too-deep");

    let error = verify_ninja_target_in_edges(
        &fixture.build,
        &snapshot.ninja_path,
        &snapshot.edges,
        "app",
        Some(&mapped),
        None,
    )
    .unwrap_err();

    assert!(error.message().contains("produces limit instead of"));
}

#[test]
fn root_outputs_stop_after_eight_alias_edges() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(ALIAS_CHAIN);

    let roots = collect_ninja_root_outputs(&snapshot, "app", None);

    assert_eq!(roots, BTreeSet::from(["rel:limit".into()]));
}

#[test]
fn alias_roots_seed_normalized_bare_and_qualified_names_at_depth_zero() {
    let (queue, visited) = seed_target_alias_key_queue("./app", Some("debug"));

    assert_eq!(
        queue,
        VecDeque::from([("rel:app".into(), 0), ("cfg:./app:debug".into(), 0)])
    );
    assert_eq!(
        visited,
        BTreeSet::from(["rel:app".into(), "cfg:./app:debug".into()])
    );
}

#[test]
fn executable_suffix_matching_works_in_either_direction_in_windows_mode() {
    assert!(ninja_edge_output_matches_node(
        "bin/app.exe",
        "bin/app",
        true
    ));
    assert!(ninja_edge_output_matches_node(
        "bin/app",
        "bin/app.exe",
        true
    ));
}

#[test]
fn executable_suffix_matching_rejects_unrelated_nodes_and_aliases() {
    assert!(!ninja_edge_output_matches_node(
        "bin/helper.exe",
        "bin/app",
        true
    ));
    assert!(!ninja_edge_output_matches_node(
        "app:debug.exe",
        "app:debug",
        true
    ));
    assert!(!ninja_edge_output_matches_node(
        "app:debug",
        "app:debug.exe",
        true
    ));
    assert!(!ninja_edge_output_matches_node(
        "bin/app.exe",
        "bin/app",
        false
    ));
}

const CONSUMER_GRAPH: &str = concat!(
    "build unrelated.o: CXX_COMPILER__ unrelated.cpp\n",
    "build main.o: CXX_COMPILER__ main.cpp\n",
    "build alias.o: phony main.o\n",
    "build lib.a: CXX_ARCHIVE | alias.o || unrelated.o\n",
    "build app.exe: CXX_LINKER__ lib.a\n",
    "build suite: phony app.exe\n",
);

fn suite_query(build: &Path) -> NinjaTargetQuery<'_> {
    NinjaTargetQuery {
        abs_build: build,
        target: "suite",
        configuration: None,
        explicit_exe: None,
        name: "suite test",
    }
}

#[test]
fn target_consumes_object_through_phony_and_archive_edges() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(CONSUMER_GRAPH);
    let objects = BTreeSet::from([fixture.build.join("main.o")]);

    let consumes = target_consumes_any_object(&suite_query(&fixture.build), &snapshot, &objects);

    assert!(consumes.unwrap());
}

#[test]
fn target_does_not_consume_order_only_object() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(CONSUMER_GRAPH);
    let objects = BTreeSet::from([fixture.build.join("unrelated.o")]);

    let consumes = target_consumes_any_object(&suite_query(&fixture.build), &snapshot, &objects);

    assert!(!consumes.unwrap());
}

#[test]
fn target_does_not_consume_objects_linked_into_an_order_only_library() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(
        "build main.o: CXX_COMPILER__ main.cpp\n\
         build helper.a: CXX_ARCHIVE main.o\n\
         build suite: CXX_LINKER__ || helper.a\n",
    );
    let objects = BTreeSet::from([fixture.build.join("main.o")]);

    let consumes = target_consumes_any_object(&suite_query(&fixture.build), &snapshot, &objects);

    assert!(!consumes.unwrap());
}

#[test]
fn phony_alias_does_not_produce_an_ambiguous_object() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(CONSUMER_GRAPH);
    let objects = BTreeSet::from([fixture.build.join("alias.o")]);

    let consumes = target_consumes_any_object(&suite_query(&fixture.build), &snapshot, &objects);

    assert!(!consumes.unwrap());
}

#[test]
fn consumer_seeds_index_data_flow_and_enqueue_real_objects_only() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(CONSUMER_GRAPH);
    let objects = BTreeSet::from([fixture.build.join("main.o"), fixture.build.join("alias.o")]);

    let (consumers, queue, visited) =
        seed_ninja_object_consumers(&fixture.build, &snapshot, &[1, 2, 3, 4, 5], &objects);

    assert_eq!(
        consumers,
        HashMap::from([
            ("rel:main.cpp".into(), vec![1]),
            ("rel:main.o".into(), vec![2]),
            ("rel:alias.o".into(), vec![3]),
            ("rel:lib.a".into(), vec![4]),
            ("rel:app.exe".into(), vec![5]),
        ])
    );
    assert_eq!(queue, VecDeque::from([1]));
    assert_eq!(visited, BTreeSet::from([1]));
}

#[test]
fn active_edges_follow_order_only_inputs_but_skip_unrelated_rules() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(&format!("{CONSUMER_GRAPH}build unused: CUSTOM_COMMAND\n"));

    let active = collect_active_ninja_edges(&suite_query(&fixture.build), &snapshot).unwrap();

    assert_eq!(active, [0, 1, 2, 3, 4, 5]);
}

#[test]
fn active_node_seeds_include_config_and_explicit_implicit_output() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(
        "build other.o: CXX_COMPILER__ other.cpp\n\
         build byproduct | bin/suite.exe: LINK\n\
         build bin/other.exe: LINK\n",
    );
    let mapped_exe = fixture.build.join("bin/suite.exe");
    let query = NinjaTargetQuery {
        configuration: Some("debug"),
        explicit_exe: Some(&mapped_exe),
        ..suite_query(&fixture.build)
    };

    let (queue, visited) = seed_active_ninja_nodes(&query, &snapshot);

    let expected = ["rel:suite", "cfg:suite:debug", "rel:bin/suite.exe"];
    assert_eq!(queue, VecDeque::from(expected.map(str::to_owned)));
    assert_eq!(visited, BTreeSet::from(expected.map(str::to_owned)));
}

#[test]
fn phony_outputs_are_not_executable_seeds() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot("build bin/suite.exe: phony app\n");
    let mapped_exe = fixture.build.join("bin/suite.exe");
    let query = NinjaTargetQuery {
        explicit_exe: Some(&mapped_exe),
        ..suite_query(&fixture.build)
    };

    let (queue, _) = seed_active_ninja_nodes(&query, &snapshot);

    assert_eq!(queue, VecDeque::from(["rel:suite".into()]));
}

fn expand_with_limit(snapshot: &NinjaSnapshot, indices: &[usize]) -> Result<(), PortError> {
    expand_active_producer_edges(
        snapshot,
        indices,
        ("suite test", 1),
        (
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
            &mut VecDeque::new(),
        ),
    )
}

#[test]
fn active_edge_limit_allows_exactly_the_configured_count() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(CONSUMER_GRAPH);

    assert!(expand_with_limit(&snapshot, &[1]).is_ok());
}

#[test]
fn active_edge_limit_rejects_the_next_distinct_edge() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(CONSUMER_GRAPH);

    let error = expand_with_limit(&snapshot, &[1, 2]).unwrap_err();

    assert!(error.message().contains("exceeds 1 edges"));
}
