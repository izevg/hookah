use super::*;
use crate::ecosystems::cpp::tests::cmake::tests::BuildTree;

#[test]
fn compile_probe_preserves_argv_and_resolves_the_working_directory() {
    let tree = BuildTree::new();
    let sub = tree.0.join("obj dir");
    fs::create_dir(&sub).unwrap();
    let commands = ["cc -c x.c", r#"cd "obj dir" && cc"#].map(|line| {
        let ProbeCommand::Argv { cwd, argv } = parse_make_probe_command(&tree.0, line).unwrap()
        else {
            panic!("expected an argv probe")
        };
        (cwd, argv)
    });

    assert_eq!(
        commands,
        [
            (tree.0.clone(), vec!["cc".into(), "-c".into(), "x.c".into()]),
            (sub, vec!["cc".into()])
        ]
    );
}

#[test]
fn probe_rejects_incomplete_compound_commands_and_invalid_directories() {
    let tree = BuildTree::new();
    tree.write("file", "");
    let rejected = [
        "cd",
        "cd . &&",
        "cd . || cc",
        "cd .. && cc",
        "cd file && cc",
    ]
    .map(|line| parse_make_probe_command(&tree.0, line).is_err());

    assert_eq!(rejected, [true; 5]);
}

#[cfg(unix)]
#[test]
fn drive_prefixed_paths_do_not_become_build_relative_on_unix() {
    let tree = BuildTree::new();
    fs::create_dir(tree.0.join("C:obj")).unwrap();
    let probe = parse_make_probe_command(&tree.0, "cd C:obj && cc");
    let (_, raw) = resolve_make_dep_entry(&tree.0, &tree.0, "C:obj").unwrap();

    assert!(probe.is_err());
    assert_eq!(raw, Path::new("C:obj"));
    assert_eq!(resolve_dep_target(&tree.0, "C:obj.d"), Path::new("C:obj.d"));
}

fn writes_depfile(tree: &BuildTree, flags: &str) -> bool {
    compile_command_writes_dot_d(
        &tree.0,
        &tree.0,
        &tree.0.join("a.o"),
        &format!("cc {flags}"),
    )
}

#[test]
fn depfile_requires_generation_and_the_last_effective_destination() {
    let tree = BuildTree::new();
    let flags = [
        "-MD -MF a.o.d",
        "-MMD -MFother -MFa.o.d",
        "-MD -MFa.o.d -MF other",
        "-MF a.o.d",
        "-MD",
        "-MD -MFa.o.d -- -MF other",
        "-MD -MFa.o.d -MF",
    ];
    let results = flags.map(|f| writes_depfile(&tree, f));

    assert_eq!(results, [true, true, false, false, false, true, false]);
}

#[test]
fn forwarded_preprocessor_options_respect_order_and_reject_missing_values() {
    let tree = BuildTree::new();
    let flags = [
        "-Wp,-Wall,-MD,a.o.d",
        "-Wp,-MMD,other,-MF,a.o.d",
        "-MD -Wp,-MFa.o.d",
        "-Wp,-MF,a.o.d",
        "-MD -MFa.o.d -Wp,-MF,",
        "-MD -MFa.o.d -Wp,-MD,",
        "-MD -MFa.o.d -Wp,-MT,other",
        "-Wp,-MD,a.o.d,-MFother",
    ];
    let results = flags.map(|f| writes_depfile(&tree, f));

    assert_eq!(
        results,
        [true, true, true, false, false, false, false, false]
    );
}

#[test]
fn secondary_flags_must_preserve_the_object_and_depfile() {
    let tree = BuildTree::new();
    let extra = [
        "-MT a.o",
        "-MQa.o",
        "-MT wrong",
        "-MQwrong",
        "-Xclang -Wall",
        "-Xpreprocessor -MD",
        "-Xclang",
        "-dependency-file other",
    ];
    let results = extra.map(|f| writes_depfile(&tree, &format!("-MMD -MFa.o.d {f}")));

    assert_eq!(
        results,
        [true, true, false, false, true, false, false, false]
    );
}

#[test]
fn forwarded_dependency_flags_invalidate_an_otherwise_matching_command() {
    let tree = BuildTree::new();
    let flags = ["-M", "-MD", "-MM", "-MFpath", "-MTobj", "-MQobj", "-MP"];
    let results = flags.map(|f| writes_depfile(&tree, &format!("-MD -MFa.o.d -Xclang {f}")));

    assert_eq!(results, [false; 7]);
}

#[test]
fn target_may_be_relative_to_cwd_build_or_subdirectory() {
    let tree = BuildTree::new();
    let sub = tree.0.join("sub");
    fs::create_dir_all(sub.join("cwd")).unwrap();
    let obj = sub.join("cwd/a.o");
    let results = ["a.o", "sub/cwd/a.o", "cwd/a.o", "other.o"].map(|target| {
        compile_command_writes_dot_d(
            &tree.0,
            &sub,
            &obj,
            &format!("cd sub/cwd && cc -MD -MFa.o.d -MT {target}"),
        )
    });

    assert_eq!(results, [true, true, true, false]);
}

#[test]
fn dependency_edges_skip_comments_and_preserve_raw_paths_for_every_target() {
    let tree = BuildTree::new();
    let header = tree.write("include/a.h", "");
    let mut table = DepTable::new();
    let text = format!(
        " # ignored.o: ignored.h\n\na.o b.o: {} \\\n dir\\ name.h\n",
        header
            .to_string_lossy()
            .replace('\\', "/")
            .replace(' ', "\\ ")
    );
    collect_make_depfile_edges(&tree.0, &tree.0, &text, &mut table).unwrap();

    let spaced = tree.0.join("dir name.h");
    let deps = BTreeMap::from([
        (canonical_key(&header), vec![header]),
        (canonical_key(&spaced), vec![spaced]),
    ]);
    assert_eq!(
        table,
        BTreeMap::from([
            (canonical_key(&tree.0.join("a.o")), deps.clone()),
            (canonical_key(&tree.0.join("b.o")), deps)
        ])
    );
}

#[test]
fn dot_d_merge_reports_only_nonempty_dependency_edges() {
    let tree = BuildTree::new();
    let obj = tree.0.join("a.o");
    tree.write("a.o.d", "a.o: a.h\na.h:\n");
    tree.write("b.o.d", "b.o:\n");
    let mut deps = BTreeMap::new();
    let merged = [obj, tree.0.join("b.o")]
        .map(|obj| merge_dot_d_deps(&tree.0, &tree.0, &obj, &mut deps).unwrap());

    assert_eq!(merged, [true, false]);
    let path = tree.0.join("a.h");
    assert_eq!(deps, BTreeMap::from([(canonical_key(&path), vec![path])]));
}
