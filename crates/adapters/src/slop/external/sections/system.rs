//! Dependency cycle and architecture violation extractors for `pyscn` and `polyscan`.

use std::collections::HashSet;
use std::path::Path;

use hookah_domain::finding::{Finding, Severity};
use hookah_domain::toolchain::CheckKind;
use serde_json::Value;

use super::{line_field, make_location, string_field};
use crate::ecosystems::output::cap;

pub(super) fn collect_cycles(root: &Path, engine: &str, doc: &Value, out: &mut Vec<Finding>) {
    let dep_analysis = doc
        .get("system")
        .and_then(|system| system.get("dependency_analysis"))
        .or_else(|| doc.get("deps").and_then(|deps| deps.get("analysis")))
        .or_else(|| doc.get("dependencies"));
    let Some(dep_analysis) = dep_analysis else {
        return;
    };
    let module_metrics = dep_analysis.get("module_metrics");
    let graph_nodes = doc
        .get("deps")
        .and_then(|deps| deps.get("graph"))
        .and_then(|graph| graph.get("nodes"));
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
        let modules = cycle_modules(cycle);
        let file_path = cycle_file_path(cycle, &modules, module_metrics, graph_nodes);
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

fn cycle_modules(cycle: &Value) -> Vec<&str> {
    if let Some(items) = cycle.as_array() {
        return items.iter().filter_map(Value::as_str).collect();
    }
    ["modules", "nodes", "cycle", "path"]
        .iter()
        .find_map(|key| cycle.get(*key).and_then(Value::as_array))
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn cycle_file_path<'a>(
    cycle: &'a Value,
    modules: &[&'a str],
    module_metrics: Option<&'a Value>,
    graph_nodes: Option<&'a Value>,
) -> &'a str {
    string_field(cycle, &["file_path", "file", "path"])
        .or_else(|| {
            modules
                .first()
                .and_then(|module| resolve_module_path(module, module_metrics, graph_nodes))
        })
        .or_else(|| modules.first().copied())
        .unwrap_or(".")
}

fn resolve_module_path<'a>(
    module: &str,
    module_metrics: Option<&'a Value>,
    graph_nodes: Option<&'a Value>,
) -> Option<&'a str> {
    if let Some(path) = module_metrics
        .and_then(|metrics| metrics.get(module))
        .and_then(|entry| string_field(entry, &["file_path", "file", "path"]))
    {
        return Some(path);
    }
    let nodes = graph_nodes?;
    if let Some(entry) = nodes.get(module) {
        return string_field(entry, &["file_path", "file", "path"]);
    }
    nodes.as_array().and_then(|list| {
        list.iter()
            .find(|node| string_field(node, &["id", "name", "module"]) == Some(module))
            .and_then(|node| string_field(node, &["file_path", "file", "path"]))
    })
}

pub(super) fn collect_architecture(root: &Path, engine: &str, doc: &Value, out: &mut Vec<Finding>) {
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
