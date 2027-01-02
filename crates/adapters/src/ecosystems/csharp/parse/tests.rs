use super::{path, roslyn};
use crate::ecosystems::{
    java::xml,
    output::{cap, first_line},
};
use hookah_domain::{
    finding::{Finding, Location, Severity},
    toolchain::{CheckKind, Tool},
};
use std::path::Path;

fn frame(root: &Path, line: &str) -> Option<Location> {
    let (call, number) = line.trim().rsplit_once(":line ")?;
    let (_, file) = call
        .split_once(") in ")
        .or_else(|| call.split_once(" in "))?;
    Some(Location::line(
        path(root, file),
        number.trim().parse().ok()?,
    ))
}

fn failure(root: &Path, project: &str, name: &str, message: &str, trace: &str) -> Finding {
    let location = trace
        .lines()
        .find_map(|l| frame(root, l))
        .unwrap_or_else(|| Location::file(path(root, project)));
    let detail = first_line(message);
    let message = if detail.is_empty() {
        format!("{name} failed")
    } else {
        format!("{name} failed: {detail}")
    };
    Finding::new(
        CheckKind::Test,
        Severity::Error,
        location,
        cap(&message, 240),
    )
}

fn trx(root: &Path, project: &str, report: &Path) -> Option<Vec<Finding>> {
    let doc = xml::parse(&std::fs::read_to_string(report).ok()?).ok()?;
    Some(
        doc.descendants()
            .into_iter()
            .filter(|n| n.name == "UnitTestResult" && n.attr("outcome") == Some("Failed"))
            .map(|n| {
                let error = n.child("Output").and_then(|o| o.child("ErrorInfo"));
                let detail = |key: &str| error.and_then(|e| e.child_text(key)).unwrap_or_default();
                failure(
                    root,
                    project,
                    n.attr("testName").unwrap_or("test"),
                    detail("Message"),
                    detail("StackTrace"),
                )
            })
            .collect(),
    )
}

fn summary(line: &str) -> bool {
    ["Failed!", "Passed!", "Failed -", "Test run summary:"]
        .iter()
        .any(|header| line.trim_start().starts_with(header))
}

fn failed(line: &str) -> Option<&str> {
    let line = line.trim();
    let name = line
        .strip_prefix("Failed ")
        .or_else(|| line.strip_prefix("failed "))?;
    Some(name.split(['[', '(']).next()?.trim())
}

pub(super) fn parse(root: &Path, tool: &Tool, report: Option<&Path>, text: &str) -> Vec<Finding> {
    let args = tool.command.expand_args(&[]);
    let project = args
        .iter()
        .find(|a| a.ends_with(".csproj"))
        .map_or(".", String::as_str);
    if let Some(found) = report.and_then(|p| trx(root, project, p))
        && !found.is_empty()
    {
        return found;
    }
    let mut findings = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if summary(line) {
            continue;
        }
        let Some(name) = failed(line) else { continue };
        let mut trace = Vec::new();
        while let Some(detail) = lines.next_if(|l| !summary(l) && failed(l).is_none()) {
            if !matches!(detail.trim(), "Error Message:" | "Stack Trace:") {
                trace.push(detail);
            }
        }
        let trace = trace.join("\n");
        findings.push(failure(root, project, name, &trace, &trace));
    }
    if findings.is_empty() {
        return roslyn::console(root, text, CheckKind::Test);
    }
    findings
}
