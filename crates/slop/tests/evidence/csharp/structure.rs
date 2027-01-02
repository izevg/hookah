mod switch;

use super::measure;
use hookah_slop::evidence::DecisionKind::*;

#[test]
fn member_headers_ignore_attributes_initializers_and_generic_commas() {
    let source = r#"class Box {
        [Fact] [HttpGet("/{x}")]
        public Box(int x) : base(Map(x, 1)) { }
        Box() : this(0) {}
        ~Box() { Dispose(); }
        public static Box operator +(Box a, Box b) => new Box();
        public static bool operator >(Box a, Box b) { return false; }
        static implicit operator int(Box x) => 1;
        [Obsolete("old")] static T Map<T, U>(
            [Attr(1, 2)] this Dictionary<T, List<U>> x, ref int y,
            out int z, in (int, int) pair, params string[] rest)
            where T : class, new() {
                z = 0;
                return new T();
            }
        void Run() { var x = new Box(1) { Value = 1 }; }
    }"#;

    let (file, _) = measure(source);
    let headers = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.param_count))
        .collect::<Vec<_>>();

    assert_eq!(
        headers,
        [
            ("Box", 1),
            ("Box", 0),
            ("~Box", 0),
            ("operator +", 2),
            ("operator >", 2),
            ("operator int", 1),
            ("Map", 5),
            ("Run", 0)
        ]
    );
}

#[test]
fn conditional_object_creation_does_not_turn_a_call_into_a_constructor() {
    let source = "void Run() { Box item = ready ? Create() : new() { Value = 1 }; }";

    let (file, _) = measure(source);
    let names = file
        .functions
        .iter()
        .map(|f| f.name.as_str())
        .collect::<Vec<_>>();

    assert_eq!(names, ["Run"]);
}

#[test]
fn contextual_accessor_names_can_be_fields() {
    let source = "class Counters { int get; int set; int init; }";

    let (file, _) = measure(source);

    assert!(file.functions.is_empty());
}

#[test]
fn properties_and_accessors_have_separate_bodies() {
    let source = "class Box {
        int Total => available ? count : 0;
        int Count { get { return count; } private set { if (value > 0) count = value; } }
        int Size { get => size; init => size = value ?? 1; }
        int Value { get; set; }
        string? Text => name;
        List<int> Items => items;
    }";

    let (file, _) = measure(source);
    let metrics = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc, f.param_count))
        .collect::<Vec<_>>();

    assert_eq!(
        metrics,
        [
            ("Total", 2, 0),
            ("get", 1, 0),
            ("set", 2, 0),
            ("get", 1, 0),
            ("init", 2, 0),
            ("get", 1, 0),
            ("set", 1, 0),
            ("Text", 1, 0),
            ("Items", 1, 0)
        ]
    );
}

#[test]
fn local_functions_and_lambdas_own_their_decisions() {
    let source = "void Run() {
        int Add(int a, int b) => a + b;
        int Local(int n) { if (n > 0) return n; return 0; }
        Func<int,int> single = x => x ?? 0;
        Func<int,int,int> sum = (a, b) => { if (a > b) return a; return b; };
        Use(x => x ? 0 : 1, () => true);
        if (ready) Save();
    }";

    let (file, _) = measure(source);
    let metrics = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc, f.param_count))
        .collect::<Vec<_>>();

    assert_eq!(
        metrics,
        [
            ("Run", 2, 0),
            ("Add", 1, 2),
            ("Local", 2, 1),
            ("single", 2, 1),
            ("sum", 2, 2),
            ("<anonymous:6>", 2, 1),
            ("<anonymous:6>", 1, 0)
        ]
    );
}

#[test]
fn counts_control_decisions_once_and_tracks_depth() {
    let source = "void Visit() {
        foreach (var row in rows) {
            for (;;) {
                if (ready && ok || skip) break;
                else if (done) break;
            }
        }
        do { Tick(); } while (running);
        while (pending) Drain();
        switch (n) { case 1: break; case int i when i > 5: break; default: break; }
        try { Go(); } catch { }
    }";

    let (file, evidence) = measure(source);
    let f = &file.functions[0];
    let profile = &evidence.decisions[0];

    assert_eq!((f.cc, f.max_nesting), (13, 3));
    assert_eq!(profile.event_count, 12);
    assert_eq!(profile.histogram[&(2, Logical)], 2);
    assert_eq!(profile.histogram[&(1, Arm)], 2);
    assert_eq!(profile.histogram[&(1, Conditional)], 1);
    assert!(profile.complete);
}

#[test]
fn switch_patterns_and_guard_calls_are_not_members() {
    let source = "int Score(Point point) => point switch {
        Point(x, y) when Valid(x, y) => x,
        Point(0, 0) => 0,
        _ => -1
    };";

    let (file, _) = measure(source);
    let metrics = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc))
        .collect::<Vec<_>>();

    assert_eq!(metrics, [("Score", 4)]);
}

#[test]
fn switch_patterns_allow_lambdas_inside_arm_expressions() {
    let source = "int Score(object item) => item switch {
        (int x, int y) when x > 0 && y > 0 => x,
        Point { X: 2 } => Apply(z => z ?? 1),
        int n => n > 0 ? n : 0,
        _ => 0
    };";

    let (file, evidence) = measure(source);
    let metrics = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc, f.max_nesting))
        .collect::<Vec<_>>();
    let profile = &evidence.decisions[0];

    assert_eq!(metrics, [("Score", 7, 1), ("<anonymous:3>", 2, 0)]);
    assert_eq!(profile.histogram[&(1, Arm)], 3);
    assert_eq!(profile.histogram[&(1, Conditional)], 1);
    assert_eq!(profile.histogram[&(1, ConditionalExpression)], 1);
    assert!(profile.complete);
}

#[test]
fn tuple_return_types_belong_to_parameterless_expression_properties() {
    let source = "class Point {
        public (int A, int B) Pair => (1, 2);
        (int, (int, int)) Nested => (1, (2, 3));
    }";

    let (file, _) = measure(source);
    let members = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.param_count))
        .collect::<Vec<_>>();

    assert_eq!(members, [("Pair", 0), ("Nested", 0)]);
}

#[test]
fn a_control_header_before_an_arrow_parameter_is_not_a_tuple_type() {
    let source = "void F() { if (ready) x => x + 1; }";

    let (file, _) = measure(source);
    let members = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.param_count))
        .collect::<Vec<_>>();

    assert_eq!(members, [("F", 0), ("<anonymous:1>", 1)]);
}

#[test]
fn an_indexer_bracket_does_not_introduce_a_lambda() {
    let source = "class Box { public int this[int i] => items[i]; }";

    let (file, _) = measure(source);
    let anonymous = file
        .functions
        .iter()
        .map(|f| f.name.as_str())
        .filter(|name| name.starts_with("<anonymous"))
        .collect::<Vec<_>>();

    assert!(anonymous.is_empty());
}

#[test]
fn constructor_initializers_require_parenthesized_arguments() {
    let source = "class Box {
        Box() : base {} {}
        Box(int n) : this [] {}
        void Valid() {}
    }";

    let (file, _) = measure(source);
    let names = file
        .functions
        .iter()
        .map(|f| f.name.as_str())
        .collect::<Vec<_>>();

    assert_eq!(names, ["Valid"]);
}

#[test]
fn only_unguarded_discard_arms_are_fallbacks() {
    let source = "int Pick(object x) => x switch { int _ => 0, _ when ready => 1, _ => 2 };";

    let (file, obs) = measure(source);
    let profile = &obs.decisions[0];

    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].cc, 4);
    assert_eq!(profile.histogram[&(1, Arm)], 2);
    assert_eq!(profile.histogram[&(1, Conditional)], 1);
}

#[test]
fn case_label_colons_do_not_complete_nullable_or_conditional_access_tokens() {
    let source = "void Visit(object item) {
        switch (item) {
            case int? n: break;
            case var x when arr?[0] > 0: break;
        }
    }";

    let (file, obs) = measure(source);
    let profile = &obs.decisions[0];
    let ternaries = profile.histogram.get(&(1, ConditionalExpression));

    assert_eq!(ternaries, None);
    assert_eq!(file.functions[0].cc, 4);
    assert_eq!(profile.histogram[&(1, Conditional)], 1);
}

#[test]
fn goto_case_does_not_turn_a_later_identifier_into_a_guard() {
    let source = "void Pick(int n) {
        switch (n) { case 1: break; case 2: goto case 1; }
        var when = Now();
    }";

    let (_, obs) = measure(source);
    let guards = obs.decisions[0].histogram.get(&(0, Conditional));

    assert_eq!(guards, None);
}

#[test]
fn separators_clear_pending_questions_before_statement_and_argument_labels() {
    let source = "void Run() {
        int? n = null;
        next: Use(items?[0], fallback: n);
    }";

    let (file, obs) = measure(source);

    assert_eq!(file.functions[0].cc, 1);
    assert_eq!(obs.decisions[0].event_count, 0);
}

#[test]
fn unparenthesized_nested_ternaries_consume_distinct_questions() {
    let source = "int Pick() => a ? b ? 1 : 2 : 3;";

    let (_, obs) = measure(source);
    let profile = &obs.decisions[0];

    assert_eq!(profile.histogram[&(0, ConditionalExpression)], 2);
}

#[test]
fn multiline_unbraced_returns_keep_their_decisions_inside_the_control_body() {
    let source = "bool Check() {
        if (ok)
            return
                ready && valid;
        return left || right;
    }";

    let (_, obs) = measure(source);
    let profile = &obs.decisions[0];

    assert_eq!(profile.histogram[&(1, Logical)], 1);
    assert_eq!(profile.histogram[&(0, Logical)], 1);
}

#[test]
fn conditional_expressions_are_distinct_from_nullable_types_and_access() {
    let source = "int Resolve(string? key) {
        int? id = map?[key];
        id ??= node?.Id ?? 1;
        return ok ? (other ? 2 : 3) : Call(value: 4);
    }";

    let (_, evidence) = measure(source);
    let profile = &evidence.decisions[0];

    assert_eq!(profile.histogram[&(0, ConditionalExpression)], 2);
    assert_eq!(profile.histogram[&(0, Nullish)], 2);
    assert_eq!(profile.event_count, 4);
}

#[test]
fn interpolations_expose_only_code_inside_holes() {
    let source = r#"string @switch(int n) {
        var choose = @if => @if ? 1 : 2;
        var plain = $"{global::System.Math.Abs(n)} {(ok ? n : 0):if;||} {{x}}";
        var json = $$"""{"when": {{n ?? 1}}, "if": "=>"}""";
        return $@"{plain}{json}";
    }"#;

    let (file, obs) = measure(source);
    let methods = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.cc, f.param_count))
        .collect::<Vec<_>>();

    assert_eq!(methods, [("@switch", 3, 1), ("choose", 2, 1)]);
    assert_eq!(obs.decisions[0].histogram[&(0, ConditionalExpression)], 1);
    assert_eq!(obs.decisions[0].histogram[&(0, Nullish)], 1);
    assert!(!obs.structure_incomplete);
}

#[test]
fn typed_and_async_lambdas_do_not_turn_into_properties_or_methods() {
    let source = "class Box(int id) {
        Func<int,int> Make() { return x => x + id; }
        void Use() {
            Func<int, int> fetch = async (int n) => n ?? 1;
            var run = async arg => await Process(arg);
            lock (gate) { using (Resource r = Open()) { Work(); } }
        }
    }";

    let (file, _) = measure(source);
    let methods = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.param_count))
        .collect::<Vec<_>>();

    assert_eq!(
        methods,
        [
            ("Make", 0),
            ("<anonymous:2>", 1),
            ("Use", 0),
            ("fetch", 1),
            ("run", 1)
        ]
    );
}

#[test]
fn incomplete_members_keep_earlier_measurements_partial() {
    let source = "int Read() => 1;\nint Broken() => x switch { 0 => 1,\n[SuppressMessage(";

    let (_, obs) = measure(source);

    assert!(obs.structure_incomplete);
    assert!(!obs.decisions[0].complete);
    assert!(obs.suppressions.sites.is_empty());
}

#[test]
fn directives_and_documentation_preserve_physical_sloc_and_signature_adjacency() {
    let source = "#define READY
#undef OLD
#nullable enable
#region { group
/// <summary>if (ignored) {</summary>
[Fact]
void Run(int a,
#if READY
int b
#elif OTHER
#else
#endif
)
#line 400
{
    // ignored
    /* ignored */

    if (a > b) Go();
    #warning } catch {
    #error ( unmatched
}
#endregion";

    let (file, obs) = measure(source);
    let f = &file.functions[0];

    assert_eq!((file.sloc, file.comment_lines), (19, 3));
    assert_eq!(
        (f.start_line, f.end_line, f.sloc, f.cc, f.param_count),
        (7, 22, 13, 2, 2)
    );
    assert!(!obs.structure_incomplete);
}
