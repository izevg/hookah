//! Translate compiler, linter and stop-phase reports into project-relative findings.
mod json;
mod tests;
use super::files;
use crate::ecosystems::output::{first_line, relative, strip_ansi};
use hookah_application::{error::PortError, ports::ProcessOutput};
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::toolchain::{CheckKind, Tool};
use std::path::{Path, PathBuf};

fn path(root: &Path, file: &str) -> Option<PathBuf> {
    let rel = relative(root, file.trim());
    files::source(root, &rel).map(Path::to_path_buf)
}

fn position<'a>(root: &Path, text: &'a str) -> Option<(Location, &'a str)> {
    let (prefix, tail) = text.split_once(".swift:")?;
    let file = path(root, &format!("{prefix}.swift"))?;
    let (line, tail) = tail.split_once(':').unwrap_or((tail, ""));
    let line = line.parse().ok()?;
    let (column, message) = tail.split_once(':').unwrap_or((tail, ""));
    if let Ok(col) = column.parse() {
        Some((Location::at(file, line, col), message.trim()))
    } else {
        Some((Location::line(file, line), tail.trim()))
    }
}

fn diagnostic(root: &Path, kind: CheckKind, text: &str) -> Option<Finding> {
    let (loc, detail) = position(root, text.trim())?;
    let (level, message) = detail.split_once(':')?;
    let severity = match level {
        "error" => Severity::Error,
        "warning" => Severity::Warning,
        _ => return None,
    };
    let message = message.trim();
    let mut finding = Finding::new(kind, severity, loc, first_line(message));
    if kind == CheckKind::Lint
        && let Some((rule, _)) = message.strip_prefix('[').and_then(|s| s.split_once(']'))
    {
        finding.rule = Some(rule.into());
    }
    Some(finding)
}

pub(super) fn parse(
    root: &Path,
    tool: &Tool,
    out: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    let console = strip_ansi(&format!("{}\n{}", out.stdout, out.stderr));
    let mut found = match (tool.kind, tool.name.as_str()) {
        (CheckKind::Lint, "swiftlint")
        | (CheckKind::Unused, "periphery")
        | (CheckKind::Mutation, "muter") => json::parse(root, tool, &console),
        (CheckKind::Typecheck, "swift build") | (CheckKind::Lint, "swift format lint") => console
            .lines()
            .filter_map(|l| diagnostic(root, tool.kind, l))
            .collect(),
        (CheckKind::Test, "swift test") => tests::parse(root, tool, &console),
        _ => vec![],
    };
    let mut seen = std::collections::HashSet::new();
    found.retain(|f| seen.insert(f.clone()));
    if found.is_empty() && !out.success() {
        return Err(PortError::new(format!(
            "{} failed: {}",
            tool.name,
            first_line(&console)
        )));
    }
    Ok(found)
}
