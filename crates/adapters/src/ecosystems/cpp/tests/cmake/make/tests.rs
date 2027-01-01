mod probes;

use std::time::{Duration, UNIX_EPOCH};

use super::super::{RecordedDepTime, tests::BuildTree};
use super::*;
use graph::MakeObjectNode;

fn timestamp(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds)
}

fn set_time(path: &Path, time: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

fn object(path: PathBuf) -> MakeObjectNode {
    MakeObjectNode {
        path,
        deps: Default::default(),
        build_prereqs: vec![],
        compile_command: None,
        has_scanner_deps: false,
    }
}

fn graph(objects: Vec<MakeObjectNode>, outputs: Vec<PathBuf>) -> MakeTargetGraph {
    MakeTargetGraph {
        is_root: false,
        concrete_outputs: outputs,
        objects,
        link_deps: BTreeSet::new(),
    }
}

fn context<'a>(tree: &'a BuildTree, graphs: &'a [MakeTargetGraph]) -> MakeFreshnessCtx<'a> {
    MakeFreshnessCtx {
        project_root: &tree.0,
        abs_build: &tree.0,
        graphs,
        resolved_exe: None,
        exe_mtime: None,
        name: "case",
        allow_repair: true,
    }
}

fn linked_targets(tree: &BuildTree) -> Makefile2 {
    tree.write(
        "CMakeFiles/Makefile2",
        "unit: app/rule\napp/rule:; make -f CMakeFiles/Makefile2 app/all\n\
         app/all: lib/all; make -f app/build.make app/build\n\
         lib/all:; make -f lib/build.make lib/build\n\
         other: plugin/rule\nplugin/rule:; make -f CMakeFiles/Makefile2 plugin/all\n\
         plugin/all:; make -f plugin/build.make plugin/build\n",
    );
    tree.write("app/build.make", "unit-bin: lib.a\n\tld\n");
    tree.write(
        "lib/build.make",
        "lib/build: lib.a\nlib.a: a.o\n\tar\na.o: a.c\n\tcc -c a.c\n",
    );
    tree.write(
        "plugin/build.make",
        "plugin/build: plugin.so\nplugin.so: b.o\n\tld\n",
    );
    parse_makefile2(&tree.0).unwrap()
}

#[test]
fn selection_follows_a_shared_library_to_the_mapped_executable_only() {
    let tree = BuildTree::new();
    let mf = linked_targets(&tree);
    let exe = tree.write("unit-bin", "");
    let lib = tree.write("lib.a", "");
    let obj = tree.write("a.o", "");
    let mut affected = BTreeSet::new();
    let mut consumers = BTreeSet::new();

    expand_make_consumers_across_targets(
        &tree.0,
        &mf,
        &[("unit", Some(&exe)), ("other", None)],
        &BTreeSet::from([obj]),
        &mut affected,
        &mut consumers,
    )
    .unwrap();

    assert_eq!(affected, BTreeSet::from(["unit".into()]));
    assert_eq!(consumers, BTreeSet::from([lib]));
}

#[test]
fn freshness_rejects_a_mapped_root_that_did_not_relink_a_rebuilt_library() {
    let tree = BuildTree::new();
    let mf = linked_targets(&tree);
    let exe = tree.write("unit-bin", "");
    let lib = tree.write("lib.a", "");
    let obj = tree.write("a.o", "");
    let input = tree.write("a.c", "");
    let built = SystemTime::now() + Duration::from_secs(3600);
    // Only the library is newer than the executable.
    set_time(&exe, built);
    set_time(&obj, built);
    set_time(&lib, built + Duration::from_secs(1));
    let req = FreshnessCheck {
        project_root: &tree.0,
        abs_build: &tree.0,
        target: "unit",
        configuration: None,
        name: "case",
        exe_path: Some(&exe),
        matched_inputs: &[input],
        allow_repair: true,
    };

    let result =
        verify_unix_makefiles_freshness(&req, &mf, Some(&exe), &mut ObjectDepProbeCache::default());

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("did not relink the binary")
    );
}

#[test]
fn build_prerequisites_are_checked_even_without_matched_inputs() {
    let tree = BuildTree::new();
    let mf = linked_targets(&tree);
    let obj = tree.write("a.o", "");
    let source = tree.write("a.c", "");
    set_time(&obj, timestamp(0));
    set_time(&source, timestamp(1));
    let req = FreshnessCheck {
        project_root: &tree.0,
        abs_build: &tree.0,
        target: "unit",
        configuration: None,
        name: "case",
        exe_path: None,
        matched_inputs: &[],
        allow_repair: false,
    };

    let check =
        || verify_unix_makefiles_freshness(&req, &mf, None, &mut ObjectDepProbeCache::default());

    assert!(
        check()
            .unwrap_err()
            .message()
            .contains("predates build prerequisite")
    );

    set_time(&obj, timestamp(1));
    assert!(check().is_ok());
}

#[test]
fn newer_ancestor_with_equal_input_time_marks_object_and_transitive_consumers() {
    let tree = BuildTree::new();
    let obj = tree.write("unit.o", "");
    let lib = tree.write("lib.a", "");
    let exe = tree.write("unit", "");
    let owner = graph(vec![], vec![lib.clone()]);
    let mut consumer = graph(vec![], vec![exe.clone()]);
    consumer.link_deps.insert(canonical_key(&lib));
    let graphs = [owner, consumer];
    let ctx = context(&tree, &graphs);
    let time = RecordedDepTime {
        definite_time: timestamp(0),
        ancestor_ctime: Some(timestamp(1)),
        symlink_time: None,
    };
    let mut outcome = FreshnessOutcome::default();

    check_make_object_dep_time(
        &ctx,
        &graphs[0],
        (&obj, timestamp(0)),
        (Path::new("a.h"), time),
        &mut outcome,
    )
    .unwrap();

    assert_eq!(outcome.ambiguous_objects, BTreeSet::from([obj]));
    assert_eq!(outcome.ambiguous_make_consumers, BTreeSet::from([lib, exe]));
}

#[test]
fn ancestor_timestamp_equal_to_the_object_does_not_require_repair() {
    let tree = BuildTree::new();
    let obj = tree.write("a.o", "");
    let owner = graph(vec![], vec![]);
    let time = RecordedDepTime {
        definite_time: timestamp(0),
        ancestor_ctime: Some(timestamp(1)),
        symlink_time: None,
    };
    let mut outcome = FreshnessOutcome::default();

    check_make_object_dep_time(
        &context(&tree, &[]),
        &owner,
        (&obj, timestamp(1)),
        (Path::new("a.h"), time),
        &mut outcome,
    )
    .unwrap();

    assert!(outcome.ambiguous_objects.is_empty());
}

#[test]
fn graph_outputs_must_be_at_least_as_new_as_the_object() {
    let tree = BuildTree::new();
    let lib = tree.write("lib.a", "");
    set_time(&lib, timestamp(1));
    let owner = graph(vec![], vec![lib.clone()]);
    let mut queue = VecDeque::new();
    let results = [0, 1, 2].map(|t| {
        verify_graph_outputs_after_object(
            &owner,
            timestamp(t),
            Path::new("a.c"),
            "case",
            &mut queue,
        )
        .is_ok()
    });

    assert_eq!(results, [true, true, false]);
    assert_eq!(
        queue,
        VecDeque::from([
            (canonical_key(&lib), timestamp(1)),
            (canonical_key(&lib), timestamp(1))
        ])
    );
}

#[test]
fn equal_link_times_are_fresh_but_a_later_visit_can_raise_the_required_time() {
    let tree = BuildTree::new();
    let exe = tree.write("unit", "");
    set_time(&exe, timestamp(1));
    let dep = tree.0.join("a.o");
    let mut consumer = graph(vec![], vec![exe.clone()]);
    consumer.is_root = true;
    consumer.link_deps.insert(dep.clone());
    let graphs = [consumer];
    let mut ctx = context(&tree, &graphs);
    ctx.resolved_exe = Some(&exe);
    ctx.exe_mtime = Some(timestamp(1));
    let queue = VecDeque::from([(dep.clone(), timestamp(1)), (dep, timestamp(2))]);

    let result = verify_make_consumer_link_freshness(&ctx, queue, Path::new("a.c"));

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("did not relink the binary")
    );
}

#[test]
fn consumer_accepts_equal_artifact_and_executable_times() {
    let tree = BuildTree::new();
    let exe = tree.write("unit", "");
    set_time(&exe, timestamp(1));
    let mut consumer = graph(vec![], vec![exe.clone()]);
    consumer.is_root = true;
    let mut ctx = context(&tree, &[]);
    ctx.resolved_exe = Some(&exe);
    ctx.exe_mtime = Some(timestamp(1));
    let mut queue = VecDeque::new();

    verify_single_consumer_fresh(&ctx, &consumer, timestamp(1), Path::new("a.c"), &mut queue)
        .unwrap();

    assert_eq!(queue, VecDeque::from([(canonical_key(&exe), timestamp(1))]));
}

#[test]
fn unmatched_input_rejects_older_executable_when_there_are_no_objects() {
    let tree = BuildTree::new();
    let input = tree.write("header.h", "");
    set_time(&input, timestamp(1));
    let mut ctx = context(&tree, &[]);
    ctx.resolved_exe = Some(Path::new("exe"));
    ctx.exe_mtime = Some(timestamp(0));

    let result = verify_make_input_freshness(
        &ctx,
        &input,
        &mut ObjectDepProbeCache::default(),
        &mut FreshnessOutcome::default(),
    );

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("did not refresh the binary")
    );
}

#[test]
fn unmatched_input_accepts_equal_executable_time_but_rejects_older_objects() {
    let tree = BuildTree::new();
    let obj = tree.write("unit.o", "");
    set_time(&obj, timestamp(1));
    let graphs = [graph(vec![object(obj)], vec![])];
    let results = [0, 1, 2].map(|t| {
        verify_unmatched_make_artifacts(
            &graphs,
            Some(Path::new("exe")),
            Some(timestamp(t)),
            Path::new("a.h"),
            timestamp(t),
            "case",
        )
        .is_ok()
    });

    assert_eq!(results, [true, true, false]);
}
