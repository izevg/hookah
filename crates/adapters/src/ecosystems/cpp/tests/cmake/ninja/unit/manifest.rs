use super::super::unit::Fixture;
use super::*;

#[test]
fn manifest_loads_includes_and_subninjas_once_within_the_build_tree() {
    let fixture = Fixture::new();
    let main = fixture.write(
        "build.ninja",
        "include rules$ file.ninja\ninclude missing.ninja\nsubninja nested/graph.ninja\ninclude ../outside.ninja\n",
    );
    let rules = fixture.write("rules file.ninja", "build library: ARCHIVE\n");
    let nested = fixture.write(
        "nested/graph.ninja",
        "include ./rules$ file.ninja\ninclude build.ninja\nbuild app: LINK library\n",
    );
    fs::write(fixture.root.join("outside.ninja"), "build outside: LINK\n").unwrap();

    let (edges, loaded) = load_ninja_build_edges(&fixture.build, &main).unwrap();

    assert_eq!(loaded, [main, rules, nested]);
    assert_eq!(
        edges
            .into_iter()
            .map(|edge| edge.outputs)
            .collect::<Vec<_>>(),
        [vec!["library"], vec!["app"]]
    );
}

#[test]
fn include_bound_allows_the_last_available_slot() {
    let fixture = Fixture::new();
    let last = fixture.write("last.ninja", "");
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();

    let result = enqueue_ninja_includes(
        &fixture.build,
        &canonical_key(&fixture.build),
        vec!["last.ninja".into()],
        1,
        &mut visited,
        &mut queue,
    );

    assert!(result.is_ok());
    assert_eq!(queue, [last]);
}

#[test]
fn include_bound_rejects_one_file_over_the_limit() {
    let fixture = Fixture::new();
    let main = fixture.write("build.ninja", "");
    fixture.write("extra.ninja", "");
    let mut visited = BTreeSet::from([canonical_key(&main)]);
    let mut queue = VecDeque::new();

    let result = enqueue_ninja_includes(
        &fixture.build,
        &canonical_key(&fixture.build),
        vec!["extra.ninja".into()],
        1,
        &mut visited,
        &mut queue,
    );

    assert!(result.unwrap_err().message().contains("exceeds 1 files"));
}

#[test]
fn parses_continuation_depfile_and_distinct_input_classes() {
    let mut edges = Vec::new();

    let includes = parse_ninja_manifest_into(
        concat!(
            "# Unknown statement ending in a dollar $\n",
            "build main.o | trace: CXX_COMPILER__ main.cpp $\r\n",
            "    flags$ file | config.h || generated\r\n",
            "\tDEP_FILE = main.d\n",
            "build app: LINK main.o cost$$\n",
            "    DEP_FILE_SUFFIX = ignored\n",
            "include rules$ config.ninja\n",
            "subninja nested.ninja\n",
        ),
        &mut edges,
    );

    assert_eq!(includes, ["rules config.ninja", "nested.ninja"]);
    assert_eq!(edges.len(), 2);
    let object = &edges[0];
    assert_eq!(object.outputs, ["main.o"]);
    assert_eq!(object.implicit_outputs, ["trace"]);
    assert_eq!(object.inputs, ["main.cpp", "flags file"]);
    assert_eq!(object.implicit_inputs, ["config.h"]);
    assert_eq!(object.order_only_inputs, ["generated"]);
    assert!(object.has_depfile);
    assert_eq!(edges[1].inputs, ["main.o", "cost$"]);
    assert!(!edges[1].has_depfile);
}

#[test]
fn separator_pair_ignores_escaped_and_single_pipes() {
    let fields = split_first_unescaped_pair("é $|$| | header || generated", '|', '|');

    assert_eq!(fields, Some(("é $|$| | header ", " generated")));
}

#[test]
fn node_keys_distinguish_aliases_absolute_paths_and_relative_paths() {
    assert_eq!(ninja_node_key("app:debug"), "cfg:app:debug");
    assert_eq!(ninja_node_key("/../dir//tmp/../app"), "abs:/dir/app");
    assert_eq!(ninja_node_key("../../dir/../app"), "rel:../../app");
}

#[cfg(unix)]
#[test]
fn absolute_path_can_have_a_colon_without_becoming_a_configuration_alias() {
    assert_eq!(ninja_node_key("/dir/./app:debug"), "abs:/dir/app:debug");
}

#[cfg(windows)]
#[test]
fn drive_prefix_is_not_a_configuration_separator() {
    assert_eq!(ninja_node_key("c:/project/./app"), "abs:c:/project/app");
    assert_eq!(ninja_node_key("c:app"), "abs:c:/app");
}

#[cfg(not(windows))]
#[test]
fn drive_prefix_is_not_a_configuration_separator() {
    assert_eq!(ninja_node_key("c:/project/./app"), "rel:c:/project/app");
}
