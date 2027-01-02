use super::path;
use crate::ecosystems::{
    csharp::{graph::json, select::generated},
    output::first_line,
};
use hookah_domain::{
    finding::{Finding, Location, Severity},
    toolchain::CheckKind,
};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

fn decode(uri: &str) -> String {
    let uri = uri.strip_prefix("file://").unwrap_or(uri);
    let mut chunks = uri.as_bytes().split(|b| *b == b'%');
    let mut bytes = chunks.next().unwrap_or_default().to_vec();
    for chunk in chunks {
        if let Some(digits) = chunk
            .get(..2)
            .filter(|d| d.iter().all(u8::is_ascii_hexdigit))
            && let Ok(hex) = std::str::from_utf8(digits)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            bytes.push(byte);
            bytes.extend_from_slice(&chunk[2..]);
        } else {
            bytes.push(b'%');
            bytes.extend_from_slice(chunk);
        }
    }
    let decoded = String::from_utf8_lossy(&bytes);
    match bytes.as_slice() {
        [b'/', b'a'..=b'z' | b'A'..=b'Z', b':', ..] => decoded[1..].into(),
        _ => decoded.into_owned(),
    }
}

fn severity(level: &str) -> Option<Severity> {
    match level {
        "warning" => Some(Severity::Warning),
        "error" => Some(Severity::Error),
        _ => None,
    }
}

fn result(root: &Path, item: &Value) -> Option<Finding> {
    let location = &item["locations"][0]["physicalLocation"];
    let file = path(root, &decode(location["artifactLocation"]["uri"].as_str()?));
    if generated(&file)
        || item["suppressions"]
            .as_array()
            .is_some_and(|s| !s.is_empty())
    {
        return None;
    }
    let region = &location["region"];
    let number = |key: &str| region[key].as_u64().and_then(|n| u32::try_from(n).ok());
    let location = Location {
        path: file,
        line: number("startLine"),
        column: number("startColumn"),
    };
    let level = severity(item["level"].as_str().unwrap_or("warning"))?;
    Some(
        Finding::new(
            CheckKind::Lint,
            level,
            location,
            first_line(item["message"]["text"].as_str()?),
        )
        .with_rule(item["ruleId"].as_str()?),
    )
}

fn line(root: &Path, text: &str, kind: CheckKind) -> Option<Finding> {
    let (source, diagnostic) = text.trim().split_once("): ")?;
    let (file, position) = source.rsplit_once('(')?;
    let file = path(root, file);
    if generated(&file) {
        return None;
    }
    let mut coords = position.split(',');
    let line = coords.next()?.parse().ok()?;
    let column = coords.next()?.parse().ok()?;
    let (level, detail) = diagnostic.split_once(' ')?;
    let (code, message) = detail.split_once(": ")?;
    let message = message
        .rsplit_once(" [")
        .filter(|(_, project)| project.ends_with(".csproj]"))
        .map_or(message, |(text, _)| text);
    Some(
        Finding::new(
            kind,
            severity(level)?,
            Location::at(file, line, column),
            first_line(message),
        )
        .with_rule(code),
    )
}

pub(super) fn console(root: &Path, text: &str, kind: CheckKind) -> Vec<Finding> {
    let mut seen = HashSet::new();
    text.lines()
        .filter_map(|l| line(root, l, kind))
        .filter(|f| seen.insert(f.clone()))
        .collect()
}

pub(super) fn parse(root: &Path, report: Option<&Path>, text: &str) -> Vec<Finding> {
    if let Some(doc) = report.and_then(json)
        && let Some(runs) = doc["runs"].as_array()
    {
        let results: Vec<_> = runs
            .iter()
            .filter_map(|r| r["results"].as_array())
            .flatten()
            .filter_map(|item| result(root, item))
            .collect();
        if !results.is_empty() {
            return results;
        }
    }
    console(root, text, CheckKind::Lint)
}
