use super::measure;
use hookah_slop::evidence::{
    BodyShape::*, HandlerBreadth::*, PlaceholderKind, SuppressionBreadth, SuppressionScope,
};

#[test]
fn catch_breadth_and_body_shape_are_independent() {
    let source = "void Work() {
        try {} catch { /* ignored */ }
        try {} catch (Exception) {}
        try {} catch (Exception ex) {}
        try {} catch (System.Exception ex) { throw; }
        try {} catch (IOException e) { throw e; }
        try {} catch (Other.Exception) { _logger.LogError(ex); }
        try {} catch (Exception e) { Console.WriteLine(e); }
        try {} catch (Exception e) { service.Error(e); }
        try {} catch { return false; }
        try {} catch (Exception e) { Recover(e); throw; }
        try {} catch (System.Exception) { ; }
    }";

    let (file, obs) = measure(source);
    let handlers = obs
        .handlers
        .iter()
        .map(|h| (h.line, h.breadth, h.body))
        .collect::<Vec<_>>();

    assert_eq!(
        handlers,
        [
            (2, Bare, Empty),
            (3, Broad, Empty),
            (4, Broad, Empty),
            (5, Broad, Rethrow),
            (6, Specific, Rethrow),
            (7, Specific, LogOnly),
            (8, Broad, LogOnly),
            (9, Broad, Other),
            (10, Bare, SoleLiteralFallback),
            (11, Broad, Other),
            (12, Broad, ExplicitNoop)
        ]
    );
    assert_eq!(file.swallowed_error_count, 3);
}

#[test]
fn assigning_a_call_result_to_logger_is_not_log_only() {
    let source = "void Run() { try { Work(); } catch (Exception ex) { logger = LogError(ex); } }";

    let (_, obs) = measure(source);
    let body = obs.handlers[0].body;

    assert_eq!(body, Other);
}

#[test]
fn filtered_catches_keep_binding_and_count_guards() {
    let source = "void Read() {
        try { Fetch(); }
        catch (Exception ex) when (Transient(ex)) { throw ex; }
        catch when (retry) { Log.Warning(reason); }
        catch (System.IO.IOException) { Recover(); }
    }";

    let (file, obs) = measure(source);
    let handlers = obs
        .handlers
        .iter()
        .map(|h| (h.breadth, h.body))
        .collect::<Vec<_>>();

    assert_eq!(
        handlers,
        [(Broad, Rethrow), (Bare, LogOnly), (Specific, Other)]
    );
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 6);
    assert!(obs.decisions[0].complete);
}

#[test]
fn malformed_catch_filters_do_not_claim_a_following_block() {
    let source = "void Run() { try {} catch when {} {} }";

    let (file, obs) = measure(source);
    let handler = &obs.handlers[0];

    assert_eq!(handler.body, hookah_slop::evidence::BodyShape::Unknown);
    assert_eq!(file.swallowed_error_count, 0);
}

#[test]
fn global_alias_handlers_preserve_breadth_and_binding() {
    let source = "void Run() {
        try {} catch (global::System.Exception e) { throw e; }
        try {} catch (global::System.IO.IOException) { Recover(); }
        try {} catch (global::Other.Exception) { throw; }
    }";

    let (_, obs) = measure(source);
    let handlers = obs
        .handlers
        .iter()
        .map(|h| (h.breadth, h.body))
        .collect::<Vec<_>>();

    assert_eq!(
        handlers,
        [(Broad, Rethrow), (Specific, Other), (Specific, Rethrow)]
    );
}

#[test]
fn only_the_global_alias_qualifies_system_placeholders() {
    let source = "void A() => throw new global::System.NotImplementedException();
        void B() => throw new other::System.NotImplementedException();
        void C() => throw new global.System.NotImplementedException();";

    let (_, obs) = measure(source);
    let lines = obs.placeholders.iter().map(|p| p.line).collect::<Vec<_>>();

    assert_eq!(lines, [1]);
}

#[test]
fn verbatim_and_empty_check_ids_are_classified_by_value() {
    let source = r#"[SuppressMessage("Style", @"CA1010:Title")]
        [SuppressMessage("Style", "")]
        [SuppressMessage("Style", @"")]
        void Run() {}"#;

    let (_, obs) = measure(source);
    let rules = obs
        .suppressions
        .sites
        .iter()
        .map(|site| &site.breadth)
        .collect::<Vec<_>>();

    assert_eq!(
        rules,
        [
            &SuppressionBreadth::Named(vec!["CA1010".into()]),
            &SuppressionBreadth::Unknown,
            &SuppressionBreadth::Unknown
        ]
    );
}

#[test]
fn suppression_sites_point_to_each_attribute_in_a_multiline_list() {
    let source = r#"[
        Fact,
        SuppressMessage("Usage", "CA1010"),
        global::System.Diagnostics.CodeAnalysis.SuppressMessage("Usage", "CA1020")
    ]
    [other::System.Diagnostics.CodeAnalysis.SuppressMessage("Usage", "CA1030")]
    void Run() {}"#;

    let (_, obs) = measure(source);
    let lines = obs
        .suppressions
        .sites
        .iter()
        .map(|site| site.line)
        .collect::<Vec<_>>();

    assert_eq!(lines, [3, 4]);
}

#[test]
fn only_sole_not_implemented_throws_are_placeholders() {
    let source = r#"void Run() { throw new NotImplementedException(); }
int Map(int x) => throw new System.NotImplementedException(nameof(x));
int Size { get => throw new NotImplementedException("later"); }
void Act() { Save(); throw new NotImplementedException(); }
void Fail() { throw new Other.NotImplementedException(); }
void Bad() { throw new System.Exception(); }
void Unsupported() { throw new UnsupportedOperationException(); }
void Reject() { throw NotImplementedException(); }
void Other() { throw new NotImplementedException(); Save(); }"#;

    let (_, obs) = measure(source);
    let sites = obs
        .placeholders
        .iter()
        .map(|s| (s.line, s.kind))
        .collect::<Vec<_>>();

    assert_eq!(
        sites,
        [
            (1, PlaceholderKind::UnsupportedOperation),
            (2, PlaceholderKind::UnsupportedOperation),
            (3, PlaceholderKind::UnsupportedOperation)
        ]
    );
    assert_eq!(obs.placeholders[0].start_byte, 13);
}

#[test]
fn partial_restores_close_a_region_only_after_the_last_warning_is_restored() {
    let source = "#pragma warning disable CS0168, CA2000 // justified
void F() {}
#pragma warning restore CS0168
void G() {}
#pragma warning restore CA2000
void H() {}
# pragma warning disable
void I() {}
#pragma warning restore
void J() {}";

    let (file, obs) = measure(source);
    let sites = &obs.suppressions.sites;

    assert_eq!(file.escape_count, 2);
    assert_eq!(sites.len(), 2);
    assert_eq!(sites[0].directive, "pragma warning disable");
    assert_eq!(
        sites[0].breadth,
        SuppressionBreadth::Named(vec!["CA2000".into(), "CS0168".into()])
    );
    assert_eq!(
        sites[0].scope,
        SuppressionScope::Region {
            start_line: 1,
            end_line: 4
        }
    );
    assert_eq!(sites[1].breadth, SuppressionBreadth::Blanket);
    assert_eq!(obs.suppressions.affected_code_lines, [1, 2, 3, 4, 7, 8]);
}

#[test]
fn attributes_extract_the_check_id_without_the_category_or_description() {
    let source = r#"[assembly: System.Diagnostics.CodeAnalysis.SuppressMessage("Usage", "CA1234:Title")]
[Fact, SuppressMessage("Design", "CA1010", Justification = "reason")]
[SuppressMessageAttribute("Usage", id)]
[Other.SuppressMessage("Usage", "CA0000")]
void Run(int x) {
    SuppressMessage("Usage", "CA0000");
    var entry = table[SuppressMessage("Usage", "CA0000")];
    var array = [SuppressMessage("Usage", "CA0000")];
}"#;

    let (file, obs) = measure(source);
    let sites = &obs.suppressions.sites;
    let names = sites
        .iter()
        .map(|s| (s.line, s.directive, &s.breadth))
        .collect::<Vec<_>>();

    assert_eq!(file.escape_count, 3);
    assert_eq!(
        names,
        [
            (
                1,
                "SuppressMessage",
                &SuppressionBreadth::Named(vec!["CA1234".into()])
            ),
            (
                2,
                "SuppressMessage",
                &SuppressionBreadth::Named(vec!["CA1010".into()])
            ),
            (3, "SuppressMessage", &SuppressionBreadth::Unknown),
        ]
    );
    assert_eq!(file.functions[0].param_count, 1);
}

#[test]
fn attributes_can_follow_directives_and_do_not_end_active_pragmas() {
    let source = r#"#pragma warning disable CS0168
[SuppressMessage("Design", "CA1010")]
void Run() {}
#pragma warning restore CS0168
void More() {}"#;

    let (_, obs) = measure(source);
    let sites = obs
        .suppressions
        .sites
        .iter()
        .map(|s| (s.line, s.directive))
        .collect::<Vec<_>>();

    assert_eq!(
        sites,
        [(1, "pragma warning disable"), (2, "SuppressMessage")]
    );
    assert_eq!(obs.suppressions.affected_code_lines, [1, 2, 3]);
}

#[test]
fn only_real_warning_disables_affect_the_remaining_code() {
    let source = r##"// #pragma warning disable
#pragma checksum disable
#pragma warning restore
#warning warning disable
#pragma warning disabled
string text = @"#pragma warning disable
[SuppressMessage(""Test"", ""CA1234"")]";
#pragma warning disable 0168
void F() {}"##;

    let (file, obs) = measure(source);
    let sites = &obs.suppressions.sites;

    assert_eq!(file.escape_count, 1);
    assert_eq!(sites[0].line, 8);
    assert_eq!(
        sites[0].breadth,
        SuppressionBreadth::Named(vec!["0168".into()])
    );
    assert_eq!(obs.suppressions.affected_code_lines, [8, 9]);
}
