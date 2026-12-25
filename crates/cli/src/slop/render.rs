use std::fmt::Write;

use hookah_application::{FileAudit, SlopAudit};
use hookah_domain::path::slashed;
use hookah_domain::verdict::Report;
use serde_json::json;

pub(super) fn report(
    audit: &SlopAudit,
    json: bool,
    top: Option<usize>,
    include_tests: bool,
    limit: usize,
) -> String {
    let findings = Report::new(audit.findings.clone(), limit).map_or_else(Vec::new, |r| r.lines());
    if json {
        let row_count = top.unwrap_or(audit.files.len()).min(audit.files.len());
        render_json(audit, &audit.files[..row_count], findings, limit)
    } else {
        let show_tests = include_tests || audit.files.iter().all(|file| file.is_test);
        let files: Vec<_> = audit
            .files
            .iter()
            .filter(|file| show_tests || !file.is_test)
            .take(top.unwrap_or(10))
            .collect();
        render_text(audit, &files, findings, limit)
    }
}

fn render_json(
    audit: &SlopAudit,
    files: &[FileAudit],
    findings: Vec<String>,
    limit: usize,
) -> String {
    let dimensions: Vec<_> = audit
        .score
        .dimensions
        .iter()
        .map(|d| {
            json!({
                "dimension": d.dimension,
                "points": d.points,
                "normalized": (d.normalized * 10.0).round() / 10.0,
                "degraded": d.degraded,
                "summary": d.summary,
            })
        })
        .collect();
    let files: Vec<_> = files
        .iter()
        .map(|f| {
            json!({
                "path": slashed(&f.path),
                "score": f.score,
                "sloc": f.sloc,
                "max_cc": f.max_cc,
                "findings": f.findings,
                "is_test": f.is_test,
            })
        })
        .collect();
    let mut doc = json!({
        "v": 1,
        "root": slashed(&audit.root),
        "scoring_version": audit.score.scoring_version,
        "direction": "lower-is-better",
        "index": audit.score.index,
        "partial": audit.score.partial,
        "changed_only": audit.changed_only,
        "dimensions": dimensions,
        "files": files,
        "findings": findings,
    });
    if !audit.external.is_empty() {
        let external: Vec<_> = audit
            .external
            .iter()
            .map(|entry| {
                let rendered =
                    Report::new(entry.findings.clone(), limit).map_or_else(Vec::new, |r| r.lines());
                json!({
                    "engine": entry.engine,
                    "status": entry.status.name(),
                    "health_score": entry.health_score,
                    "findings_count": entry.findings_count,
                    "findings": rendered,
                    "detail": entry.detail,
                })
            })
            .collect();
        doc["external"] = json!(external);
    }
    format!("{doc}\n")
}

fn render_text(
    audit: &SlopAudit,
    files: &[&FileAudit],
    findings: Vec<String>,
    limit: usize,
) -> String {
    let partial = if audit.score.partial {
        " [partial]"
    } else {
        ""
    };
    let changed = if audit.changed_only {
        " (changed files)"
    } else {
        ""
    };
    let mut output = format!(
        "Sloppiness index: {}/100 (lower is better){partial}{changed}\n",
        audit.score.index
    );
    for d in &audit.score.dimensions {
        let _ = writeln!(
            output,
            "  {:<18} {:>2} points {:>5.1}%  {}",
            d.dimension, d.points, d.normalized, d.summary
        );
    }
    if !files.is_empty() {
        let paths: Vec<_> = files.iter().map(|f| slashed(&f.path)).collect();
        let width = paths
            .iter()
            .map(|p| p.chars().count())
            .max()
            .unwrap_or(4)
            .max(4);
        let _ = writeln!(
            output,
            "\n{:<width$} {:>5} {:>6} {:>6} {:>8}",
            "Path", "Score", "SLOC", "Max CC", "Findings"
        );
        for (f, path) in files.iter().zip(paths) {
            let _ = writeln!(
                output,
                "{path:<width$} {:>5} {:>6} {:>6} {:>8}",
                f.score, f.sloc, f.max_cc, f.findings
            );
        }
    }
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
            .map_or_else(String::new, |s| format!(", health {s}/100"));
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
    use hookah_domain::slop::{ProjectSlop, score_project, warning};
    use std::path::Path;

    fn audit() -> SlopAudit {
        let mut score = score_project(&ProjectSlop::default(), &Default::default());
        score.partial = true;
        score.dimensions[0].normalized = 26.666;
        SlopAudit {
            root: "/audit".into(),
            changed_only: true,
            score,
            files: (0..12)
                .map(|n| FileAudit {
                    path: format!("src/file{n:02}.rs").into(),
                    score: 0,
                    sloc: 4,
                    max_cc: 1,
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
            previous_index: None,
            gate_failures: Vec::new(),
        }
    }

    #[test]
    fn text_marks_partial_and_changed_reports_and_caps_rows_independently() {
        let audit = audit();
        let rendered = report(&audit, false, None, false, 1);

        assert!(
            rendered.starts_with(
                "Sloppiness index: 0/100 (lower is better) [partial] (changed files)\n"
            )
        );
        assert!(rendered.contains("26.7%"));
        assert!(!rendered.contains("src/file01.rs"));
        assert!(rendered.contains("src/file10.rs"));
        assert!(!rendered.contains("src/file11.rs"));
        assert!(rendered.ends_with("Decorative banner [slop/comment-banner]\n+2 more\n"));
        assert!(!report(&audit, false, Some(0), false, 0).contains("Max CC"));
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
    fn json_defaults_to_all_file_rows_and_rounds_dimension_percentages() {
        let audit = audit();

        let rendered = report(&audit, true, None, false, 1);
        let doc: serde_json::Value = serde_json::from_str(&rendered).unwrap();

        assert_eq!(doc["dimensions"][0]["normalized"], 26.7);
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
                "path": "src/file00.rs", "score": 0, "sloc": 4, "max_cc": 1, "findings": 0, "is_test": false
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

        assert_eq!(doc["v"], 1);
        assert_eq!(doc["external"][0]["engine"], "pyscn");
        assert_eq!(doc["external"][0]["status"], "fail");
        assert_eq!(doc["external"][0]["health_score"], 68);
        assert_eq!(doc["external"][0]["findings_count"], 1);
        assert_eq!(
            doc["external"][0]["findings"][0],
            "pkg/a.py:3: [slop] dispatch has high complexity (21) [pyscn/complexity]"
        );
        assert!(text.contains("External analyzers:\n"));
        assert!(text.contains("pyscn: fail, health 68/100, 1 findings"));
        assert!(text.contains("[pyscn/complexity]"));
    }
}
