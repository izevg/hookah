use super::*;
use crate::slop::{CloneMember, SlopRules};

fn metrics(name: &str, cc: u32) -> FunctionMetrics {
    FunctionMetrics {
        name: name.into(),
        cc,
        start_line: 7,
        ..FunctionMetrics::default()
    }
}

fn file(path: &str, functions: &[(&str, u32)]) -> FileSlop {
    FileSlop {
        path: path.into(),
        state: AnalysisState::Complete,
        functions: functions
            .iter()
            .map(|(name, cc)| metrics(name, *cc))
            .collect(),
        ..FileSlop::default()
    }
}

fn snapshot(files: Vec<FileSlop>, config: &SlopConfig) -> SlopSnapshot {
    snapshot_from_project(
        &ProjectSlop {
            files,
            ..Default::default()
        },
        &NativeEvidence::new(),
        config,
    )
}

fn compare_project(
    before: &SlopSnapshot,
    files: &[FileSlop],
    config: &SlopConfig,
) -> SlopComparison {
    compare(
        PriorEvidence::Ready(before),
        files,
        &NativeEvidence::new(),
        config,
        PROJECT_SCOPE,
        SlopMode::Block,
    )
}

macro_rules! hinge_cases {
    ($(($name:ident, $value:expr, $limit:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let expected = (i64::from($value as u32) - i64::from($limit as u32)).max(0) as u32;
            let actual = excess($value, $limit);
            assert_eq!(actual, expected);
        }
    )*};
}

hinge_cases!(
    (value_0_limit_0, 0, 0),
    (value_0_limit_1, 0, 1),
    (value_0_limit_9, 0, 9),
    (value_0_limit_10, 0, 10),
    (value_0_limit_11, 0, 11),
    (value_0_limit_100, 0, 100),
    (value_0_limit_max, 0, u32::MAX),
    (value_1_limit_0, 1, 0),
    (value_1_limit_1, 1, 1),
    (value_1_limit_9, 1, 9),
    (value_1_limit_10, 1, 10),
    (value_1_limit_11, 1, 11),
    (value_1_limit_100, 1, 100),
    (value_1_limit_max, 1, u32::MAX),
    (value_9_limit_0, 9, 0),
    (value_9_limit_1, 9, 1),
    (value_9_limit_9, 9, 9),
    (value_9_limit_10, 9, 10),
    (value_9_limit_11, 9, 11),
    (value_9_limit_100, 9, 100),
    (value_9_limit_max, 9, u32::MAX),
    (value_10_limit_0, 10, 0),
    (value_10_limit_1, 10, 1),
    (value_10_limit_9, 10, 9),
    (value_10_limit_10, 10, 10),
    (value_10_limit_11, 10, 11),
    (value_10_limit_100, 10, 100),
    (value_10_limit_max, 10, u32::MAX),
    (value_11_limit_0, 11, 0),
    (value_11_limit_1, 11, 1),
    (value_11_limit_9, 11, 9),
    (value_11_limit_10, 11, 10),
    (value_11_limit_11, 11, 11),
    (value_11_limit_100, 11, 100),
    (value_11_limit_max, 11, u32::MAX),
    (value_100_limit_0, 100, 0),
    (value_100_limit_1, 100, 1),
    (value_100_limit_9, 100, 9),
    (value_100_limit_10, 100, 10),
    (value_100_limit_11, 100, 11),
    (value_100_limit_100, 100, 100),
    (value_100_limit_max, 100, u32::MAX),
    (value_max_limit_0, u32::MAX, 0),
    (value_max_limit_1, u32::MAX, 1),
    (value_max_limit_9, u32::MAX, 9),
    (value_max_limit_10, u32::MAX, 10),
    (value_max_limit_11, u32::MAX, 11),
    (value_max_limit_100, u32::MAX, 100),
    (value_max_limit_max, u32::MAX, u32::MAX),
);

macro_rules! split_cases {
    ($(($name:ident, $functions:expr, $count:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let config = SlopConfig::default();
            let path = "dispatch.rs";
            let before = snapshot(vec![file(path, &[("dispatch", 22)])], &config);
            let after = file(path, $functions);

            let result = compare_project(&before, &[after], &config);

            assert!(result.compared && result.diagnostics.is_empty());
            assert_eq!(result.findings.len(), $count);
            assert!(result.findings.iter().all(|f| f.rule.as_deref() == Some("slop/complexity")));
        }
    )*};
}

split_cases!(
    (
        within_limit_helpers,
        &[("dispatch", 10), ("scan", 10), ("parse", 10)],
        0
    ),
    (
        both_over_limit_helpers,
        &[("dispatch", 10), ("scan", 12), ("parse", 12)],
        2
    ),
    (
        parent_improvement_does_not_credit_helper,
        &[("dispatch", 1), ("scan", 21)],
        1
    ),
    (
        small_helpers_do_not_credit_large_helper,
        &[
            ("dispatch", 10),
            ("scan", 19),
            ("a", 1),
            ("b", 1),
            ("c", 1),
            ("d", 1),
            ("e", 1)
        ],
        1
    ),
    (unchanged_entity, &[("dispatch", 22)], 0),
    (regressed_entity, &[("dispatch", 23)], 1),
    (deleted_entity, &[], 0),
);

macro_rules! unavailable_cases {
    ($(($name:ident, $reason:ident, $mode:ident, $diagnostics:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let reason = ComparisonReason::$reason;
            let current = [file("dispatch.rs", &[("dispatch", 20)])];

            let result = compare(PriorEvidence::Unavailable(reason), &current, &NativeEvidence::new(),
                &SlopConfig::default(), "other", SlopMode::$mode);
            let message = reason.message();

            assert!(!result.compared && result.findings.is_empty());
            assert_eq!(result.diagnostics, $diagnostics);
            assert!(message.starts_with(concat!(stringify!($reason), ":")));
        }
    )*};
}

unavailable_cases!(
    (off_suppresses_absence, Absent, Off, []),
    (
        warn_explains_absence,
        Absent,
        Warn,
        [(ComparisonReason::Absent, None)]
    ),
    (
        warn_explains_failure,
        Failed,
        Warn,
        [(ComparisonReason::Failed, None)]
    ),
    (
        warn_explains_in_progress,
        InProgress,
        Warn,
        [(ComparisonReason::InProgress, None)]
    ),
    (
        warn_explains_schema,
        Schema,
        Warn,
        [(ComparisonReason::Schema, None)]
    ),
);

macro_rules! precedence_cases {
    ($(($name:ident, $reason:ident, [$($field:ident),*])),* $(,)?) => {$(
        #[test]
        fn $name() {
            let config = SlopConfig::default();
            let before = SlopSnapshot { $($field: "other".into(),)* ..snapshot(Vec::new(), &config) };
            let current = [file("dispatch.rs", &[("dispatch", 20)])];

            let result = compare_project(&before, &current, &config);

            assert!(!result.compared && result.findings.is_empty());
            assert_eq!(result.diagnostics, [(ComparisonReason::$reason, None)]);
        }
    )*};
}

precedence_cases!(
    (
        schema_precedes_rule_scope_and_policy,
        Schema,
        [schema_version, rule_version, scope, policy]
    ),
    (
        rule_version_precedes_scope_and_policy,
        Schema,
        [rule_version, scope, policy]
    ),
    (scope_precedes_policy, Scope, [scope, policy]),
    (policy_mismatch_abstains, Policy, [policy]),
);

#[test]
fn threshold_change_invalidates_policy() {
    let before = snapshot(Vec::new(), &SlopConfig::default());
    let config = SlopConfig {
        thresholds: SlopThresholds {
            max_cc: 11,
            ..Default::default()
        },
        ..Default::default()
    };
    let current = [file("dispatch.rs", &[("dispatch", 20)])];

    let result = compare_project(&before, &current, &config);

    assert_eq!(result.diagnostics, [(ComparisonReason::Policy, None)]);
}

#[test]
fn incomplete_population_abstains() {
    let config = SlopConfig::default();
    let before = unavailable_snapshot(&config);
    let current = [file("dispatch.rs", &[("dispatch", 20)])];

    let result = compare_project(&before, &current, &config);

    assert!(!result.compared && result.findings.is_empty());
    assert_eq!(result.diagnostics, [(ComparisonReason::Partial, None)]);
}

#[test]
fn prior_ambiguity_abstains_even_after_one_overload_is_deleted() {
    let config = SlopConfig::default();
    let before = snapshot(
        vec![
            file("a.java", &[("parse", 12), ("parse", 16)]),
            file("b.java", &[("parse", 8)]),
        ],
        &config,
    );
    let result = compare_project(
        &before,
        &[
            file("a.java", &[("parse", 22)]),
            file("b.java", &[("parse", 12)]),
        ],
        &config,
    );
    assert_eq!(
        result.diagnostics,
        [(ComparisonReason::Ambiguous, Some("a.java".into()))]
    );
    assert_eq!(result.findings.len(), 1);
    assert_eq!(result.findings[0].location.path, Path::new("b.java"));
}

#[test]
fn snapshot_separates_unique_ambiguous_and_test_populations() {
    let config = SlopConfig::default();
    let mut damaged = file("partial.rs", &[("unverified", 25)]);
    damaged.state = AnalysisState::Incomplete("partial input".into());
    let mut test = file("tests/math.rs", &[("assertions", 30)]);
    test.is_test = true;
    let mut unsupported = file("input.txt", &[("unverified", 25)]);
    unsupported.state = AnalysisState::Unsupported;
    let mut ignored = file("ignored.rs", &[("unverified", 25)]);
    ignored.state = AnalysisState::NotApplicable;

    let before = snapshot(
        vec![
            file(
                "Calc.java",
                &[
                    ("read", 15),
                    ("read", 13),
                    ("write", 8),
                    ("<lambda:1>", 0),
                    ("", 0),
                    ("removed", 22),
                ],
            ),
            damaged,
            test.clone(),
            unsupported,
            ignored,
        ],
        &config,
    );

    assert_eq!(before.functions.len(), 2);
    assert_eq!(before.ambiguous.len(), 3);
    assert_eq!(before.test_files, BTreeSet::from([test.path]));
}

#[test]
fn role_change_from_test_to_production_reports_scope_mismatch() {
    let config = SlopConfig::default();
    let mut test = file("tests/math.rs", &[("assertions", 30)]);
    test.is_test = true;
    let before = snapshot(vec![test.clone()], &config);
    let changed_role = FileSlop {
        is_test: false,
        ..test
    };

    let mismatch = compare_project(&before, &[changed_role], &config);

    assert!(!mismatch.compared && mismatch.findings.is_empty());
    assert_eq!(
        mismatch.diagnostics,
        [(ComparisonReason::Scope, Some("tests/math.rs".into()))]
    );
}

#[test]
fn role_scope_mismatch_precedes_policy_without_suppressing_valid_entities() {
    let config = SlopConfig::default();
    let mut moved = file("source.js", &[("calc", 20)]);
    moved.is_test = false;
    let mut before = snapshot(Vec::new(), &config);
    before.test_files.insert("source.js".into());
    before.policy = "different-policy".into();

    let only_moved = compare_project(&before, &[moved.clone()], &config);
    let mixed_policy = compare_project(
        &before,
        &[moved.clone(), file("other.js", &[("run", 20)])],
        &config,
    );

    let mut matching_policy_before = snapshot(vec![file("other.js", &[("run", 10)])], &config);
    matching_policy_before.test_files.insert("source.js".into());
    let mixed_valid = compare_project(
        &matching_policy_before,
        &[moved, file("other.js", &[("run", 14)])],
        &config,
    );

    assert!(!only_moved.compared && only_moved.findings.is_empty());
    assert_eq!(
        only_moved.diagnostics,
        [(ComparisonReason::Scope, Some("source.js".into()))]
    );
    assert_eq!(
        mixed_policy.diagnostics,
        [
            (ComparisonReason::Scope, Some("source.js".into())),
            (ComparisonReason::Policy, None),
        ]
    );
    assert!(mixed_valid.compared);
    assert_eq!(
        mixed_valid.diagnostics,
        [(ComparisonReason::Scope, Some("source.js".into()))]
    );
    assert_eq!(mixed_valid.findings.len(), 1);
    assert_eq!(mixed_valid.findings[0].location.path, Path::new("other.js"));
}

#[test]
fn explicitly_incomplete_prior_file_abstains_even_if_metrics_were_populated() {
    let config = SlopConfig::default();
    let mut before = snapshot(vec![file("source.js", &[("calc", 1)])], &config);
    before.incomplete_files.insert("source.js".into());

    let result = compare_project(&before, &[file("source.js", &[("calc", 14)])], &config);

    assert!(!result.compared && result.findings.is_empty());
    assert_eq!(
        result.diagnostics,
        [(ComparisonReason::Partial, Some("source.js".into()))]
    );
}

#[test]
fn ambiguity_and_partial_evidence_are_local_to_affected_identities() {
    let config = SlopConfig::default();
    let mut damaged = file("partial.rs", &[("unverified", 25)]);
    damaged.state = AnalysisState::Incomplete("partial input".into());
    let mut test = file("tests/math.rs", &[("assertions", 30)]);
    test.is_test = true;
    let mut unsupported = file("input.txt", &[("unverified", 25)]);
    unsupported.state = AnalysisState::Unsupported;
    let mut ignored = file("ignored.rs", &[("unverified", 25)]);
    ignored.state = AnalysisState::NotApplicable;
    let before = snapshot(
        vec![
            file(
                "Calc.java",
                &[
                    ("read", 15),
                    ("read", 13),
                    ("write", 8),
                    ("<lambda:1>", 0),
                    ("", 0),
                    ("removed", 22),
                ],
            ),
            damaged.clone(),
            test.clone(),
            unsupported.clone(),
            ignored.clone(),
        ],
        &config,
    );
    let mut current_partial = file("Calc.java", &[("write", 12)]);
    current_partial.state = AnalysisState::Incomplete("current incomplete".into());

    let result = compare_project(
        &before,
        &[
            file(
                "Calc.java",
                &[
                    ("read", 42),
                    ("write", 12),
                    ("<lambda:2>", 50),
                    ("", 50),
                    ("duplicate", 25),
                    ("duplicate", 24),
                ],
            ),
            file("partial.rs", &[("unverified", 30)]),
            damaged,
            file("new.rs", &[("unverified", 30)]),
            current_partial,
            test,
            unsupported,
            ignored,
        ],
        &config,
    );

    assert!(result.compared);
    assert_eq!(result.findings.len(), 1);
    assert!(result.findings[0].message.starts_with("write"));
    assert_eq!(
        result
            .diagnostics
            .iter()
            .map(|(reason, _)| *reason)
            .collect::<Vec<_>>(),
        [
            ComparisonReason::Ambiguous,
            ComparisonReason::Partial,
            ComparisonReason::Partial,
            ComparisonReason::Partial,
            ComparisonReason::Partial
        ]
    );
}

#[test]
fn distinguishes_structure_coverage_from_clone_coverage_and_honors_disabling() {
    let config = SlopConfig::default();
    let mut current = file("dispatch.rs", &[("dispatch", 12)]);
    current.state = AnalysisState::Incomplete("clone budget".into());
    let before = snapshot(Vec::new(), &config);
    let evidence = NativeEvidence::from([(
        current.path.clone(),
        super::super::NativeFileEvidence {
            structure_state: AnalysisState::Complete,
            ..Default::default()
        },
    )]);
    let result = compare(
        PriorEvidence::Ready(&before),
        [&current],
        &evidence,
        &config,
        PROJECT_SCOPE,
        SlopMode::Warn,
    );
    assert_eq!(result.findings.len(), 1);
    assert!(result.diagnostics.is_empty());
    assert_eq!(
        snapshot_from_project(
            &ProjectSlop {
                files: vec![current.clone()],
                ..Default::default()
            },
            &evidence,
            &config
        )
        .functions
        .len(),
        1
    );

    let disabled = SlopConfig {
        rules: SlopRules {
            complexity: false,
            ..Default::default()
        },
        ..config
    };
    let before = snapshot(Vec::new(), &disabled);
    let result = compare(
        PriorEvidence::Ready(&before),
        [&current],
        &evidence,
        &disabled,
        PROJECT_SCOPE,
        SlopMode::Block,
    );
    assert!(!result.compared && result.findings.is_empty() && result.diagnostics.is_empty());
}

#[test]
fn all_structural_metrics_have_strict_thresholds_and_exact_diagnostics() {
    let limits = SlopThresholds::default();
    let mut input = file("calc.rs", &[("dispatch", limits.max_cc + 1)]);
    input.sloc = limits.max_file_sloc + 1;
    let f = &mut input.functions[0];
    f.max_nesting = limits.max_nesting + 1;
    f.param_count = limits.max_params + 1;
    f.sloc = limits.max_function_sloc + 1;
    let findings = hotspot_findings(&input, &limits);
    assert_eq!(
        findings
            .iter()
            .map(|f| f.rule.as_deref())
            .collect::<Vec<_>>(),
        [
            "slop/complexity",
            "slop/nesting",
            "slop/function-size",
            "slop/param-bloat",
            "slop/file-size"
        ]
        .map(Some)
    );
    assert!(findings.iter().all(|f| is_hotspot_rule(f.rule.as_deref())));
    assert!(!is_hotspot_rule(Some("slop/duplication")));
    assert!(!is_hotspot_rule(None));
    assert_eq!(
        findings[0],
        warning(
            Path::new("calc.rs"),
            7,
            "slop/complexity",
            "dispatch has cyclomatic complexity 11 (limit 10)"
        )
    );
    assert_eq!(findings[4].location.line, Some(1));
    assert_eq!(findings[4].message, "File has 401 source lines (limit 400)");
    let config = SlopConfig::default();
    let before = snapshot(vec![input.clone()], &config);
    assert!(
        compare_project(&before, &[input.clone()], &config)
            .findings
            .is_empty()
    );
    input.functions[0].max_nesting += 1;
    input.functions[0].sloc += 1;
    input.functions[0].param_count += 1;
    input.sloc += 1;
    assert_eq!(
        compare_project(&before, &[input], &config).findings.len(),
        4
    );
}

#[test]
fn clone_findings_keep_peer_links_when_projected_to_touched_paths() {
    let member = |path: &str, line| CloneMember {
        path: path.into(),
        start_line: line,
        end_line: line + 3,
        token_count: 125,
        line_count: 4,
    };
    let group = CloneGroup {
        id: "presentation-9".into(),
        token_count: 125,
        members: vec![member("a.rs", 2), member("b.rs", 8)],
    };
    let all = clone_findings(std::slice::from_ref(&group), None);
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].location.line, Some(2));
    assert_eq!(all[0].message, "125 duplicated tokens also occur at b.rs:8");
    assert_eq!(all[1].message, "125 duplicated tokens also occur at a.rs:2");
    assert_eq!(
        clone_findings(&[group], Some(&BTreeSet::from(["b.rs".into()]))),
        &all[1..]
    );
}
