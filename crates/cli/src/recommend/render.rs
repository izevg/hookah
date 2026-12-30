//! Text and JSON rendering for `hookah recommend`.

use std::collections::{BTreeMap, BTreeSet};

use hookah_domain::toolchain::{
    CheckKind, DISCLAIMER, RecommendationEntry, StackId, StackRecommendation,
};
use serde_json::json;

/// Renders stack recommendations as readable terminal text.
pub fn text(
    stacks: &[&StackRecommendation],
    detected: &BTreeMap<StackId, BTreeSet<CheckKind>>,
) -> String {
    let mut out = String::new();
    out.push_str("Recommended quality and testing harnesses for hookah\n");
    out.push_str(DISCLAIMER);
    out.push_str("\n\n");
    out.push_str("Required baseline checks: lint, test (mutation testing is optional).\n");
    for stack in stacks {
        out.push('\n');
        render_stack(&mut out, stack, detected.get(&stack.id));
    }
    out.push_str("\nRun `hookah recommend --all` to view every ecosystem, or `--ecosystem <name>` for one.\n");
    out
}

fn render_stack(
    out: &mut String,
    stack: &StackRecommendation,
    present: Option<&BTreeSet<CheckKind>>,
) {
    out.push_str(&format!("{} ({})\n", stack.id.label(), stack.id.name()));
    out.push_str(&format!("  {}\n", stack.summary));
    for entry in stack.entries {
        render_entry(out, entry, present);
    }
}

fn render_entry(
    out: &mut String,
    entry: &RecommendationEntry,
    present: Option<&BTreeSet<CheckKind>>,
) {
    let tag = status_tag(entry, present);
    let alt = if entry.alternatives == "none" {
        String::new()
    } else {
        format!(" (alt: {})", entry.alternatives)
    };
    out.push_str(&format!(
        "  {:<13} {:<16} {}{}\n",
        entry.kind.name(),
        tag,
        entry.recommended,
        alt
    ));
    out.push_str(&format!("    {}\n", entry.setup_hint));
}

fn status_tag(entry: &RecommendationEntry, present: Option<&BTreeSet<CheckKind>>) -> &'static str {
    match present {
        Some(kinds) if kinds.contains(&entry.kind) => "[configured]",
        Some(_) if entry.required => "[missing: req]",
        Some(_) => "[optional]",
        None if entry.required => "[required]",
        None => "[optional]",
    }
}

/// Renders stack recommendations as one versioned JSON document.
pub fn json(
    stacks: &[&StackRecommendation],
    detected: &BTreeMap<StackId, BTreeSet<CheckKind>>,
) -> String {
    let detected_names: Vec<&str> = detected.keys().map(|id| id.name()).collect();
    let rendered_stacks: Vec<serde_json::Value> = stacks
        .iter()
        .map(|stack| {
            let present = detected.get(&stack.id);
            let entries: Vec<serde_json::Value> = stack
                .entries
                .iter()
                .map(|entry| {
                    let configured = present.map(|kinds| kinds.contains(&entry.kind));
                    json!({
                        "kind": entry.kind.name(),
                        "required": entry.required,
                        "configured": configured,
                        "recommended": entry.recommended,
                        "alternatives": entry.alternatives,
                        "setup_hint": entry.setup_hint,
                    })
                })
                .collect();
            json!({
                "id": stack.id.name(),
                "label": stack.id.label(),
                "summary": stack.summary,
                "entries": entries,
            })
        })
        .collect();

    let payload = json!({
        "schema_version": 1,
        "disclaimer": DISCLAIMER,
        "required_checks": ["lint", "test"],
        "detected_ecosystems": detected_names,
        "stacks": rendered_stacks,
    });
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_owned()) + "\n"
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use hookah_domain::toolchain::recommendation_for;

    use super::*;

    #[test]
    fn text_includes_disclaimer_required_markers_and_configured_state() {
        let stack = recommendation_for(StackId::Python);
        let mut detected = BTreeMap::new();
        detected.insert(StackId::Python, BTreeSet::from([CheckKind::Lint]));

        let rendered = text(&[stack], &detected);
        assert!(rendered.contains(DISCLAIMER));
        assert!(rendered.contains("Unref (alt: Vulture)"));
        assert!(!rendered.contains("(alt: none)"));
        assert!(rendered.contains("[configured]"));
        assert!(rendered.contains("[missing: req]"));
        assert!(rendered.contains("[optional]"));
        assert!(!rendered.contains('\u{2014}'), "no em dashes");

        let generic = text(&[stack], &BTreeMap::new());
        assert!(generic.contains("[required]"));
        assert!(generic.contains("[optional]"));
        assert!(!generic.contains("[missing: req]"));
    }

    #[test]
    fn json_is_valid_and_reports_required_and_configured_fields() {
        let stack = recommendation_for(StackId::Node);
        let mut detected = BTreeMap::new();
        detected.insert(
            StackId::Node,
            BTreeSet::from([CheckKind::Lint, CheckKind::Test]),
        );

        let raw = json(&[stack], &detected);
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["schema_version"], 1);
        assert_eq!(parsed["disclaimer"], DISCLAIMER);
        assert_eq!(parsed["detected_ecosystems"], json!(["node"]));
        let entries = parsed["stacks"][0]["entries"].as_array().unwrap();
        let lint = entries.iter().find(|e| e["kind"] == "lint").unwrap();
        let mutation = entries.iter().find(|e| e["kind"] == "mutation").unwrap();
        assert_eq!(lint["required"], true);
        assert_eq!(lint["configured"], true);
        assert_eq!(mutation["required"], false);
        assert_eq!(mutation["configured"], false);
    }
}
