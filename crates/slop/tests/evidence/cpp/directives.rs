use std::path::Path;

use hookah_domain::slop::{AnalysisState, EvidenceVector, SlopConfig};
use hookah_slop::analyze_sources;
use hookah_slop::evidence::{BodyShape, HandlerBreadth, Language, SuppressionBreadth};

use super::super::input;
use super::{cpp_decisions, file_slop};

#[test]
fn cpp_preprocessor_directives_never_count_as_decisions_or_phantom_functions() {
    let config = SlopConfig::default();
    let source = concat!(
        "#define WRAP(x) \\\n",
        "  int phantom(int a) { if (a) return x; return 0; }\n",
        "int score(int x) {\n",
        "#if defined(X) && defined(Y)\n",
        "#elif defined(Z) || defined(W)\n",
        "#endif\n",
        "  return x;\n",
        "}\n",
    );
    let files = [input("src/pp.cpp", Language::Cpp, source)];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    let summary: Vec<_> = project.files[0]
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc))
        .collect();
    assert_eq!(summary, [("score", 1)]);
}

#[test]
fn cpp_line_spliced_keywords_and_continued_pragmas_retain_semantics() {
    let config = SlopConfig::default();
    let source = concat!(
        "#pragma clang diagnostic \\\n",
        "  ignored \"-Wunused-variable\"\n",
        "void f() {\n",
        "  tr\\\n",
        "y {\n",
        "    throw 42;\n",
        "  } ca\\\n",
        "tch (...) {}\n",
        "}\n",
    );
    let files = [input("src/spliced.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    assert_eq!(project.files[0].functions.len(), 1);
    assert_eq!(project.files[0].functions[0].name, "f");
    assert_eq!(project.files[0].swallowed_error_count, 1);
    assert_eq!(project.files[0].escape_count, 1);
    let file_ev = &evidence.files[Path::new("src/spliced.cpp")];
    assert_eq!(file_ev.handlers.len(), 1);
    assert_eq!(file_ev.handlers[0].breadth, HandlerBreadth::Broad);
    assert_eq!(file_ev.handlers[0].body, BodyShape::Empty);
    assert_eq!(file_ev.suppressions.sites.len(), 1);
    assert_eq!(
        file_ev.suppressions.sites[0].breadth,
        SuppressionBreadth::Named(vec!["-Wunused-variable".into()])
    );
}

#[test]
fn cpp_directives_between_try_catch_and_signature_preserve_functions_and_handlers() {
    let config = SlopConfig::default();
    let catch_decisions = cpp_decisions("e", 16);
    let fn_try_src = format!(
        "int score(int x) try {{ throw x; }}\n#if 1\ncatch(int e) {{\n{catch_decisions}  return 0;\n}}\n#endif\n"
    );
    let guarded_catch_src = concat!(
        "void f() {\n",
        "  try { throw 1; }\n",
        "#if 1\n",
        "  catch (...) {}\n",
        "#endif\n",
        "}\n",
    );
    let sig_decisions = cpp_decisions("x", 16);
    let split_sig_src =
        format!("int score\n#if 1\n(int x)\n#endif\n{{\n{sig_decisions}  return x;\n}}\n");
    let files = [
        input("src/fn_try.cpp", Language::Cpp, &fn_try_src),
        input("src/guarded_catch.cpp", Language::Cpp, guarded_catch_src),
        input("src/split_sig.cpp", Language::Cpp, &split_sig_src),
    ];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    let fn_try = &project.files[0];
    assert_eq!(fn_try.state, AnalysisState::Complete);
    assert_eq!(fn_try.functions.len(), 1);
    assert_eq!(fn_try.functions[0].name, "score");
    assert_eq!(fn_try.functions[0].cc, 18);
    assert_eq!(
        evidence.files[Path::new("src/fn_try.cpp")].handlers.len(),
        1
    );

    let guarded = &project.files[1];
    assert_eq!(guarded.state, AnalysisState::Complete);
    assert_eq!(guarded.swallowed_error_count, 1);
    let g_handlers = &evidence.files[Path::new("src/guarded_catch.cpp")].handlers;
    assert_eq!(g_handlers.len(), 1);
    assert_eq!(g_handlers[0].breadth, HandlerBreadth::Broad);
    assert_eq!(g_handlers[0].body, BodyShape::Empty);

    let split_sig = &project.files[2];
    assert_eq!(split_sig.state, AnalysisState::Complete);
    assert_eq!(split_sig.functions.len(), 1);
    assert_eq!(split_sig.functions[0].name, "score");
    assert_eq!(split_sig.functions[0].cc, 17);
}

#[test]
fn cpp_literal_conditional_branches_drop_inactive_signatures_and_decisions() {
    let config = SlopConfig::default();
    let d16 = cpp_decisions("x", 16);
    let d8 = cpp_decisions("x", 8);
    let sig_branch =
        format!("int score\n#if 1\n(int x)\n#else\n(long x)\n#endif\n{{\n{d16}  return x;\n}}\n");
    let dead_if_zero = format!("int score(int x) {{\n#if 0\n{d16}#endif\n  return x;\n}}\n");
    let split_body =
        format!("int score(int x) {{\n#if 1\n{d8}#else\n{d8}#endif\n  return x;\n}}\n");
    let unknown_sig =
        format!("int score\n#if FOO\n(int x)\n#else\n(long x)\n#endif\n{{\n{d8}  return x;\n}}\n");
    let files = [
        input("src/sig_branch.cpp", Language::Cpp, &sig_branch),
        input("src/dead_zero.cpp", Language::Cpp, &dead_if_zero),
        input("src/split_body.cpp", Language::Cpp, &split_body),
        input("src/unknown_sig.cpp", Language::Cpp, &unknown_sig),
    ];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    let sig_file = file_slop(&project, "src/sig_branch.cpp");
    assert_eq!(sig_file.state, AnalysisState::Complete);
    assert_eq!(sig_file.functions.len(), 1);
    assert_eq!(sig_file.functions[0].name, "score");
    assert_eq!(sig_file.functions[0].cc, 17);

    let dead_file = file_slop(&project, "src/dead_zero.cpp");
    assert_eq!(dead_file.state, AnalysisState::Complete);
    assert_eq!(dead_file.functions.len(), 1);
    assert_eq!(dead_file.functions[0].cc, 1);

    let split_file = file_slop(&project, "src/split_body.cpp");
    assert_eq!(split_file.state, AnalysisState::Complete);
    assert_eq!(split_file.functions.len(), 1);
    assert_eq!(split_file.functions[0].cc, 9);

    assert!(matches!(
        file_slop(&project, "src/unknown_sig.cpp").state,
        AnalysisState::Incomplete(_)
    ));
}

#[test]
fn cpp_split_digraph_directives_inside_body_never_count_as_decisions() {
    let config = SlopConfig::default();
    let split_pairs: String = (0..16)
        .map(|i| format!("%\\\n:if defined(P{i})\n%\\\r\n:endif\n"))
        .collect();
    let source = format!(
        "%:define WRAP(x) \\\n  int phantom(int a) {{ if (a) return x; return 0; }}\nint score(int x) {{\n{split_pairs}  return 0;\n}}\n"
    );
    let files = [input("src/digraph.cpp", Language::Cpp, &source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    let file = &project.files[0];
    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].name, "score");
    assert_eq!(file.functions[0].cc, 1);
    assert!(file.findings.is_empty());
    let decisions = &evidence.files[Path::new("src/digraph.cpp")].decisions;
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].load, Some(0));
}

#[test]
fn cpp_line_spliced_logical_operators_preserve_decisions_for_lf_and_crlf() {
    let config = SlopConfig::default();
    let lf_expr = format!("x{}", " &\\\n& x".repeat(16));
    let crlf_expr = format!("x{}", " &\\\r\n& x".repeat(16));
    let or_expr = format!("x{}", " |\\\n| x".repeat(4));
    let lf_src = format!("int score(int x) {{ return {lf_expr}; }}\n");
    let crlf_src = format!("int score(int x) {{ return {crlf_expr}; }}\r\n");
    let or_src = format!("int score_or(int x) {{ return {or_expr}; }}\n");
    let files = [
        input("src/lf.cpp", Language::Cpp, &lf_src),
        input("src/crlf.cpp", Language::Cpp, &crlf_src),
        input("src/or.cpp", Language::Cpp, &or_src),
    ];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    assert_eq!(project.files[0].functions[0].cc, 17);
    assert_eq!(project.files[1].state, AnalysisState::Complete);
    assert_eq!(project.files[1].functions[0].cc, 17);
    assert_eq!(project.files[2].state, AnalysisState::Complete);
    assert_eq!(project.files[2].functions[0].cc, 5);
}

fn analyze_guarded_cpp_full(cond: &str) -> (hookah_domain::slop::FileSlop, Option<u64>, u32) {
    let config = SlopConfig::default();
    let d16 = cpp_decisions("x", 16);
    let src = format!("int score(int x) {{\n#if {cond}\n{d16}#endif\n  return x;\n}}\n");
    let files = [input("src/cond.cpp", Language::Cpp, &src)];
    let (project, evidence) = analyze_sources(&files, &config).unwrap();
    let load = evidence.files[Path::new("src/cond.cpp")]
        .decisions
        .first()
        .and_then(|d| d.load);
    let excess = EvidenceVector::from_project(&project, &Default::default(), &config, None)
        .summary()
        .structural_excess;
    (project.files.into_iter().next().unwrap(), load, excess)
}

fn analyze_guarded_cpp(cond: &str) -> (hookah_domain::slop::FileSlop, Option<u64>) {
    let (file, load, _) = analyze_guarded_cpp_full(cond);
    (file, load)
}

#[test]
fn cpp_if_precedence_eq_over_gt_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("1 == 2 > 1");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert!(!file.findings.is_empty());
}

#[test]
fn cpp_if_precedence_eq_over_lt_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("0 == 1 < 2");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_signed_unsigned_promotion_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("-1 < 1U");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_char_literal_zero_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("'0'");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert!(!file.findings.is_empty());
}

#[test]
fn cpp_if_char_literal_nul_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("'\\0'");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_arithmetic_zero_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("1 - 1");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_short_circuit_and_false_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("0 && defined(DEBUG)");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_short_circuit_or_true_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("1 || defined(DEBUG)");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert!(!file.findings.is_empty());
}

#[test]
fn cpp_if_simple_balanced_macro_guard_stays_complete_and_active() {
    let (file, load) = analyze_guarded_cpp("defined(X)");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_division_by_zero_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("1 / 0");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_syntax_error_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("1 +");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_lt_true_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("1 < 2");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert!(!file.findings.is_empty());
}

#[test]
fn cpp_if_lt_false_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("2 < 1");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_le_true_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("1 <= 1");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_le_false_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("2 <= 1");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
}

#[test]
fn cpp_if_gt_true_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("2 > 1");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_gt_false_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("1 > 2");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
}

#[test]
fn cpp_if_ge_true_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("2 >= 2");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_ge_false_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("1 >= 2");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
}

#[test]
fn cpp_if_eq_true_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("2 == 2");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_ne_true_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("1 != 2");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_ne_false_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("2 != 2");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
}

#[test]
fn cpp_if_ternary_true_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("1 ? 1 : 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert_eq!(file.findings.len(), 1);
}

#[test]
fn cpp_if_ternary_false_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("0 ? 1 : 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_ternary_common_unsigned_type_lt_zero_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("(1 ? -1 : 0U) < 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_ternary_common_unsigned_type_gt_zero_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("(1 ? -1 : 0U) > 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert_eq!(file.findings.len(), 1);
}

#[test]
fn cpp_if_ternary_common_unsigned_type_from_unevaluated_then_keeps_active_branch() {
    let (file, load) = analyze_guarded_cpp("(0 ? 0U : -1) > 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert_eq!(file.findings.len(), 1);
}

#[test]
fn cpp_if_ternary_common_unsigned_type_from_unevaluated_mul_drops_inactive_branch() {
    let (file, load) = analyze_guarded_cpp("(1 ? -1 : 0U * 2) < 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_ternary_short_circuits_unevaluated_division_by_zero() {
    let (file, load) = analyze_guarded_cpp("0 ? 1/0 : 1");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert_eq!(file.findings.len(), 1);
}

#[test]
fn cpp_if_ternary_unknown_unevaluated_arm_type_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("(1 ? -1 : UNKNOWN_MACRO) < 0");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_high_bit_hex_ordinary_char_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("'\\xff' < 0");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_high_bit_octal_ordinary_char_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("'\\377' > 0");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_unknown_guard_followed_by_elif_zero_drops_dead_arm() {
    let config = SlopConfig::default();
    let d16 = cpp_decisions("x", 16);
    let src =
        format!("int score(int x) {{\n#if defined(X)\n#elif 0\n{d16}#endif\n  return x;\n}}\n");
    let files = [input("src/dead_elif.cpp", Language::Cpp, &src)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    let file = &project.files[0];
    let load = evidence.files[Path::new("src/dead_elif.cpp")]
        .decisions
        .first()
        .and_then(|d| d.load);
    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_unknown_guard_exhausted_by_elif_one_drops_dead_else_arm() {
    let config = SlopConfig::default();
    let d16 = cpp_decisions("x", 16);
    let src = format!(
        "int score(int x) {{\n#if defined(X)\n#elif 1\n#else\n{d16}#endif\n  return x;\n}}\n"
    );
    let files = [input("src/dead_else.cpp", Language::Cpp, &src)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    let file = &project.files[0];
    let load = evidence.files[Path::new("src/dead_else.cpp")]
        .decisions
        .first()
        .and_then(|d| d.load);
    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_ternary_macro_condition_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("(defined(X) ? -1 : 0U) < 0");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_ternary_selected_macro_then_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("(1 ? defined(X) : 0U) < 0");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_ternary_selected_macro_else_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("(0 ? 0U : UNKNOWN_MACRO) < 0");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_negated_and_compound_macro_guards_stay_complete() {
    let (file, load) = analyze_guarded_cpp("!defined(X) && defined(Y)");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_signed_lt_wide_hex_char_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("-1 < L'\\xff'");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_signed_gt_wide_octal_char_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("-1 > L'\\377'");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_ternary_wide_char_common_type_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("(1 ? -1 : L'\\xff') < 0");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_ternary_ordinary_char_common_type_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("(1 ? -1 : '0') < 0");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_signed_gt_ordinary_char_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("-1 > '0'");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

#[test]
fn cpp_if_mixed_ordinary_and_wide_char_signedness_marks_evidence_incomplete() {
    let (file, _) = analyze_guarded_cpp("(-1 < '0') == (-1 < L'\\xff')");

    assert!(matches!(file.state, AnalysisState::Incomplete(_)));
}

fn analyze_guarded_cpp_state_and_partial(cond: &str) -> (AnalysisState, bool) {
    let config = SlopConfig::default();
    let d16 = cpp_decisions("x", 16);
    let src = format!("int score(int x) {{\n#if {cond}\n{d16}#endif\n  return x;\n}}\n");
    let files = [input("src/cond.cpp", Language::Cpp, &src)];
    let (project, _) = analyze_sources(&files, &config).unwrap();
    let partial =
        EvidenceVector::from_project(&project, &Default::default(), &config, None).partial();
    (project.files[0].state.clone(), partial)
}

#[test]
fn cpp_if_both_unsigned_mixed_char_and_guard_marks_evidence_incomplete() {
    let (state, partial) = analyze_guarded_cpp_state_and_partial("(-1 > '0') && (-1 > L'\\xff')");

    assert!(matches!(state, AnalysisState::Incomplete(_)));
    assert!(partial);
}

#[test]
fn cpp_if_both_unsigned_mixed_char_or_guard_marks_evidence_incomplete() {
    let (state, partial) = analyze_guarded_cpp_state_and_partial("(-1 < '0') || (-1 < L'\\xff')");

    assert!(matches!(state, AnalysisState::Incomplete(_)));
    assert!(partial);
}

#[test]
fn cpp_if_ordinary_char_ascii_equality_stays_complete() {
    let (file, load) = analyze_guarded_cpp("'0' == 48");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_ordinary_char_nul_equality_stays_complete() {
    let (file, load) = analyze_guarded_cpp("'\\0' == 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_ordinary_char_ascii_ordering_stays_complete() {
    let (file, load) = analyze_guarded_cpp("'a' < 'z'");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_wide_char_ascii_equality_stays_complete() {
    let (file, load) = analyze_guarded_cpp("L'A' == 65");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
}

#[test]
fn cpp_if_ternary_unevaluated_left_shift_unsigned_lt_zero_drops_inactive_branch() {
    let (file, load, excess) = analyze_guarded_cpp_full("(1 ? -1 : 0U << 1) < 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(load, Some(0));
    assert_eq!(excess, 0);
    assert!(file.findings.is_empty());
}

#[test]
fn cpp_if_ternary_unevaluated_left_shift_unsigned_gt_zero_keeps_active_branch() {
    let (file, load, excess) = analyze_guarded_cpp_full("(1 ? -1 : 0U << 1) > 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert_eq!(excess, 7);
    assert_eq!(file.findings.len(), 1);
}

#[test]
fn cpp_if_ternary_unevaluated_right_shift_unsigned_gt_zero_keeps_active_branch() {
    let (file, load, excess) = analyze_guarded_cpp_full("(0 ? 1U >> 1 : -1) > 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert_eq!(excess, 7);
    assert_eq!(file.findings.len(), 1);
}

#[test]
fn cpp_if_ternary_unevaluated_signed_shift_unsigned_count_stays_signed() {
    let (file, load, excess) = analyze_guarded_cpp_full("(1 ? -1 : 1 << 1U) < 0");

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
    assert_eq!(load, Some(16));
    assert_eq!(excess, 7);
    assert_eq!(file.findings.len(), 1);
}
