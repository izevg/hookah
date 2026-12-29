use std::path::Path;

use hookah_domain::slop::{AnalysisState, SlopConfig};
use hookah_slop::analyze_sources;
use hookah_slop::evidence::{BodyShape, HandlerBreadth, Language};

use super::super::input;
use super::cpp_decisions;

#[test]
fn cpp_requires_expression_clause_selects_real_function_body() {
    let config = SlopConfig::default();
    let source = concat!(
        "template<class T>\n",
        "int score(T v) requires requires(T t) { t.get(); } {\n",
        "  int x = v.get();\n",
        "  if (x == 0) return 0;\n",
        "  if (x == 1) return 1;\n",
        "  if (x == 2) return 2;\n",
        "  return x;\n",
        "}\n",
        "template<class T>\n",
        "int decl_only(T v) requires requires(T t) { t.get(); };\n",
    );
    let files = [input("src/constrained.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    let summary: Vec<_> = project.files[0]
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc, f.param_count))
        .collect();
    assert_eq!(summary, [("score", 4, 1)]);
    assert!(evidence.files[Path::new("src/constrained.cpp")].decisions[0].complete);
}

#[test]
fn cpp_function_try_block_records_swallowed_handler_and_catch_decisions() {
    let config = SlopConfig::default();
    let source = concat!(
        "void f() try { throw 42; } catch (...) {}\n",
        "int score(int x) try {\n",
        "  throw x;\n",
        "} catch (int e) {\n",
        "  if (e == 0) return 0;\n",
        "  if (e == 1) return 1;\n",
        "  return e;\n",
        "}\n",
    );
    let files = [input("src/try_fn.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].state, AnalysisState::Complete);
    let summary: Vec<_> = project.files[0]
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc))
        .collect();
    assert_eq!(summary, [("f", 2), ("score", 4)]);
    assert_eq!(project.files[0].swallowed_error_count, 1);
    let handlers = &evidence.files[Path::new("src/try_fn.cpp")].handlers;
    assert_eq!(handlers.len(), 2);
    assert_eq!(handlers[0].breadth, HandlerBreadth::Broad);
    assert_eq!(handlers[0].body, BodyShape::Empty);
    assert_eq!(handlers[1].breadth, HandlerBreadth::Specific);
    assert_eq!(handlers[1].body, BodyShape::Other);
}

#[test]
fn cpp_parenthesized_constructor_member_initializer_counts_as_one_function() {
    let config = SlopConfig::default();
    let source = "class Box { int value; public: Box(int v) : value(v) { if (v) value++; } };\n";
    let files = [input("src/box.cpp", Language::Cpp, source)];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    let summary: Vec<_> = project.files[0]
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc, f.param_count))
        .collect();
    assert_eq!(summary, [("Box", 2, 1)]);
}

#[test]
fn cpp_if_consteval_and_negated_consteval_track_nesting_and_decision_load() {
    let config = SlopConfig::default();
    let source = concat!(
        "constexpr int pos(int a) {\n",
        "  if consteval { if (a) return 1; }\n",
        "  return 0;\n",
        "}\n",
        "constexpr int neg(int a) {\n",
        "  if !consteval { if (a) return 1; }\n",
        "  return 0;\n",
        "}\n",
    );
    let files = [input("src/consteval.cpp", Language::Cpp, source)];

    let (project, evidence) = analyze_sources(&files, &config).unwrap();

    assert_eq!(project.files[0].functions[0].cc, 3);
    assert_eq!(project.files[0].functions[0].max_nesting, 2);
    assert_eq!(project.files[0].functions[1].cc, 3);
    assert_eq!(project.files[0].functions[1].max_nesting, 2);
    let decisions = &evidence.files[Path::new("src/consteval.cpp")].decisions;
    assert_eq!(decisions[0].load, Some(3));
    assert_eq!(decisions[1].load, Some(3));
}

#[test]
fn cpp_list_initialized_placeholder_throw_is_recorded() {
    let config = SlopConfig::default();
    let source = concat!(
        "struct UnsupportedOperationException {};\n",
        "void f() { throw UnsupportedOperationException(); }\n",
        "void g() { throw UnsupportedOperationException{}; }\n",
    );
    let files = [input("src/placeholder.cpp", Language::Cpp, source)];

    let (_, evidence) = analyze_sources(&files, &config).unwrap();

    let placeholders = &evidence.files[Path::new("src/placeholder.cpp")].placeholders;
    assert_eq!(placeholders.len(), 2);
    assert_eq!(placeholders[0].line, 2);
    assert_eq!(placeholders[1].line, 3);
}

#[test]
fn cpp_builtin_catch_types_named_and_unnamed_are_specific() {
    let config = SlopConfig::default();
    let source = concat!(
        "void f() {\n",
        "  try { throw 1; }\n",
        "  catch (const std::exception& e) { throw; }\n",
        "  catch (int e) { throw; }\n",
        "  catch (const unsigned long&) { throw; }\n",
        "  catch (...) { throw; }\n",
        "}\n",
    );
    let files = [input("src/builtin_catch.cpp", Language::Cpp, source)];

    let (_, evidence) = analyze_sources(&files, &config).unwrap();

    let breadths: Vec<_> = evidence.files[Path::new("src/builtin_catch.cpp")]
        .handlers
        .iter()
        .map(|h| h.breadth)
        .collect();
    assert_eq!(
        breadths,
        [
            HandlerBreadth::Broad,
            HandlerBreadth::Specific,
            HandlerBreadth::Specific,
            HandlerBreadth::Broad,
        ]
    );
}

#[test]
fn cpp_digraph_delimiters_and_spliced_digraph_braces_preserve_functions_and_cc() {
    let config = SlopConfig::default();
    let body = cpp_decisions("x", 16);
    let plain_digraph =
        format!("int score(int x)<%\n{body}  int a<:2:> = <%1, 2%>;\n  return a<:0:>;\n%>\n");
    let spliced_digraph = format!(
        "int spliced(int x)<\\\n%\n{body}  return x;\n%\\\r\n>\nstruct Global {{}};\ntemplate<class T> struct Vec {{}};\nint global_scope(Vec<::Global> v) {{ return 0; }}\n"
    );
    let files = [
        input("src/digraph_body.cpp", Language::Cpp, &plain_digraph),
        input("src/spliced_digraph.cpp", Language::Cpp, &spliced_digraph),
    ];

    let (project, _) = analyze_sources(&files, &config).unwrap();

    let plain = &project.files[0];
    assert_eq!(plain.state, AnalysisState::Complete);
    assert_eq!(plain.functions.len(), 1);
    assert_eq!(plain.functions[0].name, "score");
    assert_eq!(plain.functions[0].cc, 17);

    let spliced = &project.files[1];
    assert_eq!(spliced.state, AnalysisState::Complete);
    let summary: Vec<_> = spliced
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc))
        .collect();
    assert_eq!(summary, [("spliced", 17), ("global_scope", 1)]);
}

fn spliced_and_source(splice_seq: &str) -> String {
    let chunk = format!(" &{splice_seq}& x");
    let expr = format!("x{}", chunk.repeat(16));
    format!("int score(int x) {{ return {expr}; }}\n")
}

fn spliced_if_source(splice_seq: &str) -> String {
    let body: String = (0..16)
        .map(|i| format!("  i{splice_seq}f (x == {i}) return {i};\n"))
        .collect();
    format!("int score(int x) {{\n{body}  return x;\n}}\n")
}

fn spliced_macro_source(splice_seq: &str) -> String {
    let unused_body: String = (0..16).map(|_| "if(1) return 1; ").collect();
    format!("int score(int x) {{\n#define UNUSED(X) {splice_seq}  {unused_body}\n  return x;\n}}\n")
}

fn analyze_single_cpp(path: &str, src: &str) -> hookah_domain::slop::FileSlop {
    let files = [input(path, Language::Cpp, src)];
    let (project, _) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    project.files.into_iter().next().unwrap()
}

#[test]
fn cpp_space_padded_line_splice_operator_matches_clang() {
    let src = spliced_and_source("\\ \n");

    let file = analyze_single_cpp("src/ws_and.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
}

#[test]
fn cpp_space_padded_line_splice_keyword_matches_clang() {
    let src = spliced_if_source("\\ \n");

    let file = analyze_single_cpp("src/ws_if.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
}

#[test]
fn cpp_space_padded_line_splice_macro_matches_clang() {
    let src = spliced_macro_source("\\ \n");

    let file = analyze_single_cpp("src/ws_macro.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
}

#[test]
fn cpp_form_feed_lf_splice_operator_matches_clang() {
    let src = spliced_and_source("\\\x0c\n");

    let file = analyze_single_cpp("src/ff_lf_and.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
}

#[test]
fn cpp_form_feed_crlf_splice_operator_matches_clang() {
    let src = spliced_and_source("\\\x0c\r\n");

    let file = analyze_single_cpp("src/ff_crlf_and.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
}

#[test]
fn cpp_vertical_tab_lf_splice_operator_matches_clang() {
    let src = spliced_and_source("\\\x0b\n");

    let file = analyze_single_cpp("src/vt_lf_and.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
}

#[test]
fn cpp_vertical_tab_crlf_splice_operator_matches_clang() {
    let src = spliced_and_source("\\\x0b\r\n");

    let file = analyze_single_cpp("src/vt_crlf_and.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
}

#[test]
fn cpp_form_feed_lf_splice_keyword_matches_clang() {
    let src = spliced_if_source("\\\x0c\n");

    let file = analyze_single_cpp("src/ff_lf_if.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
}

#[test]
fn cpp_vertical_tab_crlf_splice_keyword_matches_clang() {
    let src = spliced_if_source("\\\x0b\r\n");

    let file = analyze_single_cpp("src/vt_crlf_if.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 17);
}

#[test]
fn cpp_form_feed_lf_splice_macro_matches_clang() {
    let src = spliced_macro_source("\\\x0c\n");

    let file = analyze_single_cpp("src/ff_lf_macro.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
}

#[test]
fn cpp_vertical_tab_crlf_splice_macro_matches_clang() {
    let src = spliced_macro_source("\\\x0b\r\n");

    let file = analyze_single_cpp("src/vt_crlf_macro.cpp", &src);

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 1);
}
