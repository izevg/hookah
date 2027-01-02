use super::measure;
use hookah_slop::evidence::{
    BodyShape, HandlerBreadth, PlaceholderKind, SuppressionBreadth, SuppressionScope,
};

#[test]
fn decorative_block_comments_reach_banner_review() {
    let source = "/*** SECTION ***/\n/** API */\nfunc run() {}";

    let (_, evidence) = measure(source);
    let spans = evidence.comments.spans;

    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].line, 1);
    assert_eq!(spans[0].tags, [hookah_slop::evidence::CommentTag::Banner]);
}

#[test]
fn distinguishes_a_named_error_pattern_from_a_wildcard() {
    let source = "do { try fetch() } catch offlineError { retry() } catch _ { recover() }";

    let (_, evidence) = measure(source);
    let breadths: Vec<_> = evidence.handlers.iter().map(|h| h.breadth).collect();

    assert_eq!(breadths, [HandlerBreadth::Specific, HandlerBreadth::Broad]);
}

#[test]
fn empty_broad_catches_are_swallowed_even_with_a_binding() {
    let source = "do {} catch let error {}\ndo {} catch _ {}\ndo {} catch let _ {}";

    let (file, evidence) = measure(source);
    let handlers: Vec<_> = evidence
        .handlers
        .iter()
        .map(|h| (h.breadth, h.body))
        .collect();

    assert_eq!(handlers, [(HandlerBreadth::Broad, BodyShape::Empty); 3]);
    assert_eq!(file.swallowed_error_count, 3);
}

#[test]
fn distinguishes_empty_noop_and_literal_fallback_handlers() {
    let source = "do {} catch { /* ignored */ }
do {} catch let failure { _ = failure }
do {} catch _ { return }
do {} catch var error { return nil }
do {} catch { break }
do {} catch { continue }";

    let (file, evidence) = measure(source);
    let handlers: Vec<_> = evidence
        .handlers
        .iter()
        .map(|h| (h.line, h.breadth, h.body))
        .collect();

    assert_eq!(
        handlers,
        [
            (1, HandlerBreadth::Bare, BodyShape::Empty),
            (2, HandlerBreadth::Broad, BodyShape::ExplicitNoop),
            (3, HandlerBreadth::Broad, BodyShape::ExplicitNoop),
            (4, HandlerBreadth::Broad, BodyShape::SoleLiteralFallback),
            (5, HandlerBreadth::Bare, BodyShape::ExplicitNoop),
            (6, HandlerBreadth::Bare, BodyShape::ExplicitNoop)
        ]
    );
    assert_eq!(file.swallowed_error_count, 1);
    assert_eq!(file.findings[0].location.line, Some(1));
}

#[test]
fn recognizes_bound_and_implicit_rethrows_and_specific_patterns() {
    let source = "do {} catch { throw error }
do {} catch let err { throw err }
do {} catch let err as DecodeError { throw err }
do {} catch is ParseError { recover() }
do {} catch Network.offline { throw Other() }
do {} catch let err where err.retryable { throw other }
do {} catch _ { throw error }";

    let (file, evidence) = measure(source);
    let handlers: Vec<_> = evidence
        .handlers
        .iter()
        .map(|h| (h.breadth, h.body))
        .collect();

    assert_eq!(
        handlers,
        [
            (HandlerBreadth::Bare, BodyShape::Rethrow),
            (HandlerBreadth::Broad, BodyShape::Rethrow),
            (HandlerBreadth::Specific, BodyShape::Rethrow),
            (HandlerBreadth::Specific, BodyShape::Other),
            (HandlerBreadth::Specific, BodyShape::Other),
            (HandlerBreadth::Specific, BodyShape::Other),
            (HandlerBreadth::Broad, BodyShape::Other)
        ]
    );
    assert_eq!(file.swallowed_error_count, 0);
}

#[test]
fn only_standalone_logging_calls_are_log_only() {
    let source = "do {} catch { print(error) }
do {} catch { logger.error(error) }
do {} catch { NSLog(error) }
do {} catch { log.debug(error) }
do {} catch { logger.recover(error) }
do {} catch { service.error(error) }
do {} catch { print(error); recover() }
do {} catch { app.logger.error(error) }
do {} catch { _ = other }
do {} catch { x = error }
do {} catch { _ + error }";

    let (_, evidence) = measure(source);
    let shapes: Vec<_> = evidence.handlers.iter().map(|h| h.body).collect();

    use BodyShape::{LogOnly, Other};
    assert_eq!(
        shapes,
        [
            LogOnly, LogOnly, LogOnly, LogOnly, Other, Other, Other, Other, Other, Other, Other
        ]
    );
}

#[test]
fn sole_trap_bodies_have_source_locations_and_ignore_lookalikes() {
    let source = r#"func a() { fatalError("TODO") }
func b() { fatalError("Not implemented") }
func c() { fatalError(buildMessage()) }
func d() { preconditionFailure(); }
func e() { Swift.fatalError() }
func f() { object.fatalError() }
func g() { if failed { fatalError() } }
func h() { work(); fatalError() }
func i() { fatalError(); work() }
func j() { assertionFailure() }
func k() { "fatalError()" }
func l() { Swift + fatalError() }
func m() { fatalError }
"#;

    let (_, evidence) = measure(source);
    let sites: Vec<_> = evidence
        .placeholders
        .iter()
        .map(|site| (site.line, site.kind))
        .collect();

    assert_eq!(
        sites,
        [
            (1, PlaceholderKind::UnsupportedOperation),
            (2, PlaceholderKind::UnsupportedOperation),
            (3, PlaceholderKind::UnsupportedOperation),
            (4, PlaceholderKind::UnsupportedOperation),
            (5, PlaceholderKind::UnsupportedOperation)
        ]
    );
    assert_eq!(evidence.placeholders[0].start_byte, 11);
}

#[test]
fn line_scopes_preserve_target_and_breadth() {
    let source = "// swiftlint:disable:next force_try force_cast\ntry! run()\nlet x = 1 // swiftlint:disable:this all\nlet y = 2\n// swiftlint:disable:previous identifier_name\n// swift-format-ignore\nlet z = 3\n// swiftformat:disable:next indent\nlet w = 4";

    let (file, evidence) = measure(source);
    let report = evidence.suppressions;
    let sites: Vec<_> = report
        .sites
        .iter()
        .map(|s| (s.line, s.directive, s.scope))
        .collect();

    use SuppressionScope::Line;
    assert_eq!(
        sites,
        [
            (1, "swiftlint:disable:next", Line(2)),
            (3, "swiftlint:disable:this", Line(3)),
            (5, "swiftlint:disable:previous", Line(4)),
            (6, "swift-format-ignore", Line(7)),
            (8, "swiftformat:disable:next", Line(9))
        ]
    );
    assert_eq!(
        report.sites[0].breadth,
        SuppressionBreadth::Named(vec!["force_cast".into(), "force_try".into()])
    );
    assert_eq!(report.sites[1].breadth, SuppressionBreadth::Blanket);
    assert_eq!(report.sites[3].breadth, SuppressionBreadth::Blanket);
    assert_eq!(report.affected_code_lines, [2, 3, 4, 7, 9]);
    assert_eq!(file.escape_count, 5);
}

#[test]
fn named_regions_close_independently_for_each_tool() {
    let source = "// swiftlint:disable a b
x()
 // swiftformat:disable all
y()
// swiftlint:enable a
z()
// swiftformat:enable all
end() // swiftlint:enable b
outside()
// swiftlint:disable all
last()";

    let (file, evidence) = measure(source);
    let report = evidence.suppressions;
    let regions: Vec<_> = report
        .sites
        .iter()
        .map(|s| (s.directive, s.scope))
        .collect();

    use SuppressionScope::Region;
    assert_eq!(
        regions,
        [
            (
                "swiftlint:disable",
                Region {
                    start_line: 1,
                    end_line: 8
                }
            ),
            (
                "swiftformat:disable",
                Region {
                    start_line: 3,
                    end_line: 6
                }
            ),
            (
                "swiftlint:disable",
                Region {
                    start_line: 10,
                    end_line: 11
                }
            )
        ]
    );
    assert_eq!(report.affected_code_lines, [2, 4, 6, 8, 11]);
    assert_eq!(file.escape_count, 3);
}

#[test]
fn comments_and_string_examples_do_not_create_suppressions() {
    let source = r#"/// swiftlint:disable all
/* swiftlint:disable all */
// swiftlint:disabled
// swiftlint:disable:nextish
// swift-format-ignore-file
// swiftformat:enable
let text = "// swiftformat:disable all"
"#;

    let (file, evidence) = measure(source);

    assert_eq!(file.escape_count, 0);
    assert_eq!(evidence.suppressions.sites, []);
}

#[test]
fn stub_closures_ignore_the_signature_and_capture_list() {
    let source = "let callback = { [weak self] value in\n fatalError()\n }";

    let (_, evidence) = measure(source);
    let lines: Vec<_> = evidence.placeholders.iter().map(|site| site.line).collect();

    assert_eq!(lines, [2]);
}
