use super::{path, position};
use crate::ecosystems::output::{cap, json_in};
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::toolchain::{CheckKind, Tool};
use serde_json::Value;
use std::path::Path;

fn number(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok()
}

fn lint(root: &Path, row: &Value) -> Option<Finding> {
    let loc = Location {
        path: path(root, row["file"].as_str()?)?,
        line: number(&row["line"]),
        column: number(&row["character"]),
    };
    let severity = if row["severity"].as_str()?.eq_ignore_ascii_case("error") {
        Severity::Error
    } else {
        Severity::Warning
    };
    let rule = row["rule_id"].as_str()?;
    let reason = row["reason"].as_str()?;
    Some(
        Finding::new(
            CheckKind::Lint,
            severity,
            loc,
            cap(&format!("[{rule}] {reason}"), 240),
        )
        .with_rule(rule),
    )
}

fn unused(root: &Path, row: &Value) -> Option<Finding> {
    let (loc, _) = position(root, row["location"].as_str()?)?;
    let name = row["name"].as_str()?;
    let hints = row["hints"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    Some(Finding::new(
        CheckKind::Unused,
        Severity::Warning,
        loc,
        cap(&format!("{name}: {hints}"), 240),
    ))
}

fn survivor(root: &Path, tool: &Tool, filename: &str, row: &Value) -> Option<Finding> {
    // Muter 17 stores the outcome of the tests run against each mutation.
    let survived = row["status"].as_str().map_or_else(
        || row["testSuiteOutcome"] == "passed",
        |status| status == "survived",
    );
    if !survived {
        return None;
    }
    let point = &row["mutationPoint"];
    let position = &point["position"];
    let file = path(root, filename)?;
    let args = tool.command.expand_args(&[]);
    let mut matches = args.iter().filter(|arg| Path::new(arg).ends_with(&file));
    let file = match (matches.next(), matches.next()) {
        (Some(only), None) => path(root, only)?,
        (None, None) => file,
        _ => return None,
    };
    let loc = Location {
        path: file,
        line: Some(number(&position["line"]).or_else(|| number(&row["line"]))?),
        column: number(&position["column"]),
    };
    let change = point["mutationOperatorId"]
        .as_str()
        .or_else(|| row["operator"].as_str())
        .unwrap_or("mutation");
    Some(Finding::new(
        CheckKind::Mutation,
        Severity::Error,
        loc,
        cap(&format!("mutant survived: {change}"), 240),
    ))
}

fn rows(json: &Value) -> impl Iterator<Item = &Value> {
    json.as_array().into_iter().flatten()
}

fn mutation(root: &Path, tool: &Tool, value: &Value) -> Vec<Finding> {
    let reports = rows(&value["fileReports"])
        .filter_map(|file| Some((file["fileName"].as_str()?, &file["appliedOperators"])));
    let mut findings: Vec<_> = reports
        .flat_map(|(name, operators)| {
            rows(operators).filter_map(move |row| survivor(root, tool, name, row))
        })
        .collect();
    findings.extend(
        rows(value)
            .chain(rows(&value["mutants"]))
            .filter_map(|row| survivor(root, tool, row["file"].as_str()?, row)),
    );
    findings
}

pub(super) fn parse(root: &Path, tool: &Tool, text: &str) -> Vec<Finding> {
    let Some(json) = json_in(text) else {
        return vec![];
    };
    match tool.kind {
        CheckKind::Mutation => mutation(root, tool, &json),
        CheckKind::Lint => rows(&json).filter_map(|row| lint(root, row)).collect(),
        _ => rows(&json).filter_map(|row| unused(root, row)).collect(),
    }
}
