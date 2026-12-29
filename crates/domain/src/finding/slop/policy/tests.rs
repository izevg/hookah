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

#[test]
fn hinge_matches_unsigned_reference_at_boundaries() {
    for value in [0, 1, 9, 10, 11, 100, u32::MAX] {
        for limit in [0, 1, 10, 100, u32::MAX] {
            let expected = (i64::from(value) - i64::from(limit)).max(0) as u32;
            assert_eq!(excess(value, limit), expected);
        }
    }
}

#[test]
fn split_witnesses_compare_each_helper_independently() {
    let config = SlopConfig::default();
    let path = "dispatch.rs";
    let before = snapshot(vec![file(path, &[("dispatch", 22)])], &config);
    for (functions, count) in [
        (vec![("dispatch", 10), ("scan", 10), ("parse", 10)], 0),
        (vec![("dispatch", 10), ("scan", 12), ("parse", 12)], 2),
        (vec![("dispatch", 1), ("scan", 21)], 1),
        (
            vec![
                ("dispatch", 10),
                ("scan", 19),
                ("a", 1),
                ("b", 1),
                ("c", 1),
                ("d", 1),
                ("e", 1),
            ],
            1,
        ),
        (vec![("dispatch", 22)], 0),
        (vec![("dispatch", 23)], 1),
        (Vec::new(), 0),
    ] {
        let result = compare_project(&before, &[file(path, &functions)], &config);
        assert!(result.compared);
        assert!(result.diagnostics.is_empty());
        assert_eq!(result.findings.len(), count, "{functions:?}");
        assert!(
            result
                .findings
                .iter()
                .all(|f| f.rule.as_deref() == Some("slop/complexity"))
        );
    }
}

#[test]
fn comparison_enforces_mode_status_schema_scope_and_policy_in_order() {
    let config = SlopConfig::default();
    let files = [file("dispatch.rs", &[("dispatch", 20)])];
    let native = NativeEvidence::new();
    for (reason, label) in [
        (ComparisonReason::Absent, "Absent:"),
        (ComparisonReason::Failed, "Failed:"),
        (ComparisonReason::InProgress, "InProgress:"),
        (ComparisonReason::Schema, "Schema:"),
    ] {
        let unavailable = PriorEvidence::Unavailable(reason);
        let off = compare(
            unavailable,
            &files,
            &native,
            &config,
            "other",
            SlopMode::Off,
        );
        assert!(!off.compared && off.diagnostics.is_empty() && off.findings.is_empty());
        let result = compare(
            unavailable,
            &files,
            &native,
            &config,
            "other",
            SlopMode::Warn,
        );
        assert!(!result.compared && result.findings.is_empty());
        assert_eq!(result.diagnostics, [(reason, None)]);
        assert!(reason.message().starts_with(label));
    }
    let ready = snapshot(Vec::new(), &config);
    let mut before = ready.clone();
    before.schema_version = "1".into();
    before.rule_version = "1".into();
    before.scope = "other".into();
    before.policy = "other".into();
    for reason in [
        ComparisonReason::Schema,
        ComparisonReason::Schema,
        ComparisonReason::Scope,
        ComparisonReason::Policy,
    ] {
        let result = compare_project(&before, &files, &config);
        assert!(!result.compared && result.findings.is_empty());
        assert_eq!(result.diagnostics, [(reason, None)]);
        match reason {
            ComparisonReason::Schema if before.schema_version != ready.schema_version => {
                before.schema_version.clone_from(&ready.schema_version)
            }
            ComparisonReason::Schema => before.rule_version.clone_from(&ready.rule_version),
            ComparisonReason::Scope => before.scope.clone_from(&ready.scope),
            ComparisonReason::Policy => before.policy.clone_from(&ready.policy),
            _ => unreachable!(),
        }
    }
    let changed = SlopConfig {
        thresholds: SlopThresholds {
            max_cc: 11,
            ..Default::default()
        },
        ..config
    };
    assert_eq!(
        compare_project(&ready, &files, &changed).diagnostics,
        [(ComparisonReason::Policy, None)]
    );
    let incoherent = compare_project(&unavailable_snapshot(&changed), &files, &changed);
    assert!(!incoherent.compared && incoherent.findings.is_empty());
    assert_eq!(incoherent.diagnostics, [(ComparisonReason::Partial, None)]);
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
    assert_eq!(before.functions.len(), 2);
    assert_eq!(before.ambiguous.len(), 3);
    assert_eq!(before.test_files, BTreeSet::from([test.path.clone()]));
    let changed_role = FileSlop {
        is_test: false,
        ..test.clone()
    };
    let mismatch = compare_project(&before, &[changed_role], &config);
    assert!(!mismatch.compared && mismatch.findings.is_empty());
    assert_eq!(
        mismatch.diagnostics,
        [(ComparisonReason::Scope, Some(test.path.clone()))]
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
