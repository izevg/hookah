use super::{Language, Path, SlopConfig, SourceInput, Test, analyze_sources, input};
use hookah_slop::evidence::{
    BodyShape, CommentTag, DecisionKind, HandlerBreadth, PlaceholderKind, SuppressionBreadth,
    SuppressionScope,
};

#[test]
fn a_method_named_catch_does_not_enter_an_exception_handler_body() {
    let text = "function inspect() { return { catch(error) { if (error) repair(); } }; }";
    let files = [input("a.ts", Language::Node, text)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let file = &evidence.files[Path::new("a.ts")];
    let profile = &file.decisions[0];

    assert!(file.handlers.is_empty());
    assert_eq!(
        profile.histogram.get(&(0, DecisionKind::Conditional)),
        Some(&1)
    );
    assert!(
        !profile
            .histogram
            .contains_key(&(1, DecisionKind::Conditional))
    );
}

#[test]
fn final_does_not_change_the_breadth_of_a_java_handler() {
    let text = concat!(
        "class Worker { void run() {",
        "try {} catch (final Exception e) { recover(); }",
        "try {} catch (final IOException | TimeoutException e) { retry(); }",
        "} }",
    );
    let files = [input("Worker.java", Language::Java, text)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let breadth: Vec<_> = evidence.files[Path::new("Worker.java")]
        .handlers
        .iter()
        .map(|site| site.breadth)
        .collect();

    assert_eq!(breadth, [HandlerBreadth::Broad, HandlerBreadth::Specific]);
}

#[test]
fn empty_finally_does_not_create_a_handler_in_javascript_typescript_or_java() {
    let files = [
        input(
            "a.js",
            Language::Node,
            "function f() { try { run(); } finally {} }",
        ),
        input(
            "a.ts",
            Language::Node,
            "function f(): void { try { run(); } finally {} }",
        ),
        input(
            "A.java",
            Language::Java,
            "class A { void f() { try { run(); } finally {} } }",
        ),
    ];

    let (legacy, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    assert!(evidence.files.values().all(|file| file.handlers.is_empty()));
    assert!(
        legacy
            .files
            .iter()
            .all(|file| file.swallowed_error_count == 0)
    );
}

#[test]
fn a_method_named_catch_does_not_create_handler_evidence() {
    let files = [input(
        "a.ts",
        Language::Node,
        "const callbacks = { catch(error) {} };\ntry {} catch (error) {}",
    )];

    let (legacy, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let handlers = &evidence.files[Path::new("a.ts")].handlers;
    assert_eq!(handlers.len(), 1);
    assert_eq!(handlers[0].line, 2);
    assert_eq!(legacy.files[0].swallowed_error_count, 1);
}

#[test]
fn a_known_handler_binding_keeps_its_breadth_when_the_body_is_incomplete() {
    let files = [input("a.ts", Language::Node, "try {} catch (error) {")];

    let (legacy, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let handlers = &evidence.files[Path::new("a.ts")].handlers;
    assert_eq!(handlers.len(), 1);
    assert_eq!(handlers[0].breadth, HandlerBreadth::Broad);
    assert_eq!(handlers[0].body, BodyShape::Unknown);
    assert_eq!(legacy.files[0].swallowed_error_count, 0);
}

#[test]
fn handler_breadth_and_body_shape_are_independent_observations() {
    let files = [
        input(
            "a.ts",
            Language::Node,
            "try {} catch {}\ntry {} catch (e: unknown) { throw e; }\ntry {} catch (e) { console.warn(e); }",
        ),
        input(
            "A.java",
            Language::Java,
            "class A { void f() { try {} catch (Exception e) { return; } try {} catch (IOException | TimeoutException e) {} } }",
        ),
        input(
            "a.py",
            Language::Python,
            "try: run()\nexcept: pass\ntry: run()\nexcept Exception: return None\ntry: run()\nexcept ValueError: raise",
        ),
        input(
            "a.php",
            Language::Php,
            "<?php try {} catch (\\Throwable $e) { ; } try {} catch (Vendor\\Problem $e) { throw $e; }",
        ),
    ];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let sites = |path: &str| {
        evidence.files[Path::new(path)]
            .handlers
            .iter()
            .map(|site| (site.breadth, site.body))
            .collect::<Vec<_>>()
    };

    assert_eq!(
        sites("a.ts"),
        [
            (HandlerBreadth::Bare, BodyShape::Empty),
            (HandlerBreadth::Broad, BodyShape::Rethrow),
            (HandlerBreadth::Broad, BodyShape::LogOnly),
        ]
    );
    assert_eq!(
        sites("A.java"),
        [
            (HandlerBreadth::Broad, BodyShape::Other),
            (HandlerBreadth::Specific, BodyShape::Empty),
        ]
    );
    assert_eq!(
        sites("a.py"),
        [
            (HandlerBreadth::Bare, BodyShape::ExplicitNoop),
            (HandlerBreadth::Broad, BodyShape::SoleLiteralFallback),
            (HandlerBreadth::Specific, BodyShape::Rethrow),
        ]
    );
    assert_eq!(
        sites("a.php"),
        [
            (HandlerBreadth::Broad, BodyShape::ExplicitNoop),
            (HandlerBreadth::Specific, BodyShape::Rethrow),
        ]
    );
}

#[test]
fn one_comment_byte_span_can_carry_several_advisory_tags() {
    let source = "/* === TITLE 🚀 === */\nrun();\n";
    let files = [input("a.ts", Language::Node, source)];

    let (legacy, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let spans = &evidence.files[Path::new("a.ts")].comments.spans;
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].bytes, 0..source.find('\n').unwrap());
    assert_eq!(spans[0].tags, [CommentTag::Banner, CommentTag::Emoji]);
    assert!(spans[0].advisory_only);
    assert_eq!(legacy.files[0].slop_comment_count, 0);
    assert!(legacy.files[0].findings.is_empty());
}

#[test]
fn qualified_handlers_preserve_literal_fallbacks_and_supported_log_calls() {
    let files = [
        input(
            "a.ts",
            Language::Node,
            "function run() { try {} catch (e) { return -1; } }",
        ),
        input(
            "A.java",
            Language::Java,
            "class A { void run() { try {} catch (java.lang.Exception e) { logger.warn(e); } } }",
        ),
        input(
            "a.py",
            Language::Python,
            "try: run()\nexcept (ValueError, BaseException,) as err: logging.exception(err)",
        ),
        input(
            "a.php",
            Language::Php,
            "<?php try {} catch (Throwable) { error_log('error'); }",
        ),
    ];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let handler = |path: &str| {
        let site = evidence.files[Path::new(path)].handlers[0];
        (site.breadth, site.body)
    };

    assert_eq!(
        handler("a.ts"),
        (HandlerBreadth::Broad, BodyShape::SoleLiteralFallback)
    );
    assert_eq!(
        handler("A.java"),
        (HandlerBreadth::Broad, BodyShape::LogOnly)
    );
    assert_eq!(handler("a.py"), (HandlerBreadth::Broad, BodyShape::LogOnly));
    assert_eq!(
        handler("a.php"),
        (HandlerBreadth::Broad, BodyShape::LogOnly)
    );
}

#[test]
fn four_sequential_decisions_have_less_load_than_four_nested_decisions() {
    let files = [
        input(
            "flat.ts",
            Language::Node,
            "function flat() { if (a) {} if (b) {} if (c) {} if (d) {} }",
        ),
        input(
            "deep.ts",
            Language::Node,
            "function deep() { if (a) { if (b) { if (c) { if (d) {} } } } }",
        ),
    ];

    let (legacy, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let flat = &evidence.files[Path::new("flat.ts")].decisions[0];
    let deep = &evidence.files[Path::new("deep.ts")].decisions[0];

    assert_eq!(
        legacy
            .files
            .iter()
            .map(|file| file.functions[0].cc)
            .collect::<Vec<_>>(),
        [5, 5]
    );
    assert_eq!((flat.event_count, flat.load), (4, Some(4)));
    assert_eq!((deep.event_count, deep.load), (4, Some(10)));
    assert_eq!(
        flat.histogram.get(&(0, DecisionKind::Conditional)),
        Some(&4)
    );
    assert_eq!(
        deep.histogram.get(&(3, DecisionKind::Conditional)),
        Some(&1)
    );
}

#[test]
fn twelve_switch_arms_stay_at_one_body_depth() {
    let arms: String = (0..12).map(|n| format!("case {n}: visit();\n")).collect();
    let switch = format!("function pick(n) {{ switch (n) {{ {arms} }} }}");
    let nested = format!(
        "function nested() {{ {} {} }}",
        "if (a) { ".repeat(12),
        "}".repeat(12)
    );
    let files = [
        input("switch.ts", Language::Node, &switch),
        input("nested.ts", Language::Node, &nested),
    ];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let switch = &evidence.files[Path::new("switch.ts")].decisions[0];
    let nested = &evidence.files[Path::new("nested.ts")].decisions[0];
    assert_eq!(switch.histogram.get(&(1, DecisionKind::Arm)), Some(&12));
    assert_eq!((switch.event_count, switch.load), (12, Some(24)));
    assert_eq!((nested.event_count, nested.load), (12, Some(78)));
}

#[test]
fn a_complete_profile_accounts_for_each_distinct_decision_kind_in_cc() {
    let text = concat!(
        "function find(values) {\n",
        "  for (const value of values) {\n",
        "    try { return value?.ready ? value.total ?? 0 : 1; }\n",
        "    catch (error) { continue; }\n",
        "  }\n",
        "}\n",
    );
    let files = [input("a.ts", Language::Node, text)];

    let (legacy, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let profile = &evidence.files[Path::new("a.ts")].decisions[0];

    assert_eq!(
        profile
            .histogram
            .iter()
            .map(|(&key, &count)| (key, count))
            .collect::<Vec<_>>(),
        [
            ((0, DecisionKind::Loop), 1),
            ((1, DecisionKind::Handler), 1),
            ((2, DecisionKind::ConditionalExpression), 1),
            ((2, DecisionKind::Nullish), 1),
            ((2, DecisionKind::OptionalAccess), 1),
        ]
    );
    assert!(profile.complete);
    assert_eq!(
        profile.event_count,
        u64::from(legacy.files[0].functions[0].cc - 1)
    );
    assert_eq!(profile.load, Some(12));
}

#[test]
fn an_inline_python_suite_increases_decision_depth_after_the_colon() {
    let files = [input(
        "a.py",
        Language::Python,
        "def f():\n    if a and b: return b or c\n    return c and d\n",
    )];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let profile = &evidence.files[Path::new("a.py")].decisions[0];

    assert_eq!(
        profile.histogram.get(&(0, DecisionKind::Conditional)),
        Some(&1)
    );
    assert_eq!(profile.histogram.get(&(0, DecisionKind::Logical)), Some(&2));
    assert_eq!(profile.histogram.get(&(1, DecisionKind::Logical)), Some(&1));
    assert_eq!(profile.load, Some(5));
}

#[test]
fn an_unbraced_body_keeps_its_depth_through_its_last_recognized_token() {
    let files = [input(
        "a.ts",
        Language::Node,
        "function f() {\n  if (allowed) current?.\n}",
    )];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let profile = &evidence.files[Path::new("a.ts")].decisions[0];

    assert_eq!(
        profile.histogram.get(&(1, DecisionKind::OptionalAccess)),
        Some(&1)
    );
    assert_eq!(profile.load, Some(3));
}

#[test]
fn headers_use_parent_depth_and_nested_functions_reset_in_both_syntax_families() {
    let files = [
        input(
            "a.ts",
            Language::Node,
            "function outer() { if (a && b) { function inner() { if (c) {} } if (d) {} } }",
        ),
        input(
            "a.py",
            Language::Python,
            "def outer():\n    if a and b:\n        def inner():\n            if c: pass\n        if d: pass\n",
        ),
    ];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let profiles: Vec<_> = evidence
        .files
        .values()
        .map(|file| {
            let outer = &file.decisions[0];
            let inner = &file.decisions[1];
            (
                outer.load,
                outer.histogram.get(&(0, DecisionKind::Logical)),
                inner.load,
                outer.function_index,
                inner.function_index,
            )
        })
        .collect();

    assert_eq!(profiles, [(Some(4), Some(&1), Some(1), 0, 1); 2]);
}

#[test]
fn a_closing_brace_cannot_turn_an_orphan_catch_into_a_handler() {
    let text = concat!(
        "function ordinary() {}\n",
        "catch (orphan) {}\n",
        "catch (another) {}\n",
        "try {} catch (valid) {}\n",
        "function end() {}\n",
        "catch (truncated) {",
    );
    let files = [input("a.ts", Language::Node, text)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let lines: Vec<_> = evidence.files[Path::new("a.ts")]
        .handlers
        .iter()
        .map(|site| site.line)
        .collect();

    assert_eq!(lines, [4]);
}

#[test]
fn python_except_requires_a_try_or_an_already_valid_except_suite() {
    let text = concat!(
        "if ready:\n",
        "    run()\n",
        "except Invalid: pass\n",
        "except AlsoInvalid: pass\n",
        "try: run()\n",
        "except Valid: pass\n",
        "finally: release()\n",
        "except TooLate: pass\n",
    );
    let files = [input("a.py", Language::Python, text)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let lines: Vec<_> = evidence.files[Path::new("a.py")]
        .handlers
        .iter()
        .map(|site| site.line)
        .collect();

    assert_eq!(lines, [6]);
}

#[test]
fn php_finally_keeps_legacy_nesting_without_becoming_a_handler() {
    let text = concat!(
        "<?php\n",
        "function handle() { try {} catch (Throwable $e) { if ($retry) { run(); } } }\n",
        "function cleanup() { try {} finally { if ($ready) { release(); } } }\n",
    );
    let files = [input("a.php", Language::Php, text)];

    let (legacy, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let nesting: Vec<_> = legacy.files[0]
        .functions
        .iter()
        .map(|function| function.max_nesting)
        .collect();

    assert_eq!(nesting, [1, 2]);
    assert_eq!(evidence.files[Path::new("a.php")].handlers.len(), 1);
}

#[test]
fn explicit_placeholders_require_production_code_and_recognized_bodies() {
    let rust = r#"fn run() { todo!(); unimplemented!("why"); }
fn quoted() { "todo!()"; /* unimplemented!(); */ quote!{ todo!() }; my::todo!(); }
#[cfg(test)] fn tests() { todo!(); }"#;
    let files = [
        input("a.rs", Language::Rust, rust),
        SourceInput {
            role: Test,
            ..input("a_test.rs", Language::Rust, rust)
        },
        input(
            "a.py",
            Language::Python,
            "def implement():\n    raise NotImplementedError()\n@abc.abstractmethod\ndef contract():\n    raise NotImplementedError\ndef real():\n    audit(); raise NotImplementedError\n",
        ),
        input(
            "A.java",
            Language::Java,
            "class A { void run() { throw new UnsupportedOperationException(); } void real() { audit(); throw new UnsupportedOperationException(); } }",
        ),
    ];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let kinds = |path: &str| {
        evidence.files[Path::new(path)]
            .placeholders
            .iter()
            .map(|site| site.kind)
            .collect::<Vec<_>>()
    };

    assert_eq!(
        kinds("a.rs"),
        [
            PlaceholderKind::RustTodo,
            PlaceholderKind::RustUnimplemented
        ]
    );
    assert!(kinds("a_test.rs").is_empty());
    assert_eq!(kinds("a.py"), [PlaceholderKind::PythonNotImplemented]);
    assert_eq!(kinds("A.java"), [PlaceholderKind::UnsupportedOperation]);
}

#[test]
fn suppression_breadth_and_scope_preserve_unique_affected_code_lines() {
    let files = [
        input(
            "a.ts",
            Language::Node,
            "/* eslint-disable */\nlet a = 1; // eslint-disable-line no-undef\n\n/* eslint-disable-next-line no-unused-vars */\nlet b = 2;\n",
        ),
        input(
            "a.py",
            Language::Python,
            "a = 1 # type: ignore[assignment]\nb = 2 # type: ignore\n",
        ),
        input("a.rs", Language::Rust, "#![allow(dead_code)]\nfn a() {}\n"),
    ];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let js = &evidence.files[Path::new("a.ts")].suppressions;
    let py = &evidence.files[Path::new("a.py")].suppressions;
    let rs = &evidence.files[Path::new("a.rs")].suppressions;
    assert_eq!(
        (js.sites[0].scope, &js.sites[0].breadth),
        (SuppressionScope::File, &SuppressionBreadth::Blanket)
    );
    assert_eq!(
        (js.sites[1].scope, &js.sites[1].breadth),
        (
            SuppressionScope::Line(2),
            &SuppressionBreadth::Named(vec!["no-undef".into()])
        )
    );
    assert_eq!(js.affected_code_lines, [2, 5]);
    assert_eq!(
        (py.sites[1].scope, &py.sites[1].breadth),
        (SuppressionScope::Line(2), &SuppressionBreadth::Blanket)
    );
    assert_eq!(py.affected_code_lines, [1, 2]);
    assert_eq!(
        (rs.sites[0].scope, &rs.sites[0].breadth),
        (
            SuppressionScope::File,
            &SuppressionBreadth::Named(vec!["dead_code".into()])
        )
    );
    assert_eq!(rs.affected_code_lines, [1, 2]);
}

#[test]
fn an_incomplete_lexer_or_delimiter_scan_marks_the_measured_profile_incomplete() {
    let function = "function f() { if (a) {} }";
    let comment = format!("{function} /* unfinished");
    let group = format!("{function} function g() {{");
    let files = [
        input("comment.ts", Language::Node, &comment),
        input("group.ts", Language::Node, &group),
    ];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    let observed: Vec<_> = evidence
        .files
        .values()
        .map(|file| {
            let profile = &file.decisions[0];
            (profile.complete, profile.event_count, profile.load)
        })
        .collect();
    assert_eq!(observed, [(false, 1, Some(1)); 2]);
}

#[test]
fn handler_classification_abstains_on_unknown_type_and_keeps_other_bodies() {
    let text = concat!(
        "function f() {\n",
        "  try {} catch (e) { return !0; }\n",
        "  try {} catch ({message}) { return +other; }\n",
        "  try {} catch (e) { other.warn(e); }\n",
        "  try {} catch (e) { console.unknown(e); }\n",
        "  try {} catch (e) { console.warn(call(e)); }\n",
        "}\n",
    );
    let files = [input("a.ts", Language::Node, text)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let handlers: Vec<_> = evidence.files[Path::new("a.ts")]
        .handlers
        .iter()
        .map(|site| (site.breadth, site.body))
        .collect();

    assert_eq!(
        handlers,
        [
            (HandlerBreadth::Broad, BodyShape::Other),
            (HandlerBreadth::Unknown, BodyShape::Other),
            (HandlerBreadth::Broad, BodyShape::Other),
            (HandlerBreadth::Broad, BodyShape::Other),
            (HandlerBreadth::Broad, BodyShape::LogOnly),
        ]
    );
}

#[test]
fn non_handler_catch_spellings_do_not_increment_cc_histogram_or_load() {
    let baseline_js = concat!(
        "function inspect(x) {\n",
        "  if (x) return 1;\n",
        "  return { value: 42 };\n",
        "}\n",
    );
    let catch_key_js = baseline_js.replace("value: 42", "catch: 42");
    let method_js = concat!(
        "function host() {\n",
        "  const obj = { catch(e) { return e; } };\n",
        "  return obj.catch(1);\n",
        "}\n",
    );
    let orphan_js = concat!(
        "function orphan(x) {\n",
        "  if (x) return 1;\n",
        "  catch (e) { return e; }\n",
        "}\n",
    );
    let genuine_js = concat!(
        "function genuine(x) {\n",
        "  if (x) return 1;\n",
        "  try { run(); } catch (e) { return e; }\n",
        "}\n",
    );
    let config = SlopConfig::default();

    let (base_proj, base_ev) =
        analyze_sources(&[input("a.js", Language::Node, baseline_js)], &config).unwrap();
    let (key_proj, key_ev) =
        analyze_sources(&[input("a.js", Language::Node, &catch_key_js)], &config).unwrap();
    let (method_proj, method_ev) =
        analyze_sources(&[input("a.js", Language::Node, method_js)], &config).unwrap();
    let (orphan_proj, orphan_ev) =
        analyze_sources(&[input("a.js", Language::Node, orphan_js)], &config).unwrap();
    let (real_proj, real_ev) =
        analyze_sources(&[input("a.js", Language::Node, genuine_js)], &config).unwrap();

    assert_eq!(
        key_proj.files[0].functions[0].cc,
        base_proj.files[0].functions[0].cc
    );
    assert_eq!(
        key_ev.files[Path::new("a.js")].decisions[0],
        base_ev.files[Path::new("a.js")].decisions[0]
    );
    assert!(key_ev.files[Path::new("a.js")].handlers.is_empty());

    assert_eq!(method_proj.files[0].functions[0].cc, 1);
    assert_eq!(
        method_ev.files[Path::new("a.js")].decisions[0].load,
        Some(0)
    );
    assert!(method_ev.files[Path::new("a.js")].handlers.is_empty());

    assert_eq!(orphan_proj.files[0].functions[0].cc, 2);
    assert_eq!(
        orphan_ev.files[Path::new("a.js")].decisions[0].load,
        Some(1)
    );
    assert!(orphan_ev.files[Path::new("a.js")].handlers.is_empty());

    assert_eq!(real_proj.files[0].functions[0].cc, 3);
    assert_eq!(real_ev.files[Path::new("a.js")].handlers.len(), 1);
    assert_eq!(
        real_ev.files[Path::new("a.js")].decisions[0]
            .histogram
            .get(&(0, DecisionKind::Handler)),
        Some(&1)
    );
}

#[test]
fn wrapped_unbraced_continuation_preserves_depth_and_load_while_terminated_statement_resets() {
    let single_line = "function f(ok, ready) {\n  if (ok) return ready && check();\n}\n";
    let wrapped = "function f(ok, ready) {\n  if (ok) return ready\n    && check();\n}\n";
    let terminated =
        "function f(ok, ready) {\n  if (ok) return ready\n  const other = ready && check();\n}\n";
    let config = SlopConfig::default();

    let (_, single_ev) =
        analyze_sources(&[input("a.ts", Language::Node, single_line)], &config).unwrap();
    let (_, wrapped_ev) =
        analyze_sources(&[input("a.ts", Language::Node, wrapped)], &config).unwrap();
    let (_, term_ev) =
        analyze_sources(&[input("a.ts", Language::Node, terminated)], &config).unwrap();

    let single_prof = &single_ev.files[Path::new("a.ts")].decisions[0];
    let wrapped_prof = &wrapped_ev.files[Path::new("a.ts")].decisions[0];
    let term_prof = &term_ev.files[Path::new("a.ts")].decisions[0];

    assert_eq!(single_prof.load, Some(3));
    assert_eq!(wrapped_prof.load, Some(3));
    assert_eq!(wrapped_prof.histogram, single_prof.histogram);
    assert_eq!(
        wrapped_prof.histogram.get(&(1, DecisionKind::Logical)),
        Some(&1)
    );
    assert_eq!(term_prof.load, Some(2));
    assert_eq!(
        term_prof.histogram.get(&(0, DecisionKind::Logical)),
        Some(&1)
    );
}

#[test]
fn cpp_catch_handlers_classify_breadth_and_body_shapes() {
    let text = concat!(
        "void run() {\n",
        "    try { work(); } catch (...) {}\n",
        "    try { work(); } catch (const std::exception& e) { return; }\n",
        "    try { work(); } catch (const MyError& e) { throw; }\n",
        "    try { work(); } catch (const std::runtime_error& e) { recover(e); }\n",
        "}\n",
    );
    let files = [input("src/run.cpp", Language::Cpp, text)];

    let (legacy, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let sites: Vec<_> = evidence.files[Path::new("src/run.cpp")]
        .handlers
        .iter()
        .map(|site| (site.line, site.breadth, site.body))
        .collect();

    assert_eq!(
        sites,
        [
            (2, HandlerBreadth::Broad, BodyShape::Empty),
            (3, HandlerBreadth::Broad, BodyShape::Other),
            (4, HandlerBreadth::Specific, BodyShape::Rethrow),
            (5, HandlerBreadth::Specific, BodyShape::Other),
        ]
    );
    assert_eq!(legacy.files[0].swallowed_error_count, 1);
    assert!(
        legacy.files[0]
            .findings
            .iter()
            .any(|f| f.rule.as_deref() == Some("slop/swallowed-error"))
    );
}
