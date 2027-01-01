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
