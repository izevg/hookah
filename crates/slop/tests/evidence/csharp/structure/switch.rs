use super::measure;
use hookah_slop::evidence::DecisionKind::Arm;

#[test]
fn switch_statement_input_named_when_is_not_a_guard() {
    let source = "int Read(int when) {
        switch (when) { case 0: return 1; default: return 0; }
    }";

    let (_, obs) = measure(source);
    let profile = &obs.decisions[0];

    assert_eq!(profile.event_count, 1);
    assert_eq!(profile.histogram[&(1, Arm)], 1);
}

#[test]
fn switch_arm_results_can_be_unparenthesized_lambdas() {
    let source = "Func<int, int> Select(bool enabled) => enabled switch {
        true => x => x > 0 ? x : 0,
        _ => x => 0
    };";

    let (file, _) = measure(source);
    let functions = file
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.param_count, f.cc))
        .collect::<Vec<_>>();

    assert_eq!(
        functions,
        [
            ("Select", 1, 2),
            ("<anonymous:2>", 1, 2),
            ("<anonymous:3>", 1, 1)
        ]
    );
}

#[test]
fn switch_arm_result_named_when_is_not_a_guard() {
    let source = "int Pick(bool first, int when) => first switch { true => when, _ => 0 };";

    let (_, obs) = measure(source);
    let profile = &obs.decisions[0];

    assert_eq!(profile.event_count, 1);
    assert_eq!(profile.histogram[&(1, Arm)], 1);
}
