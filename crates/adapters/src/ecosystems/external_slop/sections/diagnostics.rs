//! Fatal diagnostic and parse-error extraction for `pyscn` and `polyscan` JSON reports.

use std::path::Path;

use hookah_domain::finding::Location;
use serde_json::Value;

use super::{array_at, string_field};
use crate::ecosystems::output::{cap, relative, strip_ansi};

const MAX_DIAGNOSTIC_LEN: usize = 160;

/// Returns a compact summary when a JSON report records fatal parse or analysis diagnostics.
pub(crate) fn fatal_diagnostic(root: &Path, doc: &Value) -> Option<String> {
    if let Some(summary) = collect_diagnostics(root, array_at(doc, "diagnostics")) {
        return Some(summary);
    }
    if let Some(summary) = collect_top_level_errors(root, array_at(doc, "errors")) {
        return Some(summary);
    }
    summary_skip_error(doc)
}

/// Returns the first section-level error string in a report, if any.
pub(crate) fn first_section_error(doc: &Value) -> Option<String> {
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
            let cleaned = clean_text(first);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

fn collect_diagnostics(root: &Path, entries: &[Value]) -> Option<String> {
    let messages: Vec<String> = entries
        .iter()
        .filter(|entry| is_fatal_diagnostic(entry))
        .filter_map(|entry| format_entry(root, entry))
        .collect();
    summarize(messages)
}

fn collect_top_level_errors(root: &Path, entries: &[Value]) -> Option<String> {
    let messages: Vec<String> = entries
        .iter()
        .filter_map(|entry| match entry {
            Value::String(text) => {
                let cleaned = clean_text(text);
                (!cleaned.is_empty()).then_some(cleaned)
            }
            Value::Object(_) if !is_non_fatal_severity(entry) => format_entry(root, entry),
            _ => None,
        })
        .collect();
    summarize(messages)
}

fn summary_skip_error(doc: &Value) -> Option<String> {
    let summary = doc.get("summary")?;
    let skipped = summary.get("skipped_files").and_then(Value::as_u64)?;
    if skipped == 0 {
        return None;
    }
    if let Some(err) = first_section_error(doc) {
        return Some(err);
    }
    let total = summary.get("total_files").and_then(Value::as_u64)?;
    let analyzed = summary.get("analyzed_files").and_then(Value::as_u64)?;
    (total > 0 && analyzed == 0).then(|| "all target files failed to parse".into())
}

fn is_fatal_diagnostic(entry: &Value) -> bool {
    if let Some(code) = string_field(entry, &["code", "kind", "type"]) {
        let lower = code.to_ascii_lowercase();
        if lower == "fatal" || lower.ends_with("_error") {
            return true;
        }
    }
    string_field(entry, &["severity", "level"]).is_some_and(|level| {
        matches!(
            level.to_ascii_lowercase().as_str(),
            "error" | "fatal" | "critical"
        )
    })
}

fn is_non_fatal_severity(entry: &Value) -> bool {
    string_field(entry, &["severity", "level"]).is_some_and(|level| {
        matches!(
            level.to_ascii_lowercase().as_str(),
            "info" | "warning" | "warn" | "hint"
        )
    })
}

fn format_entry(root: &Path, entry: &Value) -> Option<String> {
    let file = string_field(entry, &["file_path", "file", "path"])
        .map(|path| Location::file(relative(root, path)).to_string());
    let code = string_field(entry, &["code"]);
    let message = string_field(entry, &["message", "error", "reason", "detail"]);
    let detail = match (code, message) {
        (Some(code), Some(msg)) => format!("{code}: {msg}"),
        (None, Some(msg)) => msg.to_owned(),
        (Some(code), None) => code.to_owned(),
        (None, None) => return None,
    };
    let combined = match file {
        Some(path) => format!("{path}: {detail}"),
        None => detail,
    };
    let cleaned = clean_text(&combined);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn summarize(mut messages: Vec<String>) -> Option<String> {
    if messages.is_empty() {
        return None;
    }
    let extra = messages.len() - 1;
    let first = messages.swap_remove(0);
    if extra == 0 {
        Some(first)
    } else {
        Some(cap(&format!("{first} (+{extra} more)"), MAX_DIAGNOSTIC_LEN))
    }
}

fn clean_text(raw: &str) -> String {
    let single_line: String = strip_ansi(raw)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    cap(&single_line, MAX_DIAGNOSTIC_LEN)
}
