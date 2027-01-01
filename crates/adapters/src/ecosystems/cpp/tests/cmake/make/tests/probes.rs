use super::*;

fn request<'a>(tree: &'a BuildTree, obj: &'a Path) -> ObjectProbeRequest<'a> {
    ObjectProbeRequest {
        project_root: &tree.0,
        obj_path: obj,
        obj_mtime: timestamp(1),
        input: Path::new("input.h"),
        input_key: Path::new("input.h"),
        input_mtime: timestamp(2),
        historical_deps: None,
        test_name: "case",
        is_direct_hit: false,
    }
}

#[test]
fn repairable_leaf_records_the_object_and_its_link_artifact() {
    let tree = BuildTree::new();
    let path = tree.write("a.o", "");
    let lib = tree.write("lib.a", "");
    let owner = graph(vec![], vec![lib.clone()]);
    let ctx = context(&tree, &[]);
    let mut outcome = FreshnessOutcome::default();

    let matched = apply_make_probe_match(
        &ctx,
        &owner,
        &request(&tree, &path),
        ProbeMatch::RepairableLeaf,
        &mut outcome,
    )
    .unwrap();

    assert!(matched);
    assert_eq!(outcome.ambiguous_objects, BTreeSet::from([path]));
    assert_eq!(outcome.ambiguous_make_consumers, BTreeSet::from([lib]));
}

#[test]
fn repairable_leaf_requires_permission_and_a_safe_object() {
    let tree = BuildTree::new();
    let safe = tree.write("a.o", "");
    let unsafe_path = tree.write("a.c", "");
    let owner = graph(vec![], vec![]);
    let mut outcome = FreshnessOutcome::default();

    let rejected = [(false, safe), (true, unsafe_path)].map(|(allow_repair, path)| {
        let mut ctx = context(&tree, &[]);
        ctx.allow_repair = allow_repair;
        apply_make_probe_match(
            &ctx,
            &owner,
            &request(&tree, &path),
            ProbeMatch::RepairableLeaf,
            &mut outcome,
        )
        .is_err()
    });

    assert_eq!(rejected, [true, true]);
    assert!(outcome.ambiguous_objects.is_empty());
}

#[test]
fn ambiguous_alias_can_schedule_only_a_safe_object_for_repair() {
    let tree = BuildTree::new();
    let obj = tree.write("a.o", "");
    let source = tree.write("a.c", "");
    let owner = graph(vec![], vec![]);
    let ctx = context(&tree, &[]);
    let mut outcome = FreshnessOutcome::default();

    let rejected = apply_make_probe_match(
        &ctx,
        &owner,
        &request(&tree, &source),
        ProbeMatch::AmbiguousAlias,
        &mut outcome,
    );
    assert!(
        rejected
            .unwrap_err()
            .message()
            .contains("cannot be safely refreshed")
    );

    let matched = apply_make_probe_match(
        &ctx,
        &owner,
        &request(&tree, &obj),
        ProbeMatch::AmbiguousAlias,
        &mut outcome,
    )
    .unwrap();

    assert!(matched);
    assert_eq!(outcome.ambiguous_objects, BTreeSet::from([obj]));
}

#[test]
fn direct_hits_only_need_a_probe_for_scanner_dependencies_with_alias_risk() {
    let tree = BuildTree::new();
    let header = tree.write("input.h", "");
    let key = canonical_key(&header);
    let source = tree.write("source.c", "");
    let alias = tree.write("other/input.h", "");
    let path = tree.write("a.o", "");
    let results = [(false, &alias), (true, &source), (true, &alias)].map(|(scanner, other)| {
        let mut obj = object(path.clone());
        obj.deps.insert(key.clone(), vec![header.clone()]);
        obj.deps.insert(canonical_key(other), vec![other.clone()]);
        obj.has_scanner_deps = scanner;
        let graphs = [graph(vec![obj], vec![])];
        verify_unmatched_make_objects(
            &context(&tree, &graphs),
            &header,
            &key,
            timestamp(1),
            &mut ObjectDepProbeCache::default(),
            &mut FreshnessOutcome::default(),
        )
    });

    let [compiler, clean, suspect] = results;
    assert!(!compiler.unwrap());
    assert!(!clean.unwrap());
    assert!(
        suspect
            .unwrap_err()
            .message()
            .contains("cannot locate compile command")
    );
}

#[cfg(unix)]
#[test]
fn unrelated_probe_output_does_not_claim_an_input_or_force_relinking() {
    let tree = BuildTree::new();
    let header = tree.write("input.h", "");
    tree.write("other.h", "");
    let mut obj = object(tree.write("a.o", ""));
    // Emit a dependency rule without requiring a compiler on the test host.
    tree.write("compiler.sh", "echo 'probe: other.h'\n");
    obj.compile_command = Some("/bin/sh compiler.sh -c".into());
    let graphs = [graph(vec![obj], vec![tree.0.join("missing")])];

    let matched = verify_unmatched_make_objects(
        &context(&tree, &graphs),
        &header,
        &canonical_key(&header),
        timestamp(1),
        &mut ObjectDepProbeCache::default(),
        &mut FreshnessOutcome::default(),
    )
    .unwrap();

    assert!(!matched);
}

#[cfg(unix)]
#[test]
fn direct_dependency_match_allows_an_unrelated_object_to_be_older() {
    let tree = BuildTree::new();
    let header = tree.write("input.h", "");
    let built = SystemTime::now() + Duration::from_secs(3600);
    set_time(&header, built);
    let mut dependent = object(tree.write("dependent.o", ""));
    set_time(&dependent.path, built + Duration::from_secs(1));
    dependent
        .deps
        .insert(canonical_key(&header), vec![header.clone()]);
    let mut unrelated = object(tree.write("unrelated.o", ""));
    set_time(&unrelated.path, timestamp(0));
    tree.write("other.h", "");
    tree.write("compiler.sh", "echo 'probe: other.h'\n");
    unrelated.compile_command = Some("/bin/sh compiler.sh -c".into());
    let graphs = [graph(vec![dependent, unrelated], vec![])];

    verify_make_input_freshness(
        &context(&tree, &graphs),
        &header,
        &mut ObjectDepProbeCache::default(),
        &mut FreshnessOutcome::default(),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn newly_discovered_alias_requires_the_object_output_to_be_relinked() {
    let tree = BuildTree::new();
    let input = tree.write("real/input.h", "");
    let historical = tree.write("input.h", "");
    fs::create_dir(tree.0.join("real/nested")).unwrap();
    std::os::unix::fs::symlink("real/nested", tree.0.join("alias")).unwrap();
    tree.write("compiler.sh", "echo 'probe: alias/../input.h'\n");

    let mut obj = object(tree.write("a.o", ""));
    let built = SystemTime::now() + Duration::from_secs(3600);
    set_time(&obj.path, built);
    obj.deps
        .insert(canonical_key(&historical), vec![historical]);
    obj.compile_command = Some("/bin/sh compiler.sh -c".into());
    let lib = tree.write("lib.a", "");
    set_time(&lib, timestamp(0));
    let graphs = [graph(vec![obj], vec![lib.clone()])];
    let ctx = context(&tree, &graphs);
    let input_key = canonical_key(&input);
    let input_mtime = input_modified_time(&input).unwrap();
    let mut cache = ObjectDepProbeCache::default();
    let mut outcome = FreshnessOutcome::default();
    let mut verify = || {
        verify_unmatched_make_objects(
            &ctx,
            &input,
            &input_key,
            input_mtime,
            &mut cache,
            &mut outcome,
        )
    };

    assert!(
        verify()
            .unwrap_err()
            .message()
            .contains("did not refresh the artifact")
    );

    set_time(&lib, built);
    assert!(verify().unwrap());
}
