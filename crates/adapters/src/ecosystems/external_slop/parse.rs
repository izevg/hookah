//! Structured JSON and exit-code parser for `pyscn` and `polyscan`.

use hookah_application::error::PortError;
use hookah_application::ports::ProcessOutput;
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::project::Project;
use hookah_domain::toolchain::{CheckKind, Tool};
use serde_json::Value;

use super::sections;
use crate::ecosystems::output::{cap, json_in, strip_ansi};
use crate::ecosystems::rust::parse::tail;

/// Parsed result from one external sloppiness analyzer run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSlopParsed {
    pub findings: Vec<Finding>,
    pub health_score: Option<u8>,
}

/// Parses `output` into normalized [`Finding`]s.
pub fn parse(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    parse_report(project, tool, output).map(|parsed| parsed.findings)
}

/// Extracts the 0-100 health score from a successful or exit-1 JSON report, if present.
pub fn health_score(tool: &Tool, output: &ProcessOutput) -> Option<u8> {
    let _ = tool;
    if output.timed_out || !matches!(output.exit_code, Some(0 | 1)) {
        return None;
    }
    let doc = json_in(&output.stdout)?;
    extract_health_score(&doc)
}

/// Parses `output` into normalized findings and optional health score, enforcing exit-code rules.
pub fn parse_report(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
) -> Result<ExternalSlopParsed, PortError> {
    let engine = tool.name.as_str();
    if output.timed_out {
        return Err(PortError::new(format!("{engine} timed out")));
    }
    let exit_code = match output.exit_code {
        Some(code @ (0 | 1)) => code,
        Some(2) => return Err(analysis_error(engine, output, "analysis error (exit 2)")),
        Some(other) => {
            return Err(analysis_error(
                engine,
                output,
                &format!("failed with exit {other}"),
            ));
        }
        None => return Err(analysis_error(engine, output, "was killed")),
    };
    let Some(doc) = json_in(&output.stdout).filter(Value::is_object) else {
        return Err(analysis_error(
            engine,
            output,
            &format!("returned malformed JSON (exit {exit_code})"),
        ));
    };
    let health_score = extract_health_score(&doc);
    if let Some(reason) = fatal_json_error(&doc) {
        return Err(PortError::new(format!("{engine} analysis error: {reason}")));
    }
    let mut findings = sections::collect_all(&project.root, engine, &doc);
    if exit_code == 1 && findings.is_empty() {
        if let Some(reason) = first_section_error(&doc) {
            return Err(PortError::new(format!("{engine} analysis error: {reason}")));
        }
        findings.push(exit_one_summary(engine, health_score));
    }
    Ok(ExternalSlopParsed {
        findings,
        health_score,
    })
}

fn analysis_error(engine: &str, output: &ProcessOutput, label: &str) -> PortError {
    let text = if output.stderr.trim().is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    PortError::new(format!("{engine} {label}: {}", tail(&strip_ansi(text))))
}

fn extract_health_score(doc: &Value) -> Option<u8> {
    let raw = doc
        .get("summary")
        .and_then(|summary| summary.get("health_score"))
        .or_else(|| doc.get("health_score"))?;
    let score = raw.as_f64()?;
    score
        .is_finite()
        .then(|| score.round().clamp(0.0, 100.0) as u8)
}

fn fatal_json_error(doc: &Value) -> Option<String> {
    let summary = doc.get("summary")?;
    let total = summary.get("total_files").and_then(Value::as_u64)?;
    let analyzed = summary.get("analyzed_files").and_then(Value::as_u64)?;
    let skipped = summary.get("skipped_files").and_then(Value::as_u64)?;
    if total > 0 && analyzed == 0 && skipped > 0 {
        return first_section_error(doc)
            .or_else(|| Some("all target files failed to parse".into()));
    }
    None
}

fn first_section_error(doc: &Value) -> Option<String> {
    for section in ["complexity", "dead_code", "clone", "clones", "system"] {
        let Some(errors) = doc
            .get(section)
            .and_then(|s| s.get("errors"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        if let Some(first) = errors.iter().find_map(Value::as_str) {
            return Some(cap(first, 200));
        }
    }
    None
}

fn exit_one_summary(engine: &str, health_score: Option<u8>) -> Finding {
    let message = match health_score {
        Some(score) => format!("{engine} reported quality issues (health score {score}/100)"),
        None => format!("{engine} reported quality issues"),
    };
    Finding::new(
        CheckKind::Slop,
        Severity::Warning,
        Location::file("."),
        message,
    )
    .with_rule(format!("{engine}/check"))
}
