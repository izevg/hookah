use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::finding::{Finding, Location, Severity};
use crate::toolchain::CheckKind;

use super::{
    CloneGroup, FileSlop, FunctionSnapshot, ProjectSlop, SlopScore, SlopSnapshot, SlopThresholds,
    score_project,
};

pub fn warning(path: &Path, line: u32, rule: &'static str, message: impl Into<String>) -> Finding {
    Finding::new(
        CheckKind::Slop,
        Severity::Warning,
        Location::line(path, line),
        message,
    )
    .with_rule(rule)
}

/// Whether the rule is compared numerically against a sloppiness snapshot.
pub fn is_hotspot_rule(rule: Option<&str>) -> bool {
    matches!(
        rule,
        Some(
            "slop/complexity"
                | "slop/nesting"
                | "slop/function-size"
                | "slop/param-bloat"
                | "slop/file-size"
        )
    )
}

pub fn hotspot_findings(
    file: &FileSlop,
    thresholds: &SlopThresholds,
    snapshot: Option<&SlopSnapshot>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut occurrences = BTreeMap::new();
    for function in &file.functions {
        let previous = snapshot.and_then(|s| {
            let name = snapshot_name(&function.name, &mut occurrences);
            s.functions.get(&(file.path.clone(), name))
        });
        let measurements = [
            (
                "slop/complexity",
                "cyclomatic complexity",
                function.cc,
                thresholds.max_cc,
                previous.map(|p| p.cc),
            ),
            (
                "slop/nesting",
                "nesting depth",
                function.max_nesting,
                thresholds.max_nesting,
                previous.map(|p| p.max_nesting),
            ),
            (
                "slop/function-size",
                "source lines",
                function.sloc,
                thresholds.max_function_sloc,
                previous.map(|p| p.sloc),
            ),
            (
                "slop/param-bloat",
                "parameters",
                function.param_count,
                thresholds.max_params,
                previous.map(|p| p.param_count),
            ),
        ];
        for (rule, label, value, max, before) in measurements {
            if value > max && before.is_none_or(|before| value > before) {
                findings.push(warning(
                    &file.path,
                    function.start_line,
                    rule,
                    format!("{} has {label} {value} (limit {max})", function.name),
                ));
            }
        }
    }
    let previous_sloc = snapshot.and_then(|s| s.file_sloc.get(&file.path));
    if file.sloc > thresholds.max_file_sloc
        && previous_sloc.is_none_or(|&before| file.sloc > before)
    {
        findings.push(warning(
            &file.path,
            1,
            "slop/file-size",
            format!(
                "File has {} source lines (limit {})",
                file.sloc, thresholds.max_file_sloc
            ),
        ));
    }
    findings
}

pub fn clone_findings(groups: &[CloneGroup], touched: Option<&BTreeSet<PathBuf>>) -> Vec<Finding> {
    let mut findings = Vec::new();
    for group in groups {
        for (index, member) in group.members.iter().enumerate() {
            if touched.is_some_and(|paths| !paths.contains(&member.path)) {
                continue;
            }
            if let Some(peer) = group.members.get(usize::from(index == 0)) {
                let location = Location::line(&peer.path, peer.start_line);
                findings.push(warning(
                    &member.path,
                    member.start_line,
                    "slop/duplication",
                    format!(
                        "{} duplicated tokens also occur at {location}",
                        group.token_count
                    ),
                ));
            }
        }
    }
    findings
}

pub fn snapshot_from_project(project: &ProjectSlop, thresholds: &SlopThresholds) -> SlopSnapshot {
    SlopSnapshot {
        index: score_project(project, thresholds).index,
        functions: project
            .files
            .iter()
            .flat_map(|file| {
                let mut occurrences = BTreeMap::new();
                file.functions.iter().map(move |f| {
                    (
                        (file.path.clone(), snapshot_name(&f.name, &mut occurrences)),
                        FunctionSnapshot {
                            cc: f.cc,
                            max_nesting: f.max_nesting,
                            sloc: f.sloc,
                            param_count: f.param_count,
                        },
                    )
                })
            })
            .collect(),
        file_sloc: project
            .files
            .iter()
            .map(|file| (file.path.clone(), file.sloc))
            .collect(),
    }
}

fn snapshot_name<'a>(name: &'a str, occurrences: &mut BTreeMap<&'a str, usize>) -> String {
    let ordinal = occurrences.entry(name).or_insert(0);
    *ordinal += 1;
    if *ordinal == 1 {
        name.to_owned()
    } else {
        format!("{name}#{ordinal}")
    }
}

pub fn regression_notice(
    before: &SlopSnapshot,
    after: &SlopScore,
    thresholds: &SlopThresholds,
) -> Option<String> {
    index_regression_notice(before.index, after.index, thresholds)
}

/// Reports a score increase beyond the configured allowance.
pub fn index_regression_notice(
    previous: u8,
    index: u8,
    thresholds: &SlopThresholds,
) -> Option<String> {
    let delta = thresholds.max_index_delta;
    (index > previous.saturating_add(delta)).then(|| {
        format!("Sloppiness index rose from {previous} to {index} (allowed increase {delta})")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slop::FunctionMetrics;

    #[test]
    fn hotspots_exclude_values_at_the_limit_and_include_each_metric_above_it() {
        let thresholds = SlopThresholds::default();
        let file = |over| FileSlop {
            path: "parse.rs".into(),
            sloc: thresholds.max_file_sloc + over,
            functions: vec![FunctionMetrics {
                name: "parse".into(),
                start_line: 9,
                cc: thresholds.max_cc + over,
                max_nesting: thresholds.max_nesting + over,
                sloc: thresholds.max_function_sloc + over,
                param_count: thresholds.max_params + over,
                ..FunctionMetrics::default()
            }],
            ..FileSlop::default()
        };
        assert!(hotspot_findings(&file(0), &thresholds, None).is_empty());

        let findings = hotspot_findings(&file(1), &thresholds, None);
        assert_eq!(
            findings
                .iter()
                .map(|finding| (finding.rule.as_deref(), finding.location.line))
                .collect::<Vec<_>>(),
            [
                (Some("slop/complexity"), Some(9)),
                (Some("slop/nesting"), Some(9)),
                (Some("slop/function-size"), Some(9)),
                (Some("slop/param-bloat"), Some(9)),
                (Some("slop/file-size"), Some(1)),
            ]
        );
        assert!(findings.iter().all(|finding| {
            is_hotspot_rule(finding.rule.as_deref())
                && finding.kind == CheckKind::Slop
                && finding.severity == Severity::Warning
                && finding.location.path == Path::new("parse.rs")
        }));
        assert!(!is_hotspot_rule(Some("slop/duplication")));
        assert!(!is_hotspot_rule(None));
    }

    #[test]
    fn reports_size_and_parameter_growth_only_above_snapshot() {
        let path = PathBuf::from("large.rs");
        let make = |sloc, param_count| FileSlop {
            path: path.clone(),
            sloc,
            functions: vec![FunctionMetrics {
                name: "parse".into(),
                start_line: 3,
                param_count,
                ..Default::default()
            }],
            ..Default::default()
        };
        let thresholds = SlopThresholds::default();
        let before = snapshot_from_project(
            &ProjectSlop {
                files: vec![make(450, 8)],
                ..Default::default()
            },
            &thresholds,
        );
        assert!(hotspot_findings(&make(440, 7), &thresholds, Some(&before)).is_empty());
        assert!(hotspot_findings(&make(450, 8), &thresholds, Some(&before)).is_empty());
        let before = snapshot_from_project(
            &ProjectSlop {
                files: vec![make(450, 7)],
                ..Default::default()
            },
            &thresholds,
        );
        let findings = hotspot_findings(&make(460, 8), &thresholds, Some(&before));
        assert_eq!(
            findings
                .iter()
                .filter_map(|f| f.rule.as_deref())
                .collect::<Vec<_>>(),
            ["slop/param-bloat", "slop/file-size"]
        );
    }

    #[test]
    fn same_named_functions_have_distinct_snapshot_entries() {
        let function = |cc| FunctionMetrics {
            name: "handle".into(),
            cc,
            ..Default::default()
        };
        let mut project = ProjectSlop {
            files: vec![FileSlop {
                path: "Events.java".into(),
                functions: vec![function(12), function(16)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let thresholds = SlopThresholds::default();
        let before = snapshot_from_project(&project, &thresholds);
        assert_eq!(
            before
                .functions
                .iter()
                .map(|((_, name), metrics)| (name.as_str(), metrics.cc))
                .collect::<Vec<_>>(),
            [("handle", 12), ("handle#2", 16)]
        );
        project.files[0].functions = vec![function(14), function(15)];
        let findings = hotspot_findings(&project.files[0], &thresholds, Some(&before));
        assert_eq!(findings.len(), 1);
        assert!(findings[0].message.contains("14"));
    }

    #[test]
    fn warns_above_the_allowed_index_increase() {
        let thresholds = SlopThresholds::default();
        let before = SlopSnapshot {
            index: 10,
            ..Default::default()
        };
        let mut after = score_project(&ProjectSlop::default(), &thresholds);
        after.index = 13;
        assert_eq!(regression_notice(&before, &after, &thresholds), None);
        after.index = 14;
        assert!(
            regression_notice(&before, &after, &thresholds)
                .is_some_and(|message| message.contains("10 to 14") && !message.contains('\n'))
        );
    }

    #[test]
    fn clone_findings_name_an_untouched_peer() {
        let member = |path: &str, line| crate::slop::CloneMember {
            path: path.into(),
            start_line: line,
            end_line: line + 4,
            token_count: 100,
            line_count: 5,
        };
        let groups = [CloneGroup {
            id: "clone-group-1".into(),
            token_count: 100,
            members: vec![
                member("old.ts", 12),
                member("edit.ts", 3),
                member("first.ts", 1),
            ],
        }];
        let touched = BTreeSet::from([PathBuf::from("edit.ts")]);
        let findings = clone_findings(&groups, Some(&touched));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].location, Location::line("edit.ts", 3));
        assert!(findings[0].message.contains("old.ts:12"));
    }

    #[test]
    fn reports_only_new_or_worsening_complexity() {
        let functions = [("new", 12), ("worse", 14), ("better", 12), ("same", 14)]
            .into_iter()
            .map(|(name, cc)| FunctionMetrics {
                name: name.into(),
                cc,
                ..Default::default()
            })
            .collect();
        let file = FileSlop {
            path: "sample.rs".into(),
            functions,
            ..Default::default()
        };
        let snapshot = SlopSnapshot {
            functions: [("worse", 12), ("better", 16), ("same", 14)]
                .into_iter()
                .map(|(name, cc)| {
                    (
                        (file.path.clone(), name.into()),
                        FunctionSnapshot {
                            cc,
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            ..Default::default()
        };
        let findings = hotspot_findings(&file, &SlopThresholds::default(), Some(&snapshot));
        assert_eq!(findings.len(), 2);
        assert!(findings[0].message.contains("new"));
        assert!(findings[1].message.contains("worse"));
    }
}
