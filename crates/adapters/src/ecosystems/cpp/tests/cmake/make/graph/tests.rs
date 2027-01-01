use super::*;
use crate::ecosystems::cpp::tests::cmake::tests::BuildTree;

#[test]
fn artifact_verification_requires_a_non_phony_rule_with_a_recipe() {
    let tree = BuildTree::new();
    let dir = tree.0.join("CMakeFiles/check.dir");
    let expected = tree.write("check-bin", "");
    let verify = |rule| {
        let text = format!("CMakeFiles/check.dir/build: check-bin\n{rule}");
        verify_build_make_artifact(&tree.0, &dir, &text, "check", &expected)
    };

    assert!(verify("check-bin:\n\t@echo link\n").is_ok());
    for rule in [
        ".PHONY: check-bin\ncheck-bin:\n\t@echo run\n",
        "check-bin:\n",
    ] {
        let err = verify(rule).unwrap_err();
        assert!(err.message().contains("no verifiable non-phony artifact"));
    }
}

#[cfg(unix)]
#[test]
fn lexical_build_marker_preserves_a_symlinked_target_subdirectory() {
    let tree = BuildTree::new();
    let build_make = tree.write(
        "real/CMakeFiles/check.dir/build.make",
        "sub/CMakeFiles/check.dir/build: check-bin\ncheck-bin:\n\t@echo link\n",
    );
    std::os::unix::fs::symlink("real", tree.0.join("sub")).unwrap();
    let expected = tree.write("check-bin", "");
    let target_dir = tree.0.join("sub/CMakeFiles/check.dir");

    let text = fs::read_to_string(build_make).unwrap();
    verify_build_make_artifact(&tree.0, &target_dir, &text, "check", &expected).unwrap();
}

#[cfg(unix)]
#[test]
fn canonical_build_marker_handles_a_symlinked_build_directory() {
    let tree = BuildTree::new();
    let dir = tree.0.join("real/sub/CMakeFiles/check.dir");
    fs::create_dir_all(&dir).unwrap();
    let alias = tree.0.join("alias");
    std::os::unix::fs::symlink("real", &alias).unwrap();

    let marker = build_make_marker(&alias, &dir, "check");

    assert_eq!(marker, "sub/CMakeFiles/check.dir/build");
}

#[test]
fn graph_links_only_concrete_outputs_and_the_mapped_root_executable() {
    let tree = BuildTree::new();
    tree.write(
        "unit/build.make",
        "unit/build: ./lib.a helper unrelated\n\
        .PHONY: helper\nhelper: skipped\n\t@echo\nlib.a: a.o\n\tar\nunit-bin: lib.a\n\tld\n",
    );
    let exe = tree.0.join("unit-bin");
    let [root, dependency] = [true, false]
        .map(|root| parse_make_target_graph(&tree.0, "unit", root, Some(&exe)).unwrap());

    let lib = tree.0.join("lib.a");
    let obj = canonical_key(&tree.0.join("a.o"));
    assert_eq!(root.concrete_outputs, std::slice::from_ref(&lib));
    assert_eq!(
        root.link_deps,
        BTreeSet::from([obj.clone(), canonical_key(&lib)])
    );
    assert_eq!(dependency.link_deps, BTreeSet::from([obj]));
}

#[test]
fn object_rules_require_recipes_and_ignore_phony_and_order_only_prerequisites() {
    let tree = BuildTree::new();
    tree.write(
        "unit/build.make",
        ".PHONY: force\nskip.o: other.cpp\n\
        link: a.o\n\tld\nunit/a.OBJ: a.cpp ./force a.cpp | setup\n\tcc -c a.cpp\n",
    );
    let graph = parse_make_target_graph(&tree.0, "unit", true, None).unwrap();

    let source = tree.0.join("a.cpp");
    let key = canonical_key(&source);
    assert_eq!(graph.objects.len(), 1);
    let obj = &graph.objects[0];
    assert_eq!(obj.path, tree.0.join("unit/a.OBJ"));
    assert_eq!(obj.build_prereqs, std::slice::from_ref(&key));
    assert_eq!(
        obj.deps,
        BTreeMap::from([(key, vec![source.clone(), source])])
    );
    assert!(!obj.has_scanner_deps);
}

#[test]
fn disabled_depgen_ignores_stale_compiler_tables_and_dot_d_files() {
    let tree = BuildTree::new();
    tree.write("unit/build.make", "a.o: a.c\n\tcc -c a.c\n");
    tree.write("unit/depend.make", "a.o: scan.h");
    tree.write("unit/compiler_depend.make", "a.o: stale.h");
    tree.write("a.o.d", "a.o: old.h");

    let graph = parse_make_target_graph(&tree.0, "unit", true, None).unwrap();

    let obj = &graph.objects[0];
    assert!(obj.has_scanner_deps);
    assert_eq!(
        obj.deps.keys().cloned().collect::<BTreeSet<_>>(),
        ["a.c", "scan.h"]
            .map(|name| canonical_key(&tree.0.join(name)))
            .into()
    );
}

#[test]
fn compiler_edges_from_either_source_supersede_scanner_only_status() {
    let tree = BuildTree::new();
    tree.write(
        "unit/build.make",
        "a.o:\n\tcc -MD -MFa.o.d -c a.c\nb.o:\n\tcc -MD -MFb.o.d -c b.c\n",
    );
    tree.write("unit/depend.make", "a.o b.o: scan.h");
    tree.write("unit/compiler_depend.make", "b.o: b.h");
    tree.write("a.o.d", "a.o: a.h");

    let graph = parse_make_target_graph(&tree.0, "unit", false, None).unwrap();

    let [a, b] = &graph.objects[..] else {
        panic!("expected two compiled objects")
    };
    assert!(!a.has_scanner_deps);
    assert!(!b.has_scanner_deps);
    assert!(a.deps.contains_key(&canonical_key(&tree.0.join("a.h"))));
    assert!(b.deps.contains_key(&canonical_key(&tree.0.join("b.h"))));
}
