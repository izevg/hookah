use std::collections::BTreeSet;
use std::time::{Duration, UNIX_EPOCH};

use super::super::tools::NinjaDepRecord;
use super::super::unit::Fixture;
use super::*;

#[path = "freshness/probe.rs"]
mod probe;

fn time(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn write_at(fixture: &Fixture, path: &str, content: &str, mtime: SystemTime) -> PathBuf {
    let path = fixture.write(path, content);
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    path
}

fn request<'a>(fixture: &'a Fixture, inputs: &'a [PathBuf]) -> FreshnessCheck<'a> {
    FreshnessCheck {
        project_root: &fixture.root,
        abs_build: &fixture.build,
        target: "suite",
        configuration: None,
        name: "suite test",
        exe_path: None,
        matched_inputs: inputs,
        allow_repair: false,
    }
}

fn verify(
    req: &FreshnessCheck<'_>,
    snap: &mut NinjaSnapshot,
) -> Result<FreshnessOutcome, PortError> {
    verify_ninja_freshness(req, None, None, snap, &mut ObjectDepProbeCache::default())
}

#[test]
fn phony_depfile_binding_does_not_request_dependency_log() {
    let fixture = Fixture::new();
    let mut snapshot = fixture.snapshot(
        "build suite: phony helper\n  DEP_FILE = ignored.d\nbuild helper: CUSTOM_COMMAND\n",
    );
    let invalid_program = fixture.write("not-an-executable", "not an executable");
    fixture.write(
        "CMakeCache.txt",
        &format!(
            "CMAKE_MAKE_PROGRAM:FILEPATH={}\n",
            invalid_program.display()
        ),
    );

    let result = verify(&request(&fixture, &[]), &mut snapshot);

    assert!(result.is_ok(), "{result:?}");
    assert!(snapshot.deps.is_none());
}

#[test]
fn dependency_index_separates_provenance_from_phony_data_flow() {
    let fixture = Fixture::new();
    let mut snapshot = fixture.snapshot(
        "build main.o: CXX_COMPILER__ main.cpp | flags.h || order\n  DEP_FILE = main.d\n\
         build suite: phony main.o\n",
    );
    let header = fixture.write("recorded.hpp", "");
    snapshot.deps = Some(HashMap::from([(
        "rel:main.o".into(),
        NinjaDepRecord {
            valid: true,
            raw_deps: vec!["recorded.hpp".into()],
        },
    )]));

    let (dependencies, consumers) =
        build_ninja_dep_index(&fixture.build, &snapshot, &[0, 1], "suite test").unwrap();

    assert_eq!(
        dependencies,
        HashMap::from([(
            0,
            BTreeMap::from([
                (canonical_key(&header), vec![header]),
                (
                    canonical_key(&fixture.build.join("main.cpp")),
                    vec![fixture.build.join("main.cpp")],
                ),
                (
                    canonical_key(&fixture.build.join("flags.h")),
                    vec![fixture.build.join("flags.h")],
                ),
            ]),
        )])
    );
    assert_eq!(
        consumers,
        HashMap::from([
            ("rel:main.cpp".into(), vec![0]),
            ("rel:flags.h".into(), vec![0]),
            ("rel:main.o".into(), vec![1]),
        ])
    );
}

#[test]
fn dependency_index_rejects_an_invalid_record() {
    let fixture = Fixture::new();
    let mut snapshot =
        fixture.snapshot("build suite: CXX_COMPILER__ main.cpp\n  DEP_FILE = main.d\n");
    snapshot.deps = Some(HashMap::from([(
        "rel:suite".into(),
        NinjaDepRecord {
            valid: false,
            raw_deps: vec![],
        },
    )]));

    let result = build_ninja_dep_index(&fixture.build, &snapshot, &[0], "suite test");

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("is stale after build")
    );
}

#[test]
fn dependency_index_rejects_a_missing_record_before_any_probe() {
    let fixture = Fixture::new();
    let mut snapshot =
        fixture.snapshot("build suite: CXX_COMPILER__ main.cpp\n  DEP_FILE = main.d\n");
    snapshot.deps = Some(HashMap::new());

    let result = verify(&request(&fixture, &[]), &mut snapshot);

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("is missing after build")
    );
}

#[test]
fn required_artifacts_include_each_concrete_rule_class_but_skip_phony_and_custom_edges() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(concat!(
        "build generated: CUSTOM_COMMAND\n  DEP_FILE = generated.d\n",
        "build main.o: CXX_COMPILER__\n",
        "build linked: CXX_LINKER__\n",
        "build lib.a: CXX_ARCHIVE\n",
        "build mapped: CUSTOM_COMMAND\n",
        "build suite: phony linked\n  DEP_FILE = ignored.d\n",
        "build transient: CUSTOM_COMMAND\n",
    ));
    let mtime = time(100);
    let generated = write_at(&fixture, "generated", "", mtime);
    let object = write_at(&fixture, "main.o", "", mtime);
    let linked = write_at(&fixture, "linked", "", mtime);
    let archive = write_at(&fixture, "lib.a", "", mtime);
    let mapped = write_at(&fixture, "mapped", "", mtime);

    let artifacts = collect_required_ninja_artifacts(
        &fixture.build,
        &snapshot.edges,
        &[0, 1, 2, 3, 4, 5, 6],
        Some(&mapped),
        "suite test",
    )
    .unwrap();

    assert_eq!(
        artifacts,
        [
            (0, generated, mtime),
            (1, object, mtime),
            (2, linked, mtime),
            (3, archive, mtime),
            (4, mapped, mtime),
        ]
    );
}

#[test]
fn directly_tracked_input_rejects_a_stale_custom_artifact() {
    let fixture = Fixture::new();
    let mut snapshot = fixture.snapshot("build suite: CUSTOM_COMMAND source.hpp\n");
    let source = write_at(&fixture, "source.hpp", "", time(200));
    write_at(&fixture, "suite", "", time(100));

    let result = verify(&request(&fixture, &[source]), &mut snapshot);

    let error = result.unwrap_err();
    assert!(
        error
            .message()
            .contains("rebuild did not refresh the artifact")
    );
}

#[test]
fn directly_tracked_input_does_not_require_refreshing_an_order_only_artifact() {
    let fixture = Fixture::new();
    let mut snapshot = fixture
        .snapshot("build suite: CUSTOM_COMMAND source.hpp || helper\nbuild helper: CXX_LINKER__\n");
    let source = fixture.write("source.hpp", "");
    write_at(
        &fixture,
        "suite",
        "",
        SystemTime::now() + Duration::from_secs(60),
    );
    write_at(&fixture, "helper", "", time(100));

    let result = verify(&request(&fixture, &[source]), &mut snapshot);

    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn unmatched_input_requires_refreshing_a_stale_required_artifact() {
    let fixture = Fixture::new();
    let mut snapshot = fixture.snapshot("build suite: CXX_LINKER__\n");
    let source = write_at(&fixture, "changed.hpp", "", time(200));
    write_at(&fixture, "suite", "", time(100));

    let result = verify(&request(&fixture, &[source]), &mut snapshot);

    let error = result.unwrap_err();
    assert!(
        error
            .message()
            .contains("Ninja dependency tracking does not cover")
    );
}

fn context<'a>(
    fixture: &'a Fixture,
    snapshot: &'a NinjaSnapshot,
    consumers: &'a HashMap<String, Vec<usize>>,
) -> NinjaFreshnessCtx<'a> {
    NinjaFreshnessCtx {
        abs_build: &fixture.build,
        edges: &snapshot.edges,
        data_flow_consumers: consumers,
        resolved_exe: None,
        exe_mtime: None,
        name: "suite test",
    }
}

#[test]
fn equal_ancestor_timestamp_does_not_mark_an_object_ambiguous() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot("build main.o: CXX_COMPILER__\n");
    write_at(&fixture, "main.o", "", time(200));
    let consumers = HashMap::new();
    let ctx = context(&fixture, &snapshot, &consumers);
    let dependency = RecordedDepTime {
        definite_time: time(100),
        ancestor_ctime: Some(time(200)),
        symlink_time: None,
    };
    let mut outcome = FreshnessOutcome::default();

    verify_ninja_edge_and_consumers_fresh(
        &ctx,
        0,
        Path::new("source.hpp"),
        dependency,
        &mut outcome,
    )
    .unwrap();

    assert!(outcome.ambiguous_objects.is_empty());
}

#[test]
fn newer_ancestor_marks_only_a_safe_object_for_refresh() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot("build main.o: CXX_COMPILER__\n");
    let object = write_at(&fixture, "main.o", "", time(200));
    let consumers = HashMap::new();
    let ctx = context(&fixture, &snapshot, &consumers);
    let dependency = RecordedDepTime {
        definite_time: time(100),
        ancestor_ctime: Some(time(300)),
        symlink_time: None,
    };
    let mut outcome = FreshnessOutcome::default();

    verify_ninja_edge_and_consumers_fresh(
        &ctx,
        0,
        Path::new("source.hpp"),
        dependency,
        &mut outcome,
    )
    .unwrap();

    assert_eq!(outcome.ambiguous_objects, BTreeSet::from([object]));
}

#[test]
fn artifact_timestamp_accepts_an_exact_match() {
    let fixture = Fixture::new();
    let object = write_at(&fixture, "main.o", "", time(200));

    let artifact = verify_ninja_artifact_mtime_with_path(
        &fixture.build,
        "suite test",
        "main.o",
        Path::new("source.hpp"),
        time(200),
    )
    .unwrap();

    assert_eq!(artifact, (object, time(200)));
}

#[test]
fn only_an_omitted_executable_can_skip_the_timestamp_check() {
    let fixture = Fixture::new();
    let exe = write_at(&fixture, "suite", "", time(100));

    let omitted = read_optional_exe_mtime(None, "Case");
    let present = read_optional_exe_mtime(Some(&exe), "Case");
    fs::remove_file(&exe).unwrap();
    let missing = read_optional_exe_mtime(Some(&exe), "Case");

    assert_eq!(omitted.unwrap(), None);
    assert_eq!(present.unwrap(), Some(time(100)));
    assert!(
        missing
            .unwrap_err()
            .message()
            .contains("cannot read timestamp")
    );
}

#[test]
fn downstream_check_rejects_a_stale_executable_through_a_phony_alias() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot(
        "build main.o: CXX_COMPILER__\nbuild alias: phony main.o\nbuild suite: CXX_LINKER__ alias\n",
    );
    let executable = write_at(&fixture, "suite", "", time(100));
    let consumers = HashMap::from([
        ("rel:main.o".into(), vec![1]),
        ("rel:alias".into(), vec![2]),
    ]);
    let ctx = NinjaFreshnessCtx {
        resolved_exe: Some(&executable),
        exe_mtime: Some(time(100)),
        ..context(&fixture, &snapshot, &consumers)
    };

    let result = verify_ninja_downstream_fresh(&ctx, 0, time(200), Path::new("source.hpp"));

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("rebuild did not relink the binary")
    );
}

#[test]
fn executable_may_share_its_producers_timestamp() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot("build suite: CXX_LINKER__ main.o\n");
    let executable = write_at(&fixture, "suite", "", time(200));
    let consumers = HashMap::new();
    let ctx = NinjaFreshnessCtx {
        resolved_exe: Some(&executable),
        exe_mtime: Some(time(200)),
        ..context(&fixture, &snapshot, &consumers)
    };

    let result = verify_ninja_consumer_output(&ctx, "suite", time(200), Path::new("source.hpp"));

    assert_eq!(result.unwrap(), time(200));
}

fn revisit_consumer(
    fixture: &Fixture,
    snapshot: &NinjaSnapshot,
    previous: SystemTime,
    incoming: SystemTime,
) -> VecDeque<(usize, SystemTime)> {
    let consumers = HashMap::new();
    let ctx = context(fixture, snapshot, &consumers);
    let mut best_seen = HashMap::from([(0, previous)]);
    let mut queue = VecDeque::new();
    visit_ninja_consumer(
        &ctx,
        0,
        incoming,
        Path::new("source.hpp"),
        &mut best_seen,
        &mut queue,
    )
    .unwrap();
    queue
}

#[test]
fn phony_consumer_revisits_only_for_a_newer_producer() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot("build suite: phony main.o\n");

    assert_eq!(
        revisit_consumer(&fixture, &snapshot, time(100), time(200)),
        [(0, time(200))]
    );
    assert!(revisit_consumer(&fixture, &snapshot, time(200), time(200)).is_empty());
    assert!(revisit_consumer(&fixture, &snapshot, time(300), time(200)).is_empty());
}

#[test]
fn concrete_consumer_revisits_if_its_output_is_newer_than_previously_seen() {
    let fixture = Fixture::new();
    let snapshot = fixture.snapshot("build suite: CXX_LINKER__ main.o\n");
    write_at(&fixture, "suite", "", time(300));

    let queue = revisit_consumer(&fixture, &snapshot, time(200), time(100));

    assert_eq!(queue, [(0, time(300))]);
    assert!(revisit_consumer(&fixture, &snapshot, time(300), time(100)).is_empty());
}
