use super::{path, position};
use crate::ecosystems::swift::{commands::report_path, files};
use crate::ecosystems::{
    java::xml,
    output::{cap, first_line},
};
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::toolchain::{CheckKind, Tool};
use std::path::Path;

fn failure(loc: Location, detail: &str) -> Finding {
    Finding::new(CheckKind::Test, Severity::Error, loc, cap(detail, 240))
}

fn console(root: &Path, text: &str) -> Option<Finding> {
    let line = text.trim();
    let recorded = line
        .split_once(" recorded an issue at ")
        .or_else(|| line.split_once("Issue recorded at "));
    let (loc, detail) = position(root, recorded.map_or(line, |(_, s)| s))?;
    if recorded.is_some()
        || detail.starts_with("error:")
        || detail.contains("failed")
        || detail.contains("Issue recorded")
    {
        let detail = detail.strip_prefix("error:").unwrap_or(detail).trim();
        return Some(failure(loc, if detail.is_empty() { line } else { detail }));
    }
    None
}

fn case(root: &Path, test: &xml::Node) -> Option<Finding> {
    let problem = test.child("failure").or_else(|| test.child("error"))?;
    let name = test.attr("name").unwrap_or("test");
    let detail = first_line(
        problem
            .attr("message")
            .filter(|s| !s.is_empty())
            .unwrap_or(&problem.text),
    );
    let embedded = [&detail, &problem.text]
        .into_iter()
        .flat_map(|s| s.lines())
        .find_map(|l| position(root, l).map(|(loc, _)| loc));
    let loc = if let Some(loc) = embedded {
        loc
    } else if let Some(file) = problem.attr("file").or_else(|| test.attr("file")) {
        Location {
            path: path(root, file)?,
            line: problem
                .attr("line")
                .or_else(|| test.attr("line"))
                .and_then(|s| s.parse().ok()),
            column: None,
        }
    } else {
        Location::file(test.attr("classname").unwrap_or("Package.swift"))
    };
    let message = if detail.is_empty() {
        format!("{name} failed")
    } else {
        format!("{name} failed: {detail}")
    };
    Some(failure(loc, &message))
}

fn failures(root: &Path, tool: &Tool, text: &str) -> Vec<Finding> {
    let report = report_path(root, tool)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| xml::parse(&s).ok());
    let failures: Vec<_> = report
        .iter()
        .flat_map(|doc| doc.descendants())
        .filter(|n| n.name == "testcase")
        .filter_map(|n| case(root, n))
        .collect();
    if failures.is_empty() || failures.iter().all(|f| f.location.line.is_none()) {
        let found: Vec<_> = text.lines().filter_map(|l| console(root, l)).collect();
        if !found.is_empty() {
            return found;
        }
    }
    failures
}

pub(super) fn parse(root: &Path, tool: &Tool, text: &str) -> Vec<Finding> {
    let mut found = failures(root, tool, text);
    // Swift Testing often prints only the basename. Never guess between duplicates.
    let candidates =
        std::cell::LazyCell::new(|| files::walk(root, Path::new("")).unwrap_or_default());
    for f in &mut found {
        let path = &mut f.location.path;
        if path.components().count() == 1 && path.extension().is_some_and(|s| s == "swift") {
            let mut matching = candidates.iter().filter(|p| p.ends_with(&*path));
            if let (Some(file), None) = (matching.next(), matching.next()) {
                path.clone_from(file);
            }
        }
    }
    found
}
