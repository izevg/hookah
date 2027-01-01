use super::*;
use crate::ecosystems::cpp::tests::cmake::tests::BuildTree;

fn manifest(text: &str) -> Makefile2 {
    let mut builder = Makefile2Builder::new();
    for line in join_make_continuations(text) {
        builder.process_line(&line);
    }
    builder.finish()
}

#[test]
fn computed_rules_and_disallowed_special_targets_disable_dispatch() {
    let text = [
        "$(target): a",
        "unit: $(deps)",
        "./.IGNORE: unit",
        "dir/../.ONESHELL:",
        ".PHONY unit: a",
        ".PHONY: unit",
    ];
    let safe = text.map(|line| manifest(line).makesilent_safe);

    assert_eq!(safe, [false, false, false, false, false, true]);
}

#[test]
fn allowed_special_targets_end_the_previous_rule_and_reject_inline_make_calls() {
    let special = manifest("unit:;echo build\n.PHONY: unit\n\t@echo special");
    let computed = manifest(".PHONY: unit; $(info computed)");

    assert!(special.makesilent_safe);
    assert_eq!(special.recipes["unit"], ["echo build"]);
    assert!(!computed.makesilent_safe);
}

#[test]
fn one_rule_can_have_multiple_recipe_lines_but_two_recipe_owners_conflict() {
    let same = manifest("unit: a;echo a\n\techo b");
    let conflict = manifest("unit: a;echo a\n./unit: b;echo b");

    assert!(same.makesilent_safe);
    assert!(!conflict.makesilent_safe);
}

#[test]
fn duplicate_dispatch_prerequisites_coalesce_but_distinct_directories_conflict() {
    let prereqs = ["a/rule", "skip", r"a\rule", "b/rule"].map(String::from);
    let dirs = collect_unique_rule_dirs(&prereqs);

    assert_eq!(dirs, ["a", "b"]);
}

#[test]
fn rule_dispatch_requires_exactly_the_expected_goal() {
    let goals = ["unit/all", "other/all", "unit/all extra"];
    let verified = goals.map(|goals| {
        let mf = manifest(&format!(
            "unit/rule:; $(MAKE) -s -f CMakeFiles/Makefile2 {goals}"
        ));
        verify_makefile2_rule_dispatch(&mf, "unit")
    });

    assert_eq!(verified, [true, false, false]);
}

#[test]
fn all_dispatch_requires_an_existing_manifest_and_a_single_matching_build_goal() {
    let tree = BuildTree::new();
    tree.write("unit/build.make", "");
    let recipes = [
        "-funit/build.make unit/build",
        "-fother unit/build",
        "-funit/build.make unit/build extra",
        "-funit/build.make unit/depend",
    ];
    let verified = recipes.map(|args| {
        let mf = manifest(&format!("unit/all:; make {args}"));
        verify_makefile2_all_dispatch(&tree.0, &mf, "unit")
    });

    assert_eq!(verified, [true, false, false, false]);
}

#[test]
fn recursive_make_accepts_joined_manifest_and_silent_flags() {
    let tokens =
        split_recipe_tokens("@$(MAKE) $(MAKESILENT) --file=unit/build.make --quiet unit/build");
    let invocation = parse_recursive_make_invocation(&tokens, true);

    assert_eq!(
        invocation,
        Some(("unit/build.make".into(), vec!["unit/build".into()]))
    );
}

#[test]
fn shell_operators_options_expansions_and_assignments_cannot_be_goals() {
    let args = ["x;cmd", "x|cmd", "-C", "$(VAR)", "${VAR}", "X=1"];
    let rejected = args.map(|arg| {
        let tokens = split_recipe_tokens(&format!("make -f mf {arg}"));
        parse_recursive_make_invocation(&tokens, true).is_none()
    });

    assert_eq!(rejected, [true; 6]);
}

#[test]
fn closure_traverses_recipe_free_aggregators_and_deduplicates_cycles() {
    let tree = BuildTree::new();
    tree.write("lib/build.make", "");
    let mf = manifest(
        "root/all: sub/all\nsub/all: lib/all root/all\n\
        lib/all:; make -f lib/build.make lib/build",
    );
    let dirs = collect_makefile2_closure(&tree.0, &mf, "root").unwrap();

    assert_eq!(dirs, ["root", "lib"]);
}

#[test]
fn aggregators_cannot_be_empty_mixed_or_have_recipes() {
    let rules = [
        "dir/all:",
        "dir/all: child/all file",
        "dir/all: child/all;echo run",
        "dir/all: child/all",
    ];
    let valid = rules.map(|rule| is_makefile2_directory_aggregator(&manifest(rule), "dir"));

    assert_eq!(valid, [false, false, false, true]);
}

#[test]
fn closure_rejects_a_new_directory_at_the_target_limit() {
    let tree = BuildTree::new();
    let mf = manifest("sub/all: child/all");
    let mut visited = BTreeSet::from(["root".into()]);
    let mut queue = VecDeque::new();
    let result = enqueue_makefile2_prereqs(
        &tree.0,
        &mf,
        &["sub/all".into()],
        1,
        &mut visited,
        &mut queue,
    );

    assert!(result.unwrap_err().message().contains("exceeds 1 targets"));
    assert!(queue.is_empty());
}
