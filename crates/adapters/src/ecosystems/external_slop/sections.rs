//! Section-level finding extractors for `pyscn` and `polyscan` JSON reports.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::toolchain::CheckKind;
use serde_json::Value;

use crate::ecosystems::output::{cap, relative};

pub(super) fn collect_all(root: &Path, engine: &str, doc: &Value) -> Vec<Finding> {
    let mut findings = Vec::new();
    collect_complexity(root, engine, doc, &mut findings);
    collect_dead_code(root, engine, doc, &mut findings);
    collect_clones(root, engine, doc, &mut findings);
    collect_cycles(root, engine, doc, &mut findings);
    collect_architecture(root, engine, doc, &mut findings);
    findings
}

fn collect_complexity(root: &Path, engine: &str, doc: &Value, out: &mut Vec<Finding>) {
    let Some(functions) = doc
        .get("complexity")
        .and_then(|section| section.get("functions"))
        .and_then(Value::as_array)
    else {
        return;
    };
    let rule = format!("{engine}/complexity");
    for item in functions {
        let Some(severity) = risk_severity(item.get("risk_level").and_then(Value::as_str)) else {
            continue;
        };
        let Some(file_path) = string_field(item, &["file_path", "file", "path"]) else {
            continue;
        };
        let name = string_field(item, &["name", "function_name"]).unwrap_or("function");
        let cc = item
            .get("metrics")
            .and_then(|m| m.get("complexity"))
            .or_else(|| item.get("complexity"))
            .and_then(Value::as_u64);
        let level = if severity == Severity::Error {
            "high"
        } else {
            "medium"
        };
        let message = match cc {
            Some(value) => format!("{name} has {level} complexity ({value})"),
            None => format!("{name} has {level} complexity"),
        };
        let location = make_location(root, file_path, line_field(item, &["start_line", "line"]));
        out.push(
            Finding::new(CheckKind::Slop, severity, location, message).with_rule(rule.clone()),
        );
    }
}

fn collect_dead_code(root: &Path, engine: &str, doc: &Value, out: &mut Vec<Finding>) {
    let Some(section) = doc.get("dead_code") else {
        return;
    };
    let rule = format!("{engine}/dead-code");
    for file in array_at(section, "files") {
        let fallback_path = string_field(file, &["file_path", "file", "path"]);
        for function in array_at(file, "functions") {
            for finding in array_at(function, "findings") {
                push_dead_code_finding(root, &rule, fallback_path, finding, out);
            }
        }
        for finding in array_at(file, "findings") {
            push_dead_code_finding(root, &rule, fallback_path, finding, out);
        }
    }
    for key in ["findings", "issues"] {
        for finding in array_at(section, key) {
            push_dead_code_finding(root, &rule, None, finding, out);
        }
    }
}

fn push_dead_code_finding(
    root: &Path,
    rule: &str,
    fallback_path: Option<&str>,
    item: &Value,
    out: &mut Vec<Finding>,
) {
    let Some(severity) = issue_severity(item.get("severity").and_then(Value::as_str)) else {
        return;
    };
    let loc = item.get("location");
    let file_path = loc
        .and_then(|l| string_field(l, &["file_path", "file", "path"]))
        .or_else(|| string_field(item, &["file_path", "file", "path"]))
        .or(fallback_path);
    let Some(file_path) = file_path else {
        return;
    };
    let line = loc
        .and_then(|l| line_field(l, &["start_line", "line"]))
        .or_else(|| line_field(item, &["start_line", "line"]));
    let reason = string_field(item, &["reason", "description", "message"]).unwrap_or("dead code");
    let message = match string_field(item, &["function_name", "name"]) {
        Some(name) => format!("dead code in {name}: {}", cap(reason, 160)),
        None => format!("dead code: {}", cap(reason, 160)),
    };
    out.push(
        Finding::new(
            CheckKind::Slop,
            severity,
            make_location(root, file_path, line),
            message,
        )
        .with_rule(rule),
    );
}

fn collect_clones(root: &Path, engine: &str, doc: &Value, out: &mut Vec<Finding>) {
    let Some(section) = doc.get("clone").or_else(|| doc.get("clones")) else {
        return;
    };
    let rule = format!("{engine}/clone");
    let groups = section
        .get("clone_groups")
        .or_else(|| section.get("groups"))
        .and_then(Value::as_array);
    if let Some(groups) = groups
        && !groups.is_empty()
    {
        for group in groups {
            emit_clone_group(root, &rule, group, out);
        }
        return;
    }
    let pairs = section
        .get("clone_pairs")
        .or_else(|| section.get("pairs"))
        .and_then(Value::as_array);
    if let Some(pairs) = pairs {
        for pair in pairs {
            emit_clone_pair(root, &rule, pair, out);
        }
    }
}

struct CloneSite<'a> {
    path: &'a Path,
    line: Option<u32>,
}

fn emit_clone_group(root: &Path, rule: &str, group: &Value, out: &mut Vec<Finding>) {
    let members: Vec<(PathBuf, Option<u32>)> = array_at(group, "clones")
        .iter()
        .filter_map(|clone| clone_location(root, clone))
        .collect();
    if members.len() < 2 {
        return;
    }
    let similarity = similarity_label(group.get("similarity").and_then(Value::as_f64));
    for (index, (path, line)) in members.iter().enumerate() {
        let (peer_path, peer_line) = &members[usize::from(index == 0)];
        push_clone(
            rule,
            &similarity,
            CloneSite { path, line: *line },
            CloneSite {
                path: peer_path,
                line: *peer_line,
            },
            out,
        );
    }
}

fn emit_clone_pair(root: &Path, rule: &str, pair: &Value, out: &mut Vec<Finding>) {
    let Some((first_path, first_line)) = pair.get("clone1").and_then(|c| clone_location(root, c))
    else {
        return;
    };
    let Some((second_path, second_line)) = pair.get("clone2").and_then(|c| clone_location(root, c))
    else {
        return;
    };
    let similarity = similarity_label(pair.get("similarity").and_then(Value::as_f64));
    let first = CloneSite {
        path: &first_path,
        line: first_line,
    };
    let second = CloneSite {
        path: &second_path,
        line: second_line,
    };
    push_clone(rule, &similarity, first, second, out);
    push_clone(
        rule,
        &similarity,
        CloneSite {
            path: &second_path,
            line: second_line,
        },
        CloneSite {
            path: &first_path,
            line: first_line,
        },
        out,
    );
}

fn push_clone(
    rule: &str,
    similarity: &str,
    site: CloneSite<'_>,
    peer: CloneSite<'_>,
    out: &mut Vec<Finding>,
) {
    let peer_text = format_peer(peer.path, peer.line);
    let message = format!("code clone ({similarity}similar to {peer_text})");
    let location = match site.line {
        Some(line) => Location::line(site.path.to_path_buf(), line),
        None => Location::file(site.path.to_path_buf()),
    };
    out.push(Finding::new(CheckKind::Slop, Severity::Warning, location, message).with_rule(rule));
}

fn clone_location(root: &Path, clone: &Value) -> Option<(PathBuf, Option<u32>)> {
    let loc = clone.get("location").unwrap_or(clone);
    let file_path = string_field(loc, &["file_path", "file", "path"])?;
    let line = line_field(loc, &["start_line", "line"]);
    Some((relative(root, file_path), line))
}

fn collect_cycles(root: &Path, engine: &str, doc: &Value, out: &mut Vec<Finding>) {
    let dep_analysis = doc
        .get("system")
        .and_then(|system| system.get("dependency_analysis"))
        .or_else(|| doc.get("dependencies"));
    let Some(dep_analysis) = dep_analysis else {
        return;
    };
    let module_metrics = dep_analysis.get("module_metrics");
    let cycles = dep_analysis
        .get("circular_dependencies")
        .and_then(|node| {
            node.as_array()
                .or_else(|| node.get("circular_dependencies").and_then(Value::as_array))
                .or_else(|| node.get("cycles").and_then(Value::as_array))
        })
        .or_else(|| dep_analysis.get("cycles").and_then(Value::as_array));
    let Some(cycles) = cycles else {
        return;
    };
    let rule = format!("{engine}/circular-dependency");
    for cycle in cycles {
        let modules: Vec<&str> = array_at(cycle, "modules")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let file_path = cycle_file_path(cycle, &modules, module_metrics);
        let description = string_field(cycle, &["description", "message"])
            .map(|text| cap(text, 180))
            .unwrap_or_else(|| format!("circular dependency: {}", modules.join(" -> ")));
        let location = make_location(root, file_path, line_field(cycle, &["line", "start_line"]));
        out.push(
            Finding::new(CheckKind::Slop, Severity::Error, location, description)
                .with_rule(rule.clone()),
        );
    }
}

fn cycle_file_path<'a>(
    cycle: &'a Value,
    modules: &[&'a str],
    module_metrics: Option<&'a Value>,
) -> &'a str {
    string_field(cycle, &["file_path", "file", "path"])
        .or_else(|| {
            modules.first().and_then(|module| {
                module_metrics
                    .and_then(|metrics| metrics.get(*module))
                    .and_then(|entry| string_field(entry, &["file_path", "file", "path"]))
            })
        })
        .or_else(|| modules.first().copied())
        .unwrap_or(".")
}

fn collect_architecture(root: &Path, engine: &str, doc: &Value, out: &mut Vec<Finding>) {
    let arch = doc
        .get("system")
        .and_then(|system| system.get("architecture_analysis"))
        .or_else(|| doc.get("architecture"));
    let Some(arch) = arch else {
        return;
    };
    let rule = format!("{engine}/architecture");
    let mut seen = HashSet::new();
    let lists = [
        arch.get("layer_analysis")
            .and_then(|l| l.get("layer_violations"))
            .and_then(Value::as_array),
        arch.get("layer_violations").and_then(Value::as_array),
        arch.get("violations").and_then(Value::as_array),
    ];
    for violation in lists.into_iter().flatten().flatten() {
        let file_path = string_field(
            violation,
            &["file_path", "from_file", "file", "from", "module"],
        )
        .unwrap_or(".");
        let line = line_field(violation, &["line", "start_line"]);
        let message = architecture_message(violation);
        let severity = architecture_severity(violation);
        let location = make_location(root, file_path, line);
        if seen.insert((location.path.clone(), location.line, message.clone())) {
            out.push(
                Finding::new(CheckKind::Slop, severity, location, message).with_rule(rule.clone()),
            );
        }
    }
}

fn architecture_severity(violation: &Value) -> Severity {
    match violation
        .get("severity")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("warning" | "medium" | "low") => Severity::Warning,
        _ => Severity::Error,
    }
}

fn architecture_message(violation: &Value) -> String {
    if let Some(text) = string_field(violation, &["description", "message"]) {
        return cap(text, 180);
    }
    match (
        string_field(violation, &["from", "from_layer", "source"]),
        string_field(violation, &["to", "to_layer", "target"]),
    ) {
        (Some(from), Some(to)) => format!("architecture violation: {from} -> {to}"),
        _ => "architecture violation".into(),
    }
}

fn risk_severity(level: Option<&str>) -> Option<Severity> {
    match level?.to_ascii_lowercase().as_str() {
        "high" | "critical" | "error" => Some(Severity::Error),
        "medium" | "warning" => Some(Severity::Warning),
        _ => None,
    }
}

fn issue_severity(level: Option<&str>) -> Option<Severity> {
    match level.unwrap_or("warning").to_ascii_lowercase().as_str() {
        "critical" | "error" | "high" => Some(Severity::Error),
        "warning" | "medium" => Some(Severity::Warning),
        _ => None,
    }
}

fn similarity_label(similarity: Option<f64>) -> String {
    match similarity.filter(|value| value.is_finite()) {
        Some(value) if value <= 1.0 => format!("{}% ", (value * 100.0).round() as u32),
        Some(value) => format!("{}% ", value.round() as u32),
        None => String::new(),
    }
}

fn format_peer(path: &Path, line: Option<u32>) -> String {
    match line {
        Some(line) => Location::line(path, line).to_string(),
        None => Location::file(path).to_string(),
    }
}

fn make_location(root: &Path, file_path: &str, line: Option<u32>) -> Location {
    let rel = relative(root, file_path);
    match line {
        Some(line) => Location::line(rel, line),
        None => Location::file(rel),
    }
}

fn string_field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn line_field(value: &Value, keys: &[&str]) -> Option<u32> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_u64))
        .and_then(|line| u32::try_from(line).ok())
        .filter(|line| *line > 0)
}

fn array_at<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}
