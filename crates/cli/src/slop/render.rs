use std::fmt::Write;

use hookah_application::{FileAudit, SlopAudit};
use hookah_domain::path::slashed;
use hookah_domain::slop::{
    ANALYZER_VERSION, EvidenceVector, RULE_VERSION, SCHEMA_VERSION, SlopSummary,
};
use hookah_domain::verdict::Report;
use serde_json::{Value, json};

pub(super) fn report(
    audit: &SlopAudit,
    json: bool,
    top: Option<usize>,
    include_tests: bool,
    limit: usize,
) -> String {
    if json {
        let row_count = top.unwrap_or(audit.files.len()).min(audit.files.len());
        return format!("{}\n", document(audit, &audit.files[..row_count], limit));
    }
    let show_tests = include_tests || audit.files.iter().all(|file| file.is_test);
    let files: Vec<_> = audit
        .files
        .iter()
        .filter(|file| show_tests || !file.is_test)
        .take(top.unwrap_or(10))
        .collect();
    render_text(audit, &files, limit)
}

pub(crate) fn summary_json(summary: Option<SlopSummary>) -> Value {
    summary.map_or(Value::Null, |summary| {
        json!({
            "structural_excess": summary.structural_excess,
            "over_limit_entities": summary.over_limit_entities,
            "duplicated_lines": summary.duplicated_lines,
            "review_sites": summary.review_sites,
            "findings_count": summary.findings_count,
            "partial": summary.partial,
        })
    })
}

pub(crate) fn document(audit: &SlopAudit, files: &[FileAudit], limit: usize) -> Value {
    let files: Vec<_> = files
        .iter()
        .map(|f| {
            json!({
                "path": slashed(&f.path),
                "is_test": f.is_test,
                "language": f.language,
                "status": f.status,
                "sloc": f.sloc,
                "max_cc": f.max_cc,
                "decision_load": f.decision_load,
                "structural_excess": f.structural_excess,
                "duplicated_lines": f.duplicated_lines,
                "review_sites": f.review_sites,
                "findings": f.findings,
            })
        })
        .collect();
    let evidence = &audit.evidence;
    let mut doc = json!({
        "v": 2,
        "schema_version": SCHEMA_VERSION,
        "analyzer_version": ANALYZER_VERSION,
        "rule_version": RULE_VERSION,
        "root": slashed(&audit.root),
        "scope": audit.scope,
        "changed_only": audit.changed_only,
        "partial": evidence.partial(),
        "reasons": evidence.reasons(),
        "summary": summary_json(Some(evidence.summary())),
        "families": families(evidence),
        "files": files,
        "findings": finding_lines(&audit.findings, limit),
    });
    if !audit.external.is_empty() {
        doc["external"] = json!(
            audit
                .external
                .iter()
                .map(|entry| json!({
                    "engine": entry.engine,
                    "status": entry.status.name(),
                    "health_score": entry.health_score,
                    "findings_count": entry.findings_count,
                    "findings": finding_lines(&entry.findings, limit),
                    "detail": entry.detail,
                }))
                .collect::<Vec<_>>()
        );
    }
    doc
}

fn family_summaries(evidence: &EvidenceVector) -> [String; 3] {
    [
        format!(
            "{} excess across {} entities",
            evidence.structural.excess.total(),
            evidence.structural.excess.over_limit_entities
        ),
        format!(
            "{} duplicated lines in {} clone groups",
            evidence.duplication.counts.duplicated_lines, evidence.duplication.clone_groups
        ),
        format!("{} review sites", evidence.review.counts.sites()),
    ]
}

fn families(evidence: &EvidenceVector) -> Value {
    let [structural_summary, duplication_summary, review_summary] = family_summaries(evidence);
    let s = &evidence.structural;
    let d = &evidence.duplication;
    let r = &evidence.review;
    json!([
        {
            "family": "structural",
            "status": s.coverage.status.name(),
            "reasons": s.coverage.reasons,
            "extensive": {
                "cc_excess": s.excess.cc, "nesting_excess": s.excess.nesting,
                "arity_excess": s.excess.arity, "function_sloc_excess": s.excess.function_sloc,
                "file_sloc_excess": s.excess.file_sloc, "over_limit_entities": s.excess.over_limit_entities,
                "decision_load": s.decision_load,
            },
            "context": {
                "functions": s.functions, "files": s.files, "sloc": s.sloc,
                "cc_p50": s.distribution.map(|cc| cc.p50), "cc_p90": s.distribution.map(|cc| cc.p90),
                "cc_max": s.distribution.map(|cc| cc.max), "over_limit_fraction": s.over_limit_fraction(),
                "excess_per_ksloc": s.excess_per_ksloc(),
            },
            "summary": structural_summary,
        },
        {
            "family": "duplication",
            "status": d.coverage.status.name(),
            "reasons": d.coverage.reasons,
            "extensive": {
                "duplicated_lines": d.counts.duplicated_lines, "duplicated_tokens": d.counts.duplicated_tokens,
                "exact_lines": d.counts.exact_lines, "parameterized_lines": d.counts.parameterized_lines,
                "clone_groups": d.clone_groups,
            },
            "context": {
                "eligible_lines": d.eligible_lines, "eligible_tokens": d.eligible_tokens,
                "duplicated_fraction": d.duplicated_fraction(), "clone_search_truncated": d.clone_search_truncated,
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
            },
            "context": { "sloc": r.sloc, "sites_per_ksloc": r.sites_per_ksloc(), "advisory_comments": r.advisory_comments },
            "summary": review_summary,
        },
    ])
}

fn finding_lines(findings: &[hookah_domain::finding::Finding], limit: usize) -> Vec<String> {
    Report::new(findings.to_vec(), limit).map_or_else(Vec::new, |report| report.lines())
}

fn render_text(audit: &SlopAudit, files: &[&FileAudit], limit: usize) -> String {
    let evidence = &audit.evidence;
    let partial = if evidence.partial() { " [partial]" } else { "" };
    let mut output = format!("Slop evidence ({}){partial}\n", audit.scope);
    let [structural, duplication, review] = family_summaries(evidence);
    let s = &evidence.structural;
    let d = &evidence.duplication;
    let r = &evidence.review;
    let rate = |value: Option<f64>| value.map_or_else(|| "N/A".into(), |n| format!("{n:.1}"));
    let _ = writeln!(
        output,
        "  Structural [{}] {structural}, {} excess/kSLOC",
        s.coverage.status.name(),
        rate(s.excess_per_ksloc())
    );
    let _ = writeln!(
        output,
        "  Duplication [{}] {duplication}, {}% of eligible lines",
        d.coverage.status.name(),
        rate(d.duplicated_fraction().map(|n| n * 100.0))
    );
    let _ = writeln!(
        output,
        "  Review [{}] {review}, {} sites/kSLOC",
        r.coverage.status.name(),
        rate(r.sites_per_ksloc())
    );
    for reason in evidence.reasons() {
        let _ = writeln!(output, "  {reason}");
    }
    if !files.is_empty() {
        output.push_str("\nTop files\n");
        for file in files {
            let _ = writeln!(
                output,
                "  {} [{}] {} excess, {} duplicate lines, {} review sites, {} findings",
                slashed(&file.path),
                file.status,
                file.structural_excess,
                file.duplicated_lines,
                file.review_sites,
                file.findings
            );
        }
    }
    let findings = finding_lines(&audit.findings, limit);
    if !findings.is_empty() {
        output.push('\n');
        for finding in findings {
            let _ = writeln!(output, "{finding}");
        }
    }
    render_external_text(&audit.external, limit, &mut output);
    output
}

fn render_external_text(
    external: &[hookah_domain::slop::ExternalSlopReport],
    limit: usize,
    output: &mut String,
) {
    if external.is_empty() {
        return;
    }
    output.push_str("\nExternal analyzers:\n");
    for entry in external {
        let score = entry
            .health_score
            .map_or_else(String::new, |s| format!(", health {s}"));
        let detail = entry
            .detail
            .as_deref()
            .map_or_else(String::new, |d| format!(" ({d})"));
        let _ = writeln!(
            output,
            "  {}: {}{score}, {} findings{detail}",
            entry.engine,
            entry.status.name(),
            entry.findings_count
        );
        if let Some(report) = Report::new(entry.findings.clone(), limit) {
            for line in report.lines() {
                let _ = writeln!(output, "    {line}");
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use hookah_domain::slop::{EvidenceStatus, warning};
    use std::path::Path;

    fn audit() -> SlopAudit {
        let mut evidence = EvidenceVector::default();
        evidence.structural.coverage.status = EvidenceStatus::Incomplete;
        SlopAudit {
            root: "/audit".into(),
            changed_only: true,
            scope: "changed",
            evidence,
            files: (0..12)
                .map(|n| FileAudit {
                    path: format!("src/file{n:02}.rs").into(),
                    language: Some("rust"),
                    status: "complete",
                    decision_load: 0,
                    structural_excess: 0,
                    duplicated_lines: 0,
                    review_sites: 0,
                    sloc: 4,
                    max_cc: Some(1),
                    findings: 0,
                    is_test: n == 1,
                })
                .collect(),
            findings: (1..=3)
                .map(|line| {
                    warning(
                        Path::new("src/file00.rs"),
                        line,
                        "slop/comment-banner",
                        "Decorative banner",
                    )
                })
                .collect(),
            external: Vec::new(),
            diagnostics: Vec::new(),
            gate_failures: Vec::new(),
        }
    }

    #[test]
    fn text_marks_partial_and_changed_reports_and_caps_rows_independently() {
        let audit = audit();
        let rendered = report(&audit, false, None, false, 1);

        assert!(rendered.starts_with("Slop evidence (changed) [partial]\n"));
        assert!(rendered.contains("N/A excess/kSLOC"));
        assert!(!rendered.contains("src/file01.rs"));
        assert!(rendered.contains("src/file10.rs"));
        assert!(!rendered.contains("src/file11.rs"));
        assert!(rendered.ends_with("Decorative banner [slop/comment-banner]\n+2 more\n"));
        assert!(!report(&audit, false, Some(0), false, 0).contains("Top files"));
    }

    #[test]
    fn text_filters_test_rows_before_the_limit_and_falls_back_to_tests() {
        let mut audit = audit();
        audit.files.swap(0, 1);

        let production = report(&audit, false, Some(1), false, 0);
        assert!(production.contains("src/file00.rs"));
        assert!(!production.contains("src/file01.rs"));

        let included = report(&audit, false, Some(1), true, 0);
        assert!(included.contains("src/file01.rs"));
        assert!(!included.contains("src/file00.rs"));

        audit.files.retain(|file| file.is_test);
        let tests_only = report(&audit, false, Some(1), false, 0);
        assert!(tests_only.contains("src/file01.rs"));
    }

    #[test]
    fn json_defaults_to_all_file_rows_and_preserves_missing_exposure() {
        let audit = audit();

        let rendered = report(&audit, true, None, false, 1);
        let doc: serde_json::Value = serde_json::from_str(&rendered).unwrap();

        assert_eq!(
            doc["families"][0]["context"]["excess_per_ksloc"],
            Value::Null
        );
        assert_eq!(doc["files"].as_array().unwrap().len(), 12);
        assert_eq!(doc["files"][1]["is_test"], true);
        assert_eq!(doc["findings"].as_array().unwrap().len(), 2);
        assert_eq!(doc["findings"][1], "+2 more");
        assert!(doc.get("external").is_none());
    }

    #[test]
    fn json_top_caps_file_rows_while_preserving_findings() {
        let audit = audit();

        let default_doc: serde_json::Value =
            serde_json::from_str(&report(&audit, true, None, false, 1)).unwrap();
        let capped: serde_json::Value =
            serde_json::from_str(&report(&audit, true, Some(1), true, 1)).unwrap();

        assert_eq!(
            capped["files"],
            json!([{
                "path": "src/file00.rs", "language": "rust", "status": "complete", "sloc": 4,
                "max_cc": 1, "decision_load": 0, "structural_excess": 0, "duplicated_lines": 0,
                "review_sites": 0, "findings": 0, "is_test": false
            }])
        );
        assert_eq!(capped["findings"], default_doc["findings"]);
    }

    #[test]
    fn external_breakdown_renders_in_json_and_text_when_present() {
        use hookah_domain::finding::{Finding, Location, Severity};
        use hookah_domain::slop::ExternalSlopReport;
        use hookah_domain::toolchain::CheckKind;
        use hookah_domain::verdict::CheckStatus;

        let mut audit = audit();
        audit.external = vec![ExternalSlopReport {
            engine: "pyscn".into(),
            status: CheckStatus::Fail,
            health_score: Some(68),
            findings_count: 1,
            findings: vec![
                Finding::new(
                    CheckKind::Slop,
                    Severity::Error,
                    Location::line("pkg/a.py", 3),
                    "dispatch has high complexity (21)",
                )
                .with_rule("pyscn/complexity"),
            ],
            detail: None,
        }];

        let doc: serde_json::Value =
            serde_json::from_str(&report(&audit, true, None, false, 10)).unwrap();
        let text = report(&audit, false, Some(0), false, 10);

        assert_eq!(doc["v"], 2);
        assert_eq!(doc["external"][0]["engine"], "pyscn");
        assert_eq!(doc["external"][0]["status"], "fail");
        assert_eq!(doc["external"][0]["health_score"], 68);
        assert_eq!(doc["external"][0]["findings_count"], 1);
        assert_eq!(
            doc["external"][0]["findings"][0],
            "pkg/a.py:3: [slop] dispatch has high complexity (21) [pyscn/complexity]"
        );
        assert!(text.contains("External analyzers:\n"));
        assert!(text.contains("pyscn: fail, health 68, 1 findings"));
        assert!(text.contains("[pyscn/complexity]"));
    }
}
