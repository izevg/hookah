use super::*;
use AssignmentDisposition::*;

#[test]
fn inline_recipe_starts_only_after_a_rule_and_keeps_comments_and_assignments() {
    let lines = [
        "unit # note: ;skip",
        "unit: a # note;skip",
        "unit: FLAGS = -g;more # note",
        "FLAGS ::= a;more # note",
        r"C:\unit;part: a\;b $(x:${a=b};#);echo a=b # keep",
        "unit::;run",
        "plain",
    ];
    let parts = lines.map(split_make_header_and_recipe);

    assert_eq!(
        parts,
        [
            ("unit ", None),
            ("unit: a ", None),
            ("unit: FLAGS = -g;more ", None),
            ("FLAGS ::= a;more ", None),
            (r"C:\unit;part: a\;b $(x:${a=b};#)", Some("echo a=b # keep")),
            ("unit::", Some("run")),
            ("plain", None),
        ]
    );
}

#[test]
fn comments_respect_backslash_parity() {
    let lines = [r"\path\#name#end", r"\\#end", r"\\\#name", r"a\"];
    let stripped = lines.map(strip_make_comment);

    assert_eq!(stripped, [r"\path\#name", r"\\", r"\\\#name", r"a\"]);
}

#[test]
fn rule_colons_are_distinct_from_assignments_drives_and_nested_substitutions() {
    let lines = [
        "foo:bar",
        "foo::bar",
        "foo:=bar",
        "foo::=bar",
        "foo = bar:baz",
        r"D:\unit C:/test: dep",
        "ab:/dep",
        "d:dep",
        "2:/dep",
        r"a\:b$(X:${Y}=v): dep",
        "$(incomplete:ref",
    ];
    let rules = lines.map(split_make_rule_header_raw);

    assert_eq!(
        rules,
        [
            Some(("foo", "bar")),
            Some(("foo", "bar")),
            None,
            None,
            None,
            Some((r"D:\unit C:/test", " dep")),
            Some(("ab", "/dep")),
            Some(("d", "dep")),
            Some(("2", "/dep")),
            Some((r"a\:b$(X:${Y}=v)", " dep")),
            None,
        ]
    );
}

#[test]
fn make_keywords_require_directive_boundaries() {
    let lines = [
        "ifeq(a,b)",
        "ifneq 'a' 'b'",
        "ifdef X",
        "else",
        "endif#ok",
        "else ifdef A",
        "ifdef",
        "ifequal",
        "elsewhere",
        "endif:",
    ];
    let directives = lines.map(is_make_conditional_directive);

    assert_eq!(
        directives,
        [
            true, true, true, true, true, true, false, false, false, false
        ]
    );
}

#[test]
fn includes_require_a_filename_and_exclude_rules_and_assignments() {
    let lines = [
        "include foo.mk",
        "-include\tfile",
        "sinclude a",
        "include",
        "include : a",
        "include = a",
    ];
    let includes = lines.map(is_make_include_directive);

    assert_eq!(includes, [true, true, true, false, false, false]);
}

#[test]
fn only_unescaped_dollars_start_expansions() {
    let lines = ["$$(A)", "a$$b", "a$$$(B)", "$@", "x$", "file"];
    let expanded = lines.map(contains_make_expansion);

    assert_eq!(expanded, [false, false, true, true, true, false]);
}

#[test]
fn make_calls_include_eval_but_exclude_variables_and_escaped_dollars() {
    let lines = [
        "a$(shell id)",
        "${my-fn_2\targ}",
        "$(eval)",
        "${eval,x}",
        "$(VAR)",
        "$$(shell id)",
        "$( f)",
        "$",
        "$$$(eval)",
    ];
    let calls = lines.map(has_make_function_call);

    assert_eq!(
        calls,
        [true, true, true, true, false, false, false, false, true]
    );
}

fn assert_assignments(cases: &[(&str, AssignmentDisposition)]) {
    for (line, expected) in cases {
        let actual = inspect_makefile2_assignment(line);
        assert_eq!(&actual, expected, "{line}");
    }
}

#[test]
fn computed_names_allow_only_the_cmake_silence_switch() {
    assert_assignments(&[
        ("$(VERBOSE)MAKESILENT = -s", SafeOrOther),
        ("${VERBOSE}MAKESILENT := --quiet", SafeOrOther),
        ("$(VERBOSE)MAKESILENT != -s", UnsafeSensitive),
        ("$(VERBOSE)MAKESILENT = -f", UnsafeSensitive),
        ("unit: $(VERBOSE)MAKESILENT = -s", UnsafeSensitive),
        ("$(OTHER) = -s", UnsafeSensitive),
        ("$(A:x=y)", NotAssignment),
    ]);
}

#[test]
fn directives_and_qualified_assignments_cannot_replace_dispatch_variables() {
    assert_assignments(&[
        ("include local.mk", UnsafeSensitive),
        ("X = $(shell id)", UnsafeSensitive),
        ("override export define MAKE:=", UnsafeSensitive),
        ("private define X", SafeOrOther),
        ("override SHELL = /bin/sh", UnsafeSensitive),
        ("unit: MAKE = make", UnsafeSensitive),
        ("MAKE != make", UnsafeSensitive),
        ("unit: CXX_FLAGS = -g", SafeOrOther),
        ("unit: ./file=header", NotAssignment),
        ("a.b = ok", SafeOrOther),
        ("=empty", NotAssignment),
    ]);
}

#[test]
fn sensitive_values_are_limited_to_safe_commands_and_silence_flags() {
    assert_assignments(&[
        ("SHELL = /bin/sh", SafeOrOther),
        ("SHELL += /bin/sh", UnsafeSensitive),
        ("SHELL = other", UnsafeSensitive),
        ("MAKE = /bin/gmake", SafeOrOther),
        ("MAKE = make -s", UnsafeSensitive),
        ("MAKE = other", UnsafeSensitive),
        ("MAKEFILES =", SafeOrOther),
        ("MAKEFILES = -s", UnsafeSensitive),
        (".SHELLFLAGS = -s", UnsafeSensitive),
        (".RECIPEPREFIX =", UnsafeSensitive),
        (".ONESHELL =", UnsafeSensitive),
        ("MAKESILENT = -s --no-print-directory", SafeOrOther),
        ("MAKEFLAGS = -f", UnsafeSensitive),
    ]);
}

#[test]
fn cmd_shell_is_allowed_only_on_windows() {
    let expected = if cfg!(windows) {
        SafeOrOther
    } else {
        UnsafeSensitive
    };

    assert_assignments(&[("SHELL = CmD.ExE", expected)]);
}

#[test]
fn make_references_are_detected_even_when_embedded_in_other_tokens() {
    let recipes = ["echo pre$(MAKE)", "env X=${MAKE}", "echo $(MAKESILENT)"];
    let references = recipes.map(|line| recipe_mentions_make_anywhere(&split_recipe_tokens(line)));

    assert_eq!(references, [true, true, false]);
}

#[test]
fn make_words_unescape_hash_and_space_but_keep_windows_separators() {
    let words = split_make_words(r"a\ b c\#d C:\folder\file");

    assert_eq!(words, ["a b", "c#d", r"C:\folder\file"]);
}

#[test]
fn recipe_quotes_preserve_spaces_and_only_double_quotes_process_escapes() {
    let tokens = split_recipe_tokens(r#"cc 'a\b c' "d\" e" next"#);

    assert_eq!(tokens, ["cc", r"a\b c", "d\" e", "next"]);
}

#[test]
fn compile_recipe_expands_nested_target_overrides_before_global_flags() {
    let mut flags = MakeFlagsTable {
        global: HashMap::new(),
        per_target: HashMap::new(),
    };
    parse_make_vars_into(
        "CXX = clang++\nCXX_FLAGS = -O0\nOPT_2 := -O2\n\
        ./a.o b.o: CXX_FLAGS = ${OPT_2} # comment\n\tCXX = ignored\nbad-name = ignored\n= empty",
        &mut flags,
    );
    let recipes = [
        "$(CMAKE_COMMAND) -c",
        "${CMAKE_COMMAND} -c",
        "echo -c",
        "prepare",
        "@+$(CXX) $(CXX_FLAGS) -c café.cpp",
    ]
    .map(String::from);
    let commands = ["a.o", "./b.o", "c.o"]
        .map(|target| extract_make_compile_command(target, &recipes, &flags));

    assert_eq!(flags.global.len(), 3);
    assert_eq!(
        commands,
        [
            Some("clang++ -O2 -c café.cpp".into()),
            Some("clang++ -O2 -c café.cpp".into()),
            Some("clang++ -O0 -c café.cpp".into())
        ]
    );
}

#[test]
fn unresolved_and_recursive_references_cannot_be_used_for_probes() {
    let vars = HashMap::from([("X".into(), "$(X)".into()), ("Y".into(), "${Y}".into())]);
    let results = ["$(X)", "${Y}", "cc $(UNKNOWN)", "cc $(X", "cc $@"]
        .map(|line| expand_make_vars(line, None, &vars));

    assert_eq!(results, [None, None, None, None, Some("cc $@".into())]);
}

#[test]
fn expansion_consumes_adjacent_references_and_preserves_utf8_and_literal_dollars() {
    let vars = HashMap::from([
        ("FIRST".into(), "${NEXT}".into()),
        ("SECOND".into(), "ß".into()),
    ]);

    assert_eq!(
        expand_make_vars_once("é$(FIRST)${SECOND}雪$", None, &vars),
        Some(("é${NEXT}ß雪$".into(), true))
    );
    assert_eq!(
        expand_make_vars_once("é$@雪$", None, &vars),
        Some(("é$@雪$".into(), false))
    );
}
