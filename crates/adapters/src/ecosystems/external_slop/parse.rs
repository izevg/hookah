//! Structured JSON and exit-code parser for `pyscn` and `polyscan`.

use hookah_application::error::PortError;
use hookah_application::ports::ProcessOutput;
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::project::Project;
use hookah_domain::toolchain::{CheckKind, Tool};
use serde_json::Value;

use super::sections;
use crate::ecosystems::output::{cap, strip_ansi};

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
    let doc = parse_top_level_json(&output.stdout)?;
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
    let Some(doc) = parse_top_level_json(&output.stdout) else {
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

fn parse_top_level_json(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return value.is_object().then_some(value);
    }
    let start = first_json_object_offset(text)?;
    let rest = &text[start..];
    let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
    let value = stream.next()?.ok()?;
    if !value.is_object() {
        return None;
    }
    let trailing = rest[stream.byte_offset()..].trim();
    if !trailing.is_empty() && looks_like_json_fragment(trailing) {
        return None;
    }
    Some(value)
}

fn first_json_object_offset(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with('{') {
            return Some(offset + (line.len() - trimmed.len()));
        }
        if looks_like_json_fragment(trimmed) {
            return None;
        }
        offset += line.len();
    }
    None
}

fn looks_like_json_fragment(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with(['{', '}', '[', ']', '"', ',']) || trimmed.contains(['{', '}', '[', ']'])
}

fn analysis_error(engine: &str, output: &ProcessOutput, label: &str) -> PortError {
    if let Some(detail) = compact_diagnostic(output) {
        PortError::new(format!("{engine} {label}: {detail}"))
    } else {
        PortError::new(format!("{engine} {label}"))
    }
}

fn compact_diagnostic(output: &ProcessOutput) -> Option<String> {
    if let Some(line) = short_non_json_line(&output.stderr) {
        return Some(line);
    }
    if let Some(doc) = parse_top_level_json(&output.stdout) {
        let json_msg = doc
            .get("error")
            .or_else(|| doc.get("message"))
            .and_then(Value::as_str)
            .map(|text| cap(text, 160))
            .filter(|text| !text.is_empty())
            .or_else(|| first_section_error(&doc));
        if json_msg.is_some() {
            return json_msg;
        }
        return None;
    }
    short_non_json_line(&output.stdout)
}

fn short_non_json_line(raw: &str) -> Option<String> {
    let cleaned = strip_ansi(raw);
    cleaned
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !looks_like_json_fragment(line))
        .map(|line| cap(line, 160))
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
    for section in [
        "complexity",
        "dead_code",
        "clone",
        "clones",
        "system",
        "deps",
    ] {
        let Some(node) = doc.get(section) else {
            continue;
        };
        let errors = node
            .get("errors")
            .or_else(|| node.get("analysis").and_then(|a| a.get("errors")))
            .and_then(Value::as_array);
        if let Some(first) = errors.and_then(|list| list.iter().find_map(Value::as_str)) {
            return Some(cap(first, 160));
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
