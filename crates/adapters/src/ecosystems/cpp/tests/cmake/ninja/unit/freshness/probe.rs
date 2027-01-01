use super::*;

struct ProbeCase {
    fixture: Fixture,
    snapshot: NinjaSnapshot,
    object: PathBuf,
    input: PathBuf,
    recorded: HashMap<usize, BTreeMap<PathBuf, Vec<PathBuf>>>,
    consumers: HashMap<String, Vec<usize>>,
    object_mtime: SystemTime,
}

impl ProbeCase {
    fn new(rule: &str, has_depfile: bool, content: &str) -> Self {
        let fixture = Fixture::new();
        let mut snapshot = fixture.snapshot(&format!(
            "build main.o: {rule}\nbuild suite: CXX_LINKER__ main.o\n"
        ));
        snapshot.edges[0].has_depfile = has_depfile;
        snapshot.compdb = Some(HashMap::new());
        let object = fixture.write("main.o", "");
        let input = fixture.write("changed.h", content);
        Self {
            fixture,
            snapshot,
            object,
            input,
            recorded: HashMap::new(),
            consumers: HashMap::new(),
            object_mtime: SystemTime::now() + Duration::from_secs(60),
        }
    }

    fn record_direct_input(&mut self) {
        self.recorded
            .entry(0)
            .or_default()
            .insert(canonical_key(&self.input), vec![self.input.clone()]);
    }

    fn probe(&mut self) -> Result<bool, PortError> {
        let graph = NinjaFreshnessGraph {
            active_edges: &[0, 1],
            edge_dep_keys: &self.recorded,
            data_flow_consumers: &self.consumers,
            required_artifacts: &[],
            resolved_exe: None,
            exe_mtime: None,
        };

        probe_one_ninja_object(
            &request(&self.fixture, &[]),
            &mut self.snapshot,
            &graph,
            (0, &self.object, self.object_mtime),
            (
                &self.input,
                &canonical_key(&self.input),
                input_modified_time(&self.input).unwrap(),
            ),
            (
                &mut ObjectDepProbeCache::default(),
                &mut FreshnessOutcome::default(),
            ),
        )
    }

    fn error(&mut self) -> PortError {
        self.probe().unwrap_err()
    }
}

#[test]
fn linker_with_depfile_is_never_probed_as_a_compiler() {
    let mut case = ProbeCase::new("CXX_LINKER__", true, "");

    assert!(!case.probe().unwrap());
}

#[test]
fn archive_with_depfile_is_never_probed_as_a_compiler() {
    let mut case = ProbeCase::new("CXX_ARCHIVE", true, "");

    assert!(!case.probe().unwrap());
}

#[test]
fn custom_rule_without_depfile_does_not_need_a_probe() {
    let mut case = ProbeCase::new("CUSTOM_COMMAND", false, "");

    assert!(!case.probe().unwrap());
}

#[test]
fn compiler_without_depfile_needs_a_probe_for_unmatched_input() {
    let mut case = ProbeCase::new("CXX_COMPILER__", false, "");

    assert!(
        case.error()
            .message()
            .contains("did not report a compile command")
    );
}

#[test]
fn custom_rule_with_depfile_needs_a_probe_for_unmatched_input() {
    let mut case = ProbeCase::new("CUSTOM_COMMAND", true, "");

    assert!(
        case.error()
            .message()
            .contains("did not report a compile command")
    );
}

#[test]
fn direct_hit_without_depfile_does_not_probe_even_with_possible_alias() {
    let mut case = ProbeCase::new("CXX_COMPILER__", false, "#include HEADER\n");
    case.record_direct_input();

    assert!(!case.probe().unwrap());
}

#[test]
fn direct_hit_with_depfile_does_not_probe_without_possible_alias() {
    let mut case = ProbeCase::new("CXX_COMPILER__", true, "#define ANSWER 42\n");
    case.record_direct_input();

    assert!(!case.probe().unwrap());
}

#[test]
fn direct_hit_with_depfile_probes_when_alias_is_possible() {
    let mut case = ProbeCase::new("CXX_COMPILER__", true, "#include HEADER\n");
    case.record_direct_input();

    assert!(
        case.error()
            .message()
            .contains("did not report a compile command")
    );
}

fn apply(
    fixture: &Fixture,
    object: &Path,
    allow_repair: bool,
    result: ProbeMatch,
) -> Result<(bool, BTreeSet<PathBuf>), PortError> {
    let req = FreshnessCheck {
        allow_repair,
        ..request(fixture, &[])
    };
    let probe = ObjectProbeRequest {
        project_root: &fixture.root,
        obj_path: object,
        obj_mtime: time(100),
        input: Path::new("changed.h"),
        input_key: Path::new("changed.h"),
        input_mtime: time(200),
        historical_deps: None,
        test_name: req.name,
        is_direct_hit: false,
    };
    let mut outcome = FreshnessOutcome::default();
    let matched = apply_ninja_probe_match(&req, &probe, result, &mut outcome)?;
    Ok((matched, outcome.ambiguous_objects))
}

#[test]
fn no_match_leaves_object_out_of_refresh_plan() {
    let fixture = Fixture::new();
    let object = fixture.write("main.o", "");

    let result = apply(&fixture, &object, true, ProbeMatch::NoMatch).unwrap();

    assert_eq!(result, (false, BTreeSet::new()));
}

#[test]
fn ambiguous_alias_marks_a_safe_object_for_refresh() {
    let fixture = Fixture::new();
    let object = fixture.write("main.o", "");

    let result = apply(&fixture, &object, false, ProbeMatch::AmbiguousAlias).unwrap();

    assert_eq!(result, (true, BTreeSet::from([object])));
}

#[test]
fn ambiguous_alias_on_unsafe_artifact_cannot_be_repaired() {
    let fixture = Fixture::new();
    let executable = fixture.write("linked", "");

    let result = apply(&fixture, &executable, true, ProbeMatch::AmbiguousAlias);

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("cannot be safely refreshed")
    );
}

#[test]
fn repairable_leaf_is_rejected_when_repair_is_disabled() {
    let fixture = Fixture::new();
    let object = fixture.write("main.o", "");

    let result = apply(&fixture, &object, false, ProbeMatch::RepairableLeaf);

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("proved the older object depends on it")
    );
}

#[test]
fn repairable_leaf_is_rejected_on_an_unsafe_artifact_even_with_repair_enabled() {
    let fixture = Fixture::new();
    let executable = fixture.write("linked", "");

    let result = apply(&fixture, &executable, true, ProbeMatch::RepairableLeaf);

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("proved the older object depends on it")
    );
}

#[test]
fn repairable_leaf_on_a_safe_object_is_planned_when_enabled() {
    let fixture = Fixture::new();
    let object = fixture.write("main.o", "");

    let result = apply(&fixture, &object, true, ProbeMatch::RepairableLeaf).unwrap();

    assert_eq!(result, (true, BTreeSet::from([object])));
}

#[cfg(unix)]
fn alias_case() -> ProbeCase {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let mut case = ProbeCase::new("CXX_COMPILER__", true, "");
    let collapsed = case.fixture.write("changed.h", "");
    case.input = case.fixture.write("real/changed.h", "#include HEADER\n");
    fs::create_dir(case.fixture.build.join("real/subdir")).unwrap();
    symlink("real/subdir", case.fixture.build.join("alias")).unwrap();
    case.recorded = HashMap::from([(
        0,
        BTreeMap::from([(canonical_key(&collapsed), vec![collapsed])]),
    )]);

    let compiler = case.fixture.write(
        "compiler",
        "#!/bin/sh\nprintf 'probe: alias/../changed.h\\n'\n",
    );
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o700)).unwrap();
    case.snapshot.compdb = Some(HashMap::from([(
        "rel:main.o".into(),
        (
            case.fixture.build.clone(),
            format!("\"{}\"", compiler.display()),
        ),
    )]));
    case
}

#[cfg(unix)]
#[test]
fn aggregate_retains_a_fresh_alias_match_after_unrelated_artifact() {
    let mut case = alias_case();
    let executable = case.fixture.write("suite", "");
    let artifacts = [
        (0, case.object.clone(), case.object_mtime),
        (1, executable, case.object_mtime),
    ];
    let graph = NinjaFreshnessGraph {
        active_edges: &[0, 1],
        edge_dep_keys: &case.recorded,
        data_flow_consumers: &case.consumers,
        required_artifacts: &artifacts,
        resolved_exe: None,
        exe_mtime: None,
    };

    let matched = verify_ninja_object_probes(
        &request(&case.fixture, &[]),
        &mut case.snapshot,
        &graph,
        (
            &case.input,
            &canonical_key(&case.input),
            input_modified_time(&case.input).unwrap(),
        ),
        &mut ObjectDepProbeCache::default(),
        &mut FreshnessOutcome::default(),
    )
    .unwrap();

    assert!(matched);
}

#[cfg(unix)]
#[test]
fn newly_matched_alias_checks_downstream_artifact_freshness() {
    let mut case = alias_case();
    write_at(&case.fixture, "suite", "", time(100));
    case.consumers = HashMap::from([("rel:main.o".into(), vec![1])]);

    let result = case.probe();

    assert!(
        result
            .unwrap_err()
            .message()
            .contains("rebuild did not refresh the artifact")
    );
}

#[cfg(unix)]
#[test]
fn probe_does_not_repeat_downstream_check_for_an_already_verified_direct_hit() {
    let mut case = alias_case();
    case.record_direct_input();
    write_at(&case.fixture, "suite", "", time(100));
    case.consumers = HashMap::from([("rel:main.o".into(), vec![1])]);

    let matched = case.probe().unwrap();

    assert!(matched);
}
