use super::measure;
use hookah_domain::slop::{AnalysisState, DecisionKind, FileSlop};

fn members(file: &FileSlop) -> Vec<(&str, u32, u32)> {
    file.functions
        .iter()
        .map(|f| (f.name.as_str(), f.param_count, f.cc))
        .collect()
}

#[test]
fn attributes_generics_and_defaults_do_not_split_parameters() {
    let source = r#"@available(iOS 17, *)
@MainActor @discardableResult
func move<T>(from start: inout T, _ end: T, flags: Bool...,
              map: @Sendable (T, T) -> T = choose(a, b),
              values: Dictionary<String, Array<T>> = [:]) async throws -> (T, T) where T: Hashable {
    // skip
    return (start, end)
}
@Test func `class`() { move(from: &a, b) }
"#;

    let (file, evidence) = measure(source);
    let functions = members(&file);
    let first = &file.functions[0];

    assert_eq!(file.state, AnalysisState::Complete);
    assert_eq!(functions, [("move", 5, 1), ("`class`", 0, 1)]);
    assert_eq!((first.start_line, first.end_line, first.sloc), (3, 8, 5));
    assert_eq!(file.sloc, 8);
    assert_eq!(evidence.decisions[0].load, Some(0));
}

#[test]
fn separates_members_from_protocol_requirements_calls_and_type_bodies() {
    let source = "protocol P { func load()\n func save() }\nclass Data: P {
        init() { self.init(value: 0) }
        init?(value: Int) { guard value > 0 else { return nil } }
        init!(_ x: Int, y: Int) {}
        deinit { cleanup() }
        subscript<T>(_ key: T) -> String { get { return text } set(value) { text = value } }
        var text: String { willSet(next) { use(next) } didSet { audit() } }
        var ready: Bool { @MainActor get async throws { return true } }
    }
    extension Data { func load() { defer { clean() } } }
    actor Store {} enum Key { case id } struct Box {}";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(
        functions,
        [
            ("init", 0, 1),
            ("init", 1, 2),
            ("init", 2, 1),
            ("deinit", 0, 1),
            ("subscript", 1, 1),
            ("get", 0, 1),
            ("set", 1, 1),
            ("willSet", 1, 1),
            ("didSet", 0, 1),
            ("get", 0, 1),
            ("load", 0, 1)
        ]
    );
}

#[test]
fn a_local_variable_cannot_claim_the_next_calls_trailing_closure() {
    let source = "func sum() {
        var total: Int
        items.forEach { total += $0 ?? 0 }
    }";

    let (file, evidence) = measure(source);
    let functions = members(&file);
    let events: Vec<_> = evidence.decisions.iter().map(|d| d.event_count).collect();

    assert_eq!(functions, [("sum", 0, 1), ("<anonymous:3>", 0, 2)]);
    assert_eq!(events, [0, 1]);
}

#[test]
fn a_pattern_binding_does_not_hide_the_case_body_closure_stub() {
    let source = "func transform() {
        switch opt {
        case .some(var item): items.map { fatalError() }
        default: break
        }
    }";

    let (file, evidence) = measure(source);
    let functions = members(&file);
    let stubs: Vec<_> = evidence.placeholders.iter().map(|p| p.line).collect();

    assert_eq!(functions, [("transform", 0, 2), ("<anonymous:3>", 0, 1)]);
    assert_eq!(stubs, [3]);
}

#[test]
fn stored_closures_and_case_bodies_are_not_computed_properties() {
    let source = "var transform = { value in value ?? 0 }
        switch opt {
        case var item: items.map { $0 + item }
        }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(
        functions,
        [("<anonymous:1>", 1, 2), ("<anonymous:3>", 0, 1)]
    );
}

#[test]
fn a_global_computed_property_can_start_the_file() {
    let source = "var task: @Sendable (Int) async throws -> Module.Value? { get { return work } }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("get", 0, 1)]);
}

#[test]
fn multiline_property_types_and_getter_braces_stay_together() {
    let source = "struct Box {
        var values:
            Dictionary<String, [Int]>
        { get { return [:] } }
        var action: @convention(c) (Int, Int) -> Bool
        { get { return compare } }
    }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("get", 0, 1), ("get", 0, 1)]);
}

#[test]
fn initialized_properties_with_observers_are_not_closures() {
    let source = "struct Item { var count = 0 { didSet { changed() } } }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("didSet", 0, 1)]);
}

#[test]
fn isolates_explicit_and_implicit_closures_including_captures_and_trailing_blocks() {
    let source = "func transform() {
        let inc = { x in x + 1 }
        let add = { [weak self, other] (x: Int, y: Int) -> Int in x + y }
        items.map { $0 ?? 1 }.filter { value in value > 1 && ok }
        Task { for value in items { use(value) } }
        run { a, b in if a { use(b) } } completion: { done() }
    }";

    let (file, evidence) = measure(source);
    let functions = members(&file);
    let loads: Vec<_> = evidence.decisions.iter().map(|d| d.load).collect();

    assert_eq!(
        functions,
        [
            ("transform", 0, 1),
            ("<anonymous:2>", 1, 1),
            ("<anonymous:3>", 2, 1),
            ("<anonymous:4>", 0, 2),
            ("<anonymous:4>", 1, 2),
            ("<anonymous:5>", 0, 2),
            ("<anonymous:6>", 2, 2),
            ("<anonymous:6>", 0, 1)
        ]
    );
    assert_eq!(
        loads,
        [
            Some(0),
            Some(0),
            Some(0),
            Some(1),
            Some(1),
            Some(1),
            Some(1),
            Some(0)
        ]
    );
}

#[test]
fn counts_control_flow_and_depth_without_counting_repeat_twice() {
    let source = "func check() {
        guard ok && ready else { return }
        if a { while b { if c || d { work() } } } else if done { finish() }
        repeat { step() } while more
        items.map { $0 }
    }";

    let (file, evidence) = measure(source);
    let functions = members(&file);
    let profile = &evidence.decisions[0];

    assert_eq!(functions, [("check", 0, 9), ("<anonymous:5>", 0, 1)]);
    assert_eq!(file.functions[0].max_nesting, 3);
    assert_eq!(profile.event_count, 8);
    assert_eq!(profile.load, Some(13));
    assert_eq!(profile.histogram[&(0, DecisionKind::Conditional)], 3);
    assert_eq!(profile.histogram[&(2, DecisionKind::Logical)], 1);
    assert!(profile.complete);
}

#[test]
fn counts_filtered_arms_loops_and_handlers_at_their_header_depth() {
    let source = "func check() {
        for item in items where item.ready {
            switch item {
            case .ok(let x) where x > 0: use(x)
            case .other: break
            default: return
            }
        }
        do { try save() } catch let e where e.retryable { retry() } catch {}
    }";

    let (file, evidence) = measure(source);
    let functions = members(&file);
    let profile = &evidence.decisions[0];

    assert_eq!(functions, [("check", 0, 9)]);
    assert_eq!(profile.histogram[&(2, DecisionKind::Arm)], 2);
    assert_eq!(profile.histogram[&(2, DecisionKind::Conditional)], 1);
    assert_eq!(profile.histogram[&(0, DecisionKind::Conditional)], 2);
    assert_eq!(profile.histogram[&(0, DecisionKind::Handler)], 2);
    assert_eq!(profile.load, Some(14));
    assert!(profile.complete);
}

#[test]
fn local_type_constraints_are_not_filters_in_loop_or_switch_bodies() {
    let source = "func run() {
        for x in xs { struct Box<T> where T: Sendable {} }
        switch n {
        case 1: struct A<T> where T: Hashable {}
        default: break
        }
        struct B<T> where T: Hashable {};
        struct C<T> where T: Equatable {}
    }";

    let (file, evidence) = measure(source);
    let functions = members(&file);
    let profile = &evidence.decisions[0];

    assert_eq!(functions, [("run", 0, 3)]);
    assert_eq!(profile.event_count, 2);
    assert_eq!(profile.load, Some(3));
}

#[test]
fn guard_for_and_while_patterns_count_only_the_introducing_decision() {
    let source = "func read() {
        guard case .some(let item) = value else { return }
        for case .some(let x) in items { use(x) }
        while case .some(let next) = iterator.next() { use(next) }
    }";

    let (file, evidence) = measure(source);
    let functions = members(&file);
    let profile = &evidence.decisions[0];

    assert_eq!(functions, [("read", 0, 4)]);
    assert_eq!(profile.histogram[&(0, DecisionKind::Conditional)], 1);
    assert_eq!(profile.histogram[&(0, DecisionKind::Loop)], 2);
    assert_eq!(profile.event_count, 3);
}

#[test]
fn excludes_optionals_member_names_and_pattern_introducers_from_decisions() {
    let source = r#"func read(_ item: Item?) {
        if case .some(let value) = item { use(value) }
        let value: Int? = try? item?.get() as? Int
        let result = value ?? (ok ? 3 : 4)
        object.if().catch()
        print("\(ready ? name : other)")
    }"#;

    let (file, evidence) = measure(source);
    let functions = members(&file);
    let profile = &evidence.decisions[0];

    assert_eq!(functions, [("read", 1, 5)]);
    assert_eq!(
        profile.histogram[&(0, DecisionKind::ConditionalExpression)],
        2
    );
    assert_eq!(profile.histogram[&(0, DecisionKind::Nullish)], 1);
    assert_eq!(profile.load, Some(4));
}

#[test]
fn directives_do_not_break_signatures_or_catch_adjacency() {
    let source = "func load()
#if DEBUG
#warning(\"{\")
#endif
{
    do { try run() }
#if TEST
    catch {}
#endif
}";

    let (file, evidence) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("load", 0, 2)]);
    assert_eq!(file.sloc, 10);
    assert_eq!(evidence.handlers[0].line, 8);
    assert_eq!(file.state, AnalysisState::Complete);
}

#[test]
fn incomplete_bodies_do_not_create_unbounded_spans() {
    let source = "func good() {} func broken( { init";

    let (file, evidence) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("good", 0, 1)]);
    assert!(evidence.structure_incomplete);
    assert!(!evidence.decisions[0].complete);
}

#[test]
fn accessor_names_in_calls_cannot_claim_later_control_bodies() {
    let source = "func load() { get()\n if ready { use() }\n object.set { value in use(value) } }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("load", 0, 2), ("<anonymous:3>", 1, 1)]);
}

#[test]
fn an_ordinary_call_before_get_is_not_an_accessor_attribute() {
    let source = "func run() { prepare()\n get { value in use(value) } }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("run", 0, 1), ("<anonymous:2>", 1, 1)]);
}

#[test]
fn attributed_accessors_keep_their_names_and_parameter_counts() {
    let source = "struct Feature {
        var ready: Bool {
            @available(iOS 17, *) get { return true }
            @available(*, deprecated, message: \"old\") set(value) { save(value) }
        }
    }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("get", 0, 1), ("set", 1, 1)]);
}

#[test]
fn closure_parameter_lists_are_distinct_from_attribute_arguments() {
    let source = "let a = { @convention(c) (x: Int, y: Int) in x + y }
        let b = { @isolated(any) [weak self] (x: Int, y: Int) in x }
        let c = { @Sendable (x: Int, y: Bool) in x }
        let d = { @isolated(any) @Sendable (x: Int, y: Int) in y }
        let e = { @isolated(any) x, y in x }
        let f = { @Sendable (x: Int, y: Int) async -> Int in x }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(
        functions,
        [
            ("<anonymous:1>", 2, 1),
            ("<anonymous:2>", 2, 1),
            ("<anonymous:3>", 2, 1),
            ("<anonymous:4>", 2, 1),
            ("<anonymous:5>", 2, 1),
            ("<anonymous:6>", 2, 1),
        ]
    );
}

#[test]
fn closure_attributes_and_captures_do_not_contribute_parameters() {
    let source = "let transform = { @Sendable [weak self] (a: Int, b: Bool) in a }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("<anonymous:1>", 2, 1)]);
}

#[test]
fn ordinary_while_after_an_if_still_reserves_a_loop_body() {
    let source = "func run() { if ready {} while more { advance() } }";

    let (file, _) = measure(source);
    let functions = members(&file);

    assert_eq!(functions, [("run", 0, 3)]);
}
