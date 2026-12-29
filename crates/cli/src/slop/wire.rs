use std::path::PathBuf;

use hookah_domain::path::slashed;
use hookah_domain::slop::{
    CloneBucketEvidence, EvidenceVector, MetricPopulation, ReviewSiteEvidence, RoleSlopSummary,
    SlopSummary, SuppressionBreadth, SuppressionScope,
};
use serde_json::{Value, json};

/// Bounded display cap per review site category in JSON; total counts remain uncapped and any
/// omitted items are reported explicitly in `sites.omitted`.
const MAX_REVIEW_SITES: usize = 256;

pub(crate) fn summary_json(summary: Option<SlopSummary>) -> Value {
    summary.map_or(Value::Null, |summary| {
        json!({
            "structural_excess": summary.structural_excess,
            "over_limit_entities": summary.over_limit_entities,
            "duplicated_lines": summary.duplicated_lines,
            "review_sites": summary.review_sites,
            "findings_count": summary.findings_count,
            "total_findings": summary.total_findings,
            "measured_production_files": summary.measured_production_files,
            "measured_test_files": summary.measured_test_files,
            "production": role_summary_json(summary.production),
            "test": role_summary_json(summary.test),
            "partial": summary.partial,
        })
    })
}

fn role_summary_json(role: RoleSlopSummary) -> Value {
    json!({
        "files": role.files,
        "measured_files": role.measured_files,
        "structural_excess": role.structural_excess,
        "over_limit_entities": role.over_limit_entities,
        "duplicated_lines": role.duplicated_lines,
        "review_sites": role.review_sites,
        "findings_count": role.findings_count,
    })
}

pub(crate) fn buckets_json(buckets: &[CloneBucketEvidence]) -> Value {
    json!(
        buckets
            .iter()
            .map(|bucket| {
                json!({
                    "role": if bucket.is_test { "test" } else { "production" },
                    "language": bucket.language,
                    "status": bucket.status,
                    "clone_search_truncated": bucket.clone_search_truncated,
                    "truncation_reason": bucket.truncation_reason,
                    "peers": bucket.peers.iter().map(|p| slashed(p)).collect::<Vec<_>>(),
                    "unavailable_peers": bucket.unavailable_peers,
                    "eligible_tokens": bucket.eligible_tokens,
                    "eligible_lines": bucket.eligible_lines,
                    "exact_tokens": bucket.exact_tokens,
                    "exact_lines": bucket.exact_lines,
                    "parameterized_tokens": bucket.parameterized_tokens,
                    "parameterized_lines": bucket.parameterized_lines,
                    "union_tokens": bucket.union_tokens,
                    "union_lines": bucket.union_lines,
                })
            })
            .collect::<Vec<_>>()
    )
}

pub(crate) fn families_json(evidence: &EvidenceVector, summaries: [String; 3]) -> Value {
    let [structural_summary, duplication_summary, review_summary] = summaries;
    let s = &evidence.structural;
    let d = &evidence.duplication;
    let r = &evidence.review;
    let histogram: Vec<Value> = s
        .decision_histogram
        .iter()
        .map(|(&(depth, kind), &count)| {
            json!({ "depth": depth, "kind": kind.name(), "count": count })
        })
        .collect();
    json!([
        {
            "family": "structural",
            "status": s.coverage.status.name(),
            "reasons": s.coverage.reasons,
            "extensive": {
                "cc_excess": s.excess.cc, "nesting_excess": s.excess.nesting,
                "arity_excess": s.excess.arity, "function_sloc_excess": s.excess.function_sloc,
                "file_sloc_excess": s.excess.file_sloc, "over_limit_entities": s.excess.over_limit_entities,
                "decision_load": s.decision_load, "decision_events": s.decision_events,
            },
            "context": {
                "functions": s.functions, "files": s.files, "sloc": s.sloc,
                "cc_p50": s.distribution.map(|cc| cc.p50), "cc_p90": s.distribution.map(|cc| cc.p90),
                "cc_max": s.distribution.map(|cc| cc.max), "over_limit_fraction": s.over_limit_fraction(),
                "excess_per_ksloc": s.excess_per_ksloc(),
                "metrics": {
                    "cc": metric_population_json(s.metrics.cc),
                    "nesting": metric_population_json(s.metrics.nesting),
                    "arity": metric_population_json(s.metrics.arity),
                    "function_sloc": metric_population_json(s.metrics.function_sloc),
                    "file_sloc": metric_population_json(s.metrics.file_sloc),
                },
                "decision_histogram": histogram,
            },
            "summary": structural_summary,
        },
        {
            "family": "duplication",
            "status": d.coverage.status.name(),
            "reasons": d.coverage.reasons,
            "extensive": {
                "duplicated_lines": d.counts.duplicated_lines,
                "duplicated_tokens": d.counts.duplicated_tokens,
                "exact_lines": d.counts.exact_lines,
                "exact_tokens": d.counts.exact_tokens,
                "parameterized_lines": d.counts.parameterized_lines,
                "parameterized_tokens": d.counts.parameterized_tokens,
                "clone_groups": d.clone_groups,
            },
            "context": {
                "eligible_lines": d.eligible_lines, "eligible_tokens": d.eligible_tokens,
                "duplicated_fraction": d.duplicated_fraction(),
                "clone_search_truncated": d.clone_search_truncated,
            },
            "summary": duplication_summary,
        },
        {
            "family": "review",
            "status": r.coverage.status.name(),
            "reasons": r.coverage.reasons,
            "extensive": {
                "review_sites": r.counts.sites(), "handlers": r.counts.handlers,
                "placeholders": r.counts.placeholders, "suppressions": r.counts.suppressions,
                "comment_spans": r.counts.comment_spans,
                "suppression_affected_lines": r.suppression_affected_lines,
            },
            "context": {
                "sloc": r.sloc,
                "sites_per_ksloc": r.sites_per_ksloc(),
                "advisory_comments": r.advisory_comments,
                "sites": review_sites_json(&r.sites),
            },
            "summary": review_summary,
        },
    ])
}

fn metric_population_json(metric: MetricPopulation) -> Value {
    json!({
        "excess": metric.excess,
        "over_limit": metric.over_limit,
        "n": metric.n,
        "p50": metric.p50,
        "p90": metric.p90,
        "max": metric.max,
    })
}

fn review_sites_json(sites: &ReviewSiteEvidence) -> Value {
    let (handlers, omitted_h) = capped_map(&sites.handlers, |(path, site)| {
        json!({
            "path": slashed(path),
            "line": site.line,
            "breadth": site.breadth.name(),
            "body_shape": site.body.name(),
        })
    });
    let (placeholders, omitted_p) = capped_map(&sites.placeholders, |(path, site)| {
        json!({
            "path": slashed(path),
            "line": site.line,
            "kind": site.kind.name(),
        })
    });
    let (suppressions, omitted_s) = capped_map(&sites.suppressions, |(path, site)| {
        json!({
            "path": slashed(path),
            "line": site.line,
            "directive": site.directive,
            "breadth": suppression_breadth_json(&site.breadth),
            "scope": suppression_scope_json(site.scope),
        })
    });
    let (comment_spans, omitted_cs) = capped_map(&sites.comment_spans, |(path, span)| {
        json!({
            "path": slashed(path),
            "line": span.line,
            "tags": span.tags.iter().map(|t| t.name()).collect::<Vec<_>>(),
            "advisory_only": span.advisory_only,
        })
    });
    let (comment_regions, omitted_cr) = capped_map(&sites.comment_regions, |(path, region)| {
        json!({
            "path": slashed(path),
            "start_line": region.start_line,
            "end_line": region.end_line,
            "tag": region.tag.name(),
            "advisory_only": region.advisory_only,
        })
    });
    let omitted = omitted_h + omitted_p + omitted_s + omitted_cs + omitted_cr;
    json!({
        "handlers": handlers,
        "placeholders": placeholders,
        "suppressions": suppressions,
        "comment_spans": comment_spans,
        "comment_regions": comment_regions,
        "omitted": omitted,
    })
}

fn capped_map<T>(items: &[T], render: impl Fn(&T) -> Value) -> (Vec<Value>, usize) {
    let shown = items.len().min(MAX_REVIEW_SITES);
    let values = items[..shown].iter().map(render).collect();
    (values, items.len() - shown)
}

fn suppression_breadth_json(breadth: &SuppressionBreadth) -> Value {
    match breadth {
        SuppressionBreadth::Named(names) => json!({ "kind": "named", "names": names }),
        SuppressionBreadth::Blanket => json!({ "kind": "blanket" }),
        SuppressionBreadth::Unknown => json!({ "kind": "unknown" }),
    }
}

fn suppression_scope_json(scope: SuppressionScope) -> Value {
    match scope {
        SuppressionScope::Line(line) => json!({ "kind": "line", "line": line }),
        SuppressionScope::File => json!({ "kind": "file" }),
        SuppressionScope::Region {
            start_line,
            end_line,
        } => json!({ "kind": "region", "start_line": start_line, "end_line": end_line }),
        SuppressionScope::Unknown => json!({ "kind": "unknown" }),
    }
}

pub(crate) fn selection_json(
    mode: &str,
    selected_paths: &[PathBuf],
    peer_universe: &str,
    total_files: usize,
    displayed_files: usize,
) -> Value {
    json!({
        "mode": mode,
        "selected_paths": selected_paths.iter().map(|p| slashed(p)).collect::<Vec<_>>(),
        "peer_universe": peer_universe,
        "total_files": total_files,
        "displayed_files": displayed_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hookah_domain::slop::{
        BodyShape, CommentRegion, CommentSpan, CommentTag, HandlerBreadth, HandlerSite,
        PlaceholderKind, PlaceholderSite, SuppressionSite,
    };

    fn named_suppression() -> SuppressionSite {
        SuppressionSite {
            line: 5,
            directive: "allow",
            breadth: SuppressionBreadth::Named(vec!["dead_code".into()]),
            scope: SuppressionScope::Region {
                start_line: 6,
                end_line: 8,
            },
        }
    }

    #[test]
    fn review_json_counts_omissions_across_every_capped_category() {
        let sites = ReviewSiteEvidence {
            handlers: vec![
                (
                    "app.rs".into(),
                    HandlerSite {
                        line: 1,
                        breadth: HandlerBreadth::Broad,
                        body: BodyShape::Empty,
                    }
                );
                257
            ],
            placeholders: vec![
                (
                    "app.rs".into(),
                    PlaceholderSite {
                        line: 2,
                        start_byte: 8,
                        kind: PlaceholderKind::RustTodo,
                    }
                );
                258
            ],
            suppressions: vec![("app.rs".into(), named_suppression()); 259],
            comment_spans: vec![
                (
                    "app.rs".into(),
                    CommentSpan {
                        bytes: 10..14,
                        line: 3,
                        tags: vec![CommentTag::Banner],
                        advisory_only: true,
                    }
                );
                260
            ],
            comment_regions: vec![
                (
                    "app.rs".into(),
                    CommentRegion {
                        start_line: 4,
                        end_line: 8,
                        tag: CommentTag::Density,
                        advisory_only: true,
                    }
                );
                261
            ],
        };

        let report = review_sites_json(&sites);

        assert_eq!(report["omitted"], 15);
        assert_eq!(report["handlers"].as_array().map(Vec::len), Some(256));
    }

    #[test]
    fn review_json_preserves_named_suppression_and_affected_region() {
        let sites = ReviewSiteEvidence {
            suppressions: vec![("app.rs".into(), named_suppression())],
            ..Default::default()
        };

        let report = review_sites_json(&sites);

        assert_eq!(
            report["suppressions"],
            json!([{
                "path": "app.rs",
                "line": 5,
                "directive": "allow",
                "breadth": { "kind": "named", "names": ["dead_code"] },
                "scope": { "kind": "region", "start_line": 6, "end_line": 8 }
            }])
        );
    }
}
