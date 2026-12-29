use super::*;
use crate::slop::{CloneGroup, CloneMember, FunctionMetrics, warning};
use std::path::Path;

fn source(path: &str, sloc: u32, cc: u32) -> FileSlop {
    FileSlop {
        path: path.into(),
        sloc,
        state: AnalysisState::Complete,
        duplicated_lines: 4,
        functions: vec![FunctionMetrics {
            name: "dispatch".into(),
            cc,
            sloc: 84,
            max_nesting: 5,
            param_count: 7,
            ..Default::default()
        }],
        findings: vec![warning(Path::new(path), 1, "slop/complexity", "complexity")],
        ..FileSlop::default()
    }
}

#[test]
fn projects_add_extensive_observations_and_sum_exposure_before_rates() {
    let source_file = source("src/dispatch.rs", 410, 12);
    let test_file = FileSlop {
        is_test: true,
        ..source("tests/dispatch.rs", 900, 30)
    };
    let group = |path: PathBuf| CloneGroup {
        id: "group".into(),
        token_count: 110,
        members: vec![CloneMember {
            path,
            start_line: 1,
            end_line: 4,
            token_count: 110,
            line_count: 4,
        }],
    };
    let report = ProjectSlop {
        production_clones: vec![group(source_file.path.clone()), group("other.rs".into())],
        files: vec![source_file.clone(), test_file],
        ..Default::default()
    };
    let observation = NativeFileEvidence {
        language: Some("rust"),
        structure_state: AnalysisState::Complete,
        duplication: CloneMeasurement {
            state: AnalysisState::Complete,
            eligible_lines: 100,
            eligible_tokens: 200,
            duplicated_lines: 9,
            duplicated_tokens: 70,
            exact_lines: 2,
            parameterized_lines: 8,
            ..Default::default()
        },
        observations: SourceObservations {
            decisions: vec![DecisionProfile {
                function_index: 0,
                histogram: BTreeMap::new(),
                event_count: 13,
                load: Some(27),
                complete: true,
            }],
            handlers: vec![
                HandlerSite {
                    line: 1,
                    breadth: HandlerBreadth::Broad,
                    body: BodyShape::Empty
                };
                2
            ],
            placeholders: vec![
                PlaceholderSite {
                    line: 1,
                    start_byte: 0,
                    kind: PlaceholderKind::RustTodo
                };
                3
            ],
            suppressions: SuppressionReport {
                sites: vec![
                    SuppressionSite {
                        line: 1,
                        directive: "allow",
                        breadth: SuppressionBreadth::Blanket,
                        scope: SuppressionScope::File
                    };
                    5
                ],
                affected_code_lines: vec![1, 2, 3],
            },
            comments: CommentEvidence {
                spans: vec![
                    CommentSpan {
                        bytes: 0..1,
                        line: 1,
                        tags: vec![CommentTag::Banner],
                        advisory_only: true
                    };
                    6
                ],
                regions: vec![CommentRegion {
                    start_line: 1,
                    end_line: 5,
                    tag: CommentTag::Density,
                    advisory_only: true,
                }],
            },
            ..Default::default()
        },
    };
    let facts = NativeEvidence::from([(source_file.path.clone(), observation.clone())]);
    let config = SlopConfig::default();
    let selected = BTreeSet::from([source_file.path.clone()]);
    let vector = EvidenceVector::from_project(&report, &facts, &config, Some(&selected));
    let structural = &vector.structural;
    assert_eq!(
        structural.excess,
        StructuralExcess {
            cc: 2,
            nesting: 1,
            arity: 1,
            function_sloc: 4,
            file_sloc: 10,
            over_limit_entities: 2
        }
    );
    assert_eq!(structural.decision_load, 27);
    assert_eq!(structural.over_limit_fraction(), Some(1.0));
    assert_eq!(structural.excess_per_ksloc(), Some(18.0 / 410.0 * 1000.0));
    assert_eq!(structural.distribution.map(|cc| cc.max), Some(12));
    assert_eq!(vector.duplication.clone_groups, 1);
    assert_eq!(vector.duplication.duplicated_fraction(), Some(0.09));
    assert_eq!(
        vector.duplication.counts,
        DuplicationCounts {
            duplicated_lines: 9,
            duplicated_tokens: 70,
            exact_lines: 2,
            exact_tokens: 0,
            parameterized_lines: 8,
            parameterized_tokens: 0,
        }
    );
    assert_eq!(vector.duplication.eligible_tokens, 200);
    assert!(!vector.duplication.clone_search_truncated);
    assert_eq!(vector.review.sites_per_ksloc(), Some(10.0 / 410.0 * 1000.0));
    assert_eq!(vector.review.advisory_comments, 7);
    assert_eq!(vector.review.counts.comment_spans, 6);
    assert_eq!(
        vector.summary(),
        SlopSummary {
            structural_excess: 18,
            over_limit_entities: 2,
            duplicated_lines: 9,
            review_sites: 10,
            findings_count: 1,
            total_findings: 1,
            measured_production_files: 1,
            measured_test_files: 0,
            production: RoleSlopSummary {
                files: 1,
                measured_files: 1,
                structural_excess: 18,
                over_limit_entities: 2,
                duplicated_lines: 9,
                review_sites: 10,
                findings_count: 1,
            },
            test: RoleSlopSummary::default(),
            partial: false,
        }
    );
    let full = EvidenceVector::from_project(&report, &facts, &config, None);
    assert_eq!(full.duplication.clone_groups, 2);
    assert_eq!(full.summary().production, vector.summary().production);
    assert_eq!(full.summary().test.measured_files, 1);
    assert_eq!(full.summary().test.findings_count, 1);
    assert_eq!(full.summary().total_findings, 2);
    let row = FileEvidenceRow::measure(&source_file, Some(&observation), &config);
    assert_eq!(row.language, Some("rust"));
    assert_eq!(row.max_cc, Some(12));
    assert_eq!(row.status, "complete");
    assert_eq!(row.decision_load, 27);
    assert_eq!(row.findings, 1);
    assert_eq!(row.metric_rank(), (18, 9, 10, 1, 410));
    let fallback = FileEvidenceRow::measure(&source_file, None, &config);
    assert_eq!(fallback.duplicated_lines, 4);
    assert_eq!(fallback.review_sites, 0);
    assert_eq!(fallback.decision_load, 0);
    assert_eq!(fallback.language, None);
}

#[test]
fn unavailable_source_contributes_no_review_exposure() {
    let path = PathBuf::from("missing.rs");
    let state = AnalysisState::Incomplete("Source unavailable".into());
    let file = FileSlop {
        path,
        sloc: 12,
        state: state.clone(),
        ..Default::default()
    };
    let native = NativeFileEvidence {
        structure_state: state,
        observations: SourceObservations {
            source_unavailable: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut review = ReviewEvidence::default();

    review.measure(&file, Some(&native));

    assert_eq!(review.sloc, 0);
    assert_eq!(review.sites_per_ksloc(), None);
}

#[test]
fn unavailable_source_contributes_no_clone_observations() {
    let file = FileSlop {
        path: "missing.rs".into(),
        ..Default::default()
    };
    let native = NativeFileEvidence {
        observations: SourceObservations {
            source_unavailable: true,
            ..Default::default()
        },
        duplication: CloneMeasurement {
            state: AnalysisState::Incomplete("Source unavailable".into()),
            eligible_lines: 12,
            eligible_tokens: 24,
            duplicated_lines: 6,
            duplicated_tokens: 12,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut duplication = DuplicationEvidence::default();

    duplication.measure(&file, Some(&native), &file.state);

    assert_eq!(
        (duplication.eligible_lines, duplication.eligible_tokens),
        (0, 0)
    );
    assert_eq!(duplication.counts, DuplicationCounts::default());
}

#[test]
fn distinguishes_missing_empty_disabled_and_unavailable_evidence() {
    let config = SlopConfig::default();
    let path = "src/missing.rs";
    let issue = AnalysisState::Incomplete("No source available".into());
    let file = FileSlop {
        path: path.into(),
        state: issue.clone(),
        ..FileSlop::default()
    };
    let mut report = ProjectSlop {
        files: vec![file],
        ..Default::default()
    };
    let native = NativeEvidence::from([(
        path.into(),
        NativeFileEvidence {
            structure_state: issue.clone(),
            observations: SourceObservations {
                source_unavailable: true,
                ..Default::default()
            },
            duplication: CloneMeasurement {
                state: issue,
                truncated: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )]);
    let vector = EvidenceVector::from_project(&report, &native, &config, None);
    assert_eq!(
        vector.coverages().map(|coverage| coverage.status),
        [EvidenceStatus::Unavailable; 3]
    );
    assert!(vector.summary().partial);
    assert!(vector.duplication.clone_search_truncated);
    assert_eq!(vector.reasons(), ["No source available"]);
    assert_eq!(
        (
            vector.structural.over_limit_fraction(),
            vector.structural.excess_per_ksloc()
        ),
        (None, None)
    );
    assert_eq!(vector.review.sites_per_ksloc(), None);
    assert_eq!(vector.duplication.duplicated_fraction(), None);
    assert_eq!(vector.structural.distribution, None);

    report.files.push(source("src/measured.rs", 500, 20));
    let partial = EvidenceVector::from_project(&report, &native, &config, None);
    assert_eq!(
        partial.coverages().map(|coverage| coverage.status),
        [EvidenceStatus::Incomplete; 3]
    );
    assert!(partial.summary().structural_excess > 0);
    assert_eq!(partial.summary().duplicated_lines, 4);

    let empty = EvidenceVector::from_project(&report, &native, &config, Some(&BTreeSet::new()));
    assert_eq!(
        empty.coverages().map(|coverage| coverage.status),
        [EvidenceStatus::Empty; 3]
    );
    assert_eq!(empty.summary(), SlopSummary::default());
    assert!(empty.reasons().is_empty());

    report.files.truncate(1);
    report.files[0].state = AnalysisState::Unsupported;
    let unsupported = EvidenceVector::from_project(&report, &native, &config, None);
    assert_eq!(
        unsupported.coverages().map(|coverage| coverage.status),
        [EvidenceStatus::Unsupported; 3]
    );
    assert!(!unsupported.partial());
    report.files[0].state = AnalysisState::NotApplicable;
    let ignored = EvidenceVector::from_project(&report, &native, &config, None);
    assert_eq!(ignored.summary().measured_production_files, 0);
    assert_eq!(ignored.summary().production.files, 1);
    assert_eq!(ignored.summary().total_findings, 0);

    let disabled = SlopConfig {
        mode: SlopMode::Off,
        ..config
    };
    let vector = EvidenceVector::from_project(
        &ProjectSlop::default(),
        &NativeEvidence::new(),
        &disabled,
        None,
    );
    assert_eq!(
        vector.coverages().map(|coverage| coverage.status),
        [EvidenceStatus::Disabled; 3]
    );
}

#[test]
fn summary_narrows_wide_counts_without_wraparound() {
    let wide = u64::from(u32::MAX) + 23;
    let mut vector = EvidenceVector::default();
    vector.structural.excess.cc = wide;
    vector.structural.excess.over_limit_entities = wide;
    vector.review.counts.placeholders = wide;
    vector.duplication.counts.duplicated_lines = wide;
    let max = u32::MAX;
    assert_eq!(
        vector.summary(),
        SlopSummary {
            structural_excess: max,
            over_limit_entities: max,
            duplicated_lines: max,
            review_sites: max,
            findings_count: 0,
            total_findings: 0,
            measured_production_files: 0,
            measured_test_files: 0,
            production: RoleSlopSummary {
                files: 0,
                measured_files: 0,
                structural_excess: max,
                over_limit_entities: max,
                duplicated_lines: max,
                review_sites: max,
                findings_count: 0,
            },
            test: RoleSlopSummary::default(),
            partial: false,
        }
    );
}

#[test]
fn applies_family_switches_to_real_observations_and_displays_test_partiality() {
    let mut test_file = source("tests/broken.rs", 40, 15);
    test_file.is_test = true;
    test_file.state = AnalysisState::Incomplete("Unterminated test source".into());
    let source = source("src/measured.rs", 401, 11);
    let report = ProjectSlop {
        files: vec![source.clone(), test_file.clone()],
        production_clones: vec![CloneGroup {
            id: "clone".into(),
            token_count: 110,
            members: Vec::new(),
        }],
        ..Default::default()
    };
    let config = SlopConfig {
        rules: super::super::SlopRules {
            complexity: false,
            duplication: false,
            comments: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let observed = NativeEvidence::from([(
        source.path.clone(),
        NativeFileEvidence {
            structure_state: AnalysisState::Complete,
            observations: SourceObservations {
                placeholders: vec![PlaceholderSite {
                    line: 1,
                    start_byte: 0,
                    kind: PlaceholderKind::RustTodo,
                }],
                ..Default::default()
            },
            ..Default::default()
        },
    )]);
    let vector = EvidenceVector::from_project(&report, &observed, &config, None);
    assert_eq!(vector.structural.coverage.status, EvidenceStatus::Disabled);
    assert_eq!(vector.duplication.coverage.status, EvidenceStatus::Disabled);
    assert_eq!(vector.duplication.clone_groups, 0);
    assert_eq!(vector.review.coverage.status, EvidenceStatus::Complete);
    assert_eq!(vector.reasons(), ["Unterminated test source"]);
    assert!(vector.summary().partial);
    assert_eq!(vector.summary().structural_excess, 0);
    assert_eq!(vector.summary().duplicated_lines, 0);
    assert_eq!(vector.summary().review_sites, 1);
    assert_eq!(
        FileEvidenceRow::measure(&source, None, &config).structural_excess,
        0
    );

    let off = SlopConfig {
        mode: SlopMode::Off,
        ..SlopConfig::default()
    };
    let off = EvidenceVector::from_project(&report, &NativeEvidence::new(), &off, None);
    assert_eq!(
        off.coverages().map(|coverage| coverage.status),
        [EvidenceStatus::Disabled; 3]
    );
    assert_eq!(off.summary(), SlopSummary::default());
    let decision = DecisionProfile {
        function_index: 0,
        histogram: BTreeMap::new(),
        event_count: 1,
        load: Some(9),
        complete: false,
    };
    let facts = NativeFileEvidence {
        structure_state: AnalysisState::Complete,
        observations: SourceObservations {
            decisions: vec![decision],
            ..Default::default()
        },
        ..Default::default()
    };
    let row = FileEvidenceRow::measure(&source, Some(&facts), &SlopConfig::default());
    assert_eq!(row.status, "incomplete");
    assert_eq!(row.decision_load, 0);
    let source_only = BTreeSet::from([source.path.clone()]);
    let measured = EvidenceVector::from_project(
        &report,
        &NativeEvidence::from([(source.path, facts)]),
        &SlopConfig::default(),
        Some(&source_only),
    );
    assert_eq!(
        measured.reasons(),
        ["Decision load has incomplete observations"]
    );
    assert_eq!(
        measured.structural.coverage.status,
        EvidenceStatus::Incomplete
    );
}

#[test]
fn fully_disabled_rules_report_zero_measured_production_and_test_files() {
    let prod = source("src/heavy.ts", 20, 13);
    let mut test_file = source("src/heavy.test.ts", 20, 13);
    test_file.is_test = true;
    let report = ProjectSlop {
        files: vec![prod.clone(), test_file.clone()],
        ..Default::default()
    };
    let all_disabled = SlopConfig {
        mode: SlopMode::Warn,
        rules: super::super::SlopRules {
            complexity: false,
            duplication: false,
            escapes: false,
            comments: false,
            ui_a11y: false,
        },
        ..Default::default()
    };
    let vector = EvidenceVector::from_project(&report, &NativeEvidence::new(), &all_disabled, None);
    let summary = vector.summary();

    assert_eq!(
        vector.coverages().map(|c| c.status),
        [EvidenceStatus::Disabled; 3]
    );
    assert_eq!(summary.production.files, 1);
    assert_eq!(summary.production.measured_files, 0);
    assert_eq!(summary.measured_production_files, 0);
    assert_eq!(summary.test.files, 1);
    assert_eq!(summary.test.measured_files, 0);
    assert_eq!(summary.measured_test_files, 0);
    assert!(!summary.partial);
}

#[test]
fn empty_supported_file_with_enabled_rules_counts_as_measured() {
    let empty = FileSlop {
        path: PathBuf::from("empty.ts"),
        state: AnalysisState::Complete,
        ..Default::default()
    };
    let report = ProjectSlop {
        files: vec![empty],
        ..Default::default()
    };
    let vector = EvidenceVector::from_project(
        &report,
        &NativeEvidence::new(),
        &SlopConfig::default(),
        None,
    );

    assert_eq!(vector.summary().measured_production_files, 1);
    assert!(!vector.summary().partial);
}

#[test]
fn failed_unlisted_node_bucket_does_not_taint_rust_only_projection() {
    let rust = FileSlop {
        path: PathBuf::from("empty.rs"),
        state: AnalysisState::Complete,
        ..Default::default()
    };
    let node = source("a.ts", 5, 1);
    let report = ProjectSlop {
        files: vec![rust.clone(), node.clone()],
        ..Default::default()
    };
    let native = NativeEvidence {
        files: BTreeMap::from([
            (
                rust.path.clone(),
                NativeFileEvidence {
                    language: Some("rust"),
                    structure_state: AnalysisState::Complete,
                    duplication: CloneMeasurement {
                        state: AnalysisState::Complete,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ),
            (
                node.path.clone(),
                NativeFileEvidence {
                    language: Some("node"),
                    structure_state: AnalysisState::Complete,
                    duplication: CloneMeasurement {
                        state: AnalysisState::Incomplete(
                            "Clone match work budget exhausted".into(),
                        ),
                        truncated: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ),
        ]),
        buckets: vec![
            CloneBucketEvidence {
                is_test: false,
                language: "rust",
                status: "complete",
                clone_search_truncated: false,
                truncation_reason: None,
                peers: vec![rust.path.clone()],
                unavailable_peers: Vec::new(),
                eligible_tokens: 0,
                eligible_lines: 0,
                exact_tokens: 0,
                exact_lines: 0,
                parameterized_tokens: 0,
                parameterized_lines: 0,
                union_tokens: 0,
                union_lines: 0,
            },
            CloneBucketEvidence {
                is_test: false,
                language: "node",
                status: "truncated",
                clone_search_truncated: true,
                truncation_reason: Some("Clone match work budget exhausted".into()),
                peers: Vec::new(),
                unavailable_peers: Vec::new(),
                eligible_tokens: 0,
                eligible_lines: 0,
                exact_tokens: 0,
                exact_lines: 0,
                parameterized_tokens: 0,
                parameterized_lines: 0,
                union_tokens: 0,
                union_lines: 0,
            },
        ],
    };
    let selected = BTreeSet::from([rust.path]);

    let vector =
        EvidenceVector::from_project(&report, &native, &SlopConfig::default(), Some(&selected));

    assert!(!vector.partial());
    assert_eq!(vector.buckets.len(), 1);
    assert_eq!(vector.buckets[0].language, "rust");
    assert!(!vector.duplication.clone_search_truncated);
}

#[test]
fn structural_limits_exclude_entities_at_the_threshold() {
    let config = SlopConfig::default();
    let project = ProjectSlop {
        files: vec![
            source("below.rs", 399, 9),
            source("at.rs", 400, 10),
            source("above.rs", 401, 11),
            source("another_above.rs", 380, 12),
        ],
        ..Default::default()
    };
    let limits = SlopThresholds {
        max_nesting: 5,
        max_params: 7,
        max_function_sloc: 84,
        ..config.thresholds
    };

    let vector = EvidenceVector::from_project(
        &project,
        &NativeEvidence::default(),
        &SlopConfig {
            thresholds: limits,
            ..config
        },
        None,
    );

    assert_eq!(vector.structural.excess.over_limit_entities, 3);
    assert_eq!(vector.structural.metrics.cc.over_limit, 2);
}

#[test]
fn structural_coverage_reports_each_distinct_reason_once() {
    let mut coverage = FamilyCoverage::default();
    let parse_error = AnalysisState::Incomplete("parse error".into());
    let source_limit = AnalysisState::Incomplete("source limit".into());

    coverage.observe(&parse_error, false);
    coverage.observe(&source_limit, false);
    coverage.observe(&parse_error, false);
    coverage.finish(true, 3, 3);

    assert_eq!(coverage.reasons, ["parse error", "source limit"]);
    assert_eq!(coverage.status.name(), "incomplete");
}

#[test]
fn replacing_finding_counts_updates_both_roles() {
    let mut vector = EvidenceVector::default();

    vector.set_role_findings(3, 5);

    let summary = vector.summary();
    assert_eq!(
        (
            summary.production.findings_count,
            summary.test.findings_count
        ),
        (3, 5)
    );
}

#[test]
fn truncated_bucket_alone_makes_evidence_partial() {
    let vector = EvidenceVector {
        buckets: vec![CloneBucketEvidence {
            is_test: false,
            language: "rust",
            status: "incomplete",
            clone_search_truncated: true,
            truncation_reason: Some("work budget".into()),
            peers: vec!["src/lib.rs".into()],
            unavailable_peers: vec![],
            eligible_tokens: 32,
            eligible_lines: 12,
            exact_tokens: 0,
            exact_lines: 0,
            parameterized_tokens: 0,
            parameterized_lines: 0,
            union_tokens: 0,
            union_lines: 0,
        }],
        ..Default::default()
    };

    assert!(vector.partial());
}

#[test]
fn review_sites_keep_the_source_path() {
    let file = source("src/dispatch.rs", 20, 3);
    let site = HandlerSite {
        line: 8,
        breadth: HandlerBreadth::Broad,
        body: BodyShape::Empty,
    };
    let observation = NativeFileEvidence {
        structure_state: AnalysisState::Complete,
        observations: SourceObservations {
            handlers: vec![site],
            ..Default::default()
        },
        ..Default::default()
    };
    let native = NativeEvidence::from([(file.path.clone(), observation)]);
    let project = ProjectSlop {
        files: vec![file],
        ..Default::default()
    };

    let evidence = EvidenceVector::from_project(&project, &native, &SlopConfig::default(), None);

    assert_eq!(
        evidence.review.sites.handlers,
        [("src/dispatch.rs".into(), site)]
    );
}

#[test]
fn unavailable_test_source_contributes_no_measured_files() {
    let file = FileSlop {
        is_test: true,
        ..source("tests/dispatch.rs", 20, 3)
    };
    let observation = NativeFileEvidence {
        observations: SourceObservations {
            source_unavailable: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let native = NativeEvidence::from([(file.path.clone(), observation)]);
    let project = ProjectSlop {
        files: vec![file],
        ..Default::default()
    };

    let evidence = EvidenceVector::from_project(&project, &native, &SlopConfig::default(), None);

    assert_eq!(evidence.summary().test.measured_files, 0);
}

fn rules_for_ui_only() -> super::super::SlopRules {
    super::super::SlopRules {
        complexity: false,
        duplication: false,
        comments: false,
        escapes: false,
        ui_a11y: true,
    }
}

#[test]
fn a_single_general_rule_counts_a_non_ui_file_as_measured() {
    let file = source("src/dispatch.rs", 20, 3);
    let rules = rules_for_ui_only();
    let measured = |rules| {
        review::file_measured_by_rules(
            &file,
            &SlopConfig {
                rules,
                ..Default::default()
            },
        )
    };

    assert!(measured(super::super::SlopRules {
        complexity: true,
        ..rules.clone()
    }));
    assert!(measured(super::super::SlopRules {
        duplication: true,
        ..rules.clone()
    }));
    assert!(measured(super::super::SlopRules {
        comments: true,
        ..rules.clone()
    }));
    assert!(measured(super::super::SlopRules {
        escapes: true,
        ..rules
    }));
}

#[test]
fn ui_only_rule_does_not_measure_non_ui_files() {
    let file = source("src/dispatch.rs", 20, 3);
    let config = SlopConfig {
        rules: rules_for_ui_only(),
        ..Default::default()
    };

    assert!(!review::file_measured_by_rules(&file, &config));
}

#[test]
fn escape_only_analysis_counts_test_placeholders() {
    let file = FileSlop {
        is_test: true,
        ..source("tests/dispatch.rs", 20, 3)
    };
    let observation = NativeFileEvidence {
        observations: SourceObservations {
            placeholders: vec![PlaceholderSite {
                line: 2,
                start_byte: 15,
                kind: PlaceholderKind::RustTodo,
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let config = SlopConfig {
        rules: super::super::SlopRules {
            escapes: true,
            ..rules_for_ui_only()
        },
        ..Default::default()
    };
    let native = NativeEvidence::from([(file.path.clone(), observation)]);
    let project = ProjectSlop {
        files: vec![file],
        ..Default::default()
    };

    let evidence = EvidenceVector::from_project(&project, &native, &config, None);

    assert_eq!(evidence.summary().test.review_sites, 1);
}
