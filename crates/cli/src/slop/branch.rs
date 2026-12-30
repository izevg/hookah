use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use hookah_application::SlopAudit;
use hookah_application::usecases::slop::branch::BranchAudit;
use hookah_domain::path::slashed;
use hookah_domain::slop::{ANALYZER_VERSION, RULE_VERSION, SCHEMA_VERSION};
use serde_json::{Value, json};

use super::render;
use crate::{args::SlopArgs, print_out, wiring};

pub(crate) const BASE_REF_ERROR: &str = "Enter a nonempty base ref that does not start with '-'";

pub(crate) fn valid_base(base: &str) -> bool {
    !base.trim().is_empty() && !base.starts_with('-')
}

pub(super) fn run(root: &Path, base: &str, args: &SlopArgs, limit: usize) -> i32 {
    if !valid_base(base) {
        let _ = writeln!(
            std::io::stderr(),
            "hookah slop: --base requires a nonempty ref that does not start with '-'"
        );
        return 2;
    }
    let adapters = wiring::build();
    let audit = match adapters
        .branch_audit()
        .run(root, base, args.include_uncommitted)
    {
        Ok(audit) => audit,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "hookah slop: {error}");
            return 1;
        }
    };
    for diagnostic in &audit.diagnostics {
        let _ = writeln!(std::io::stderr(), "{diagnostic}");
    }
    if args.json {
        print_out(&format!("{}\n", document(&audit, args.top, limit)));
    } else {
        let count = &audit.touched_files;
        let target = if audit.include_uncommitted {
            "Working tree"
        } else {
            "HEAD"
        };
        print_out(&format!(
            "Branch against {} (merge base {})\n{} before, {} after, {} shared; {} added, {} modified, {} renamed, {} deleted\n\nMerge base\n{}\n{target}\n{}",
            audit.resolved_base,
            audit.merge_base,
            count.before,
            count.after,
            count.shared,
            count.added,
            count.modified,
            count.renamed,
            count.deleted,
            render::report(&audit.before, false, args.top, args.include_tests, limit),
            render::report(&audit.after, false, args.top, args.include_tests, limit),
        ));
    }
    0
}

pub(crate) fn document(audit: &BranchAudit, top: Option<usize>, limit: usize) -> Value {
    let changed_lines: BTreeMap<_, Vec<_>> = audit
        .changed_lines
        .iter()
        .map(|(path, ranges)| {
            let pairs = ranges
                .iter()
                .map(|range| [range.start(), range.end()])
                .collect();
            (slashed(path), pairs)
        })
        .collect();
    let count = &audit.touched_files;
    json!({
        "v": 2,
        "schema_version": SCHEMA_VERSION,
        "analyzer_version": ANALYZER_VERSION,
        "rule_version": RULE_VERSION,
        "scope": "branch",
        "root": slashed(&audit.after.root),
        "partial": audit.before.evidence.partial() || audit.after.evidence.partial(),
        "branch": {
            "requested_base": audit.requested_base,
            "resolved_base": audit.resolved_base,
            "merge_base": audit.merge_base,
            "target": if audit.include_uncommitted { "working_tree" } else { "head" },
            "include_uncommitted": audit.include_uncommitted,
            "before": side(&audit.before, top, limit),
            "after": side(&audit.after, top, limit),
            "changed_lines": changed_lines,
            "touched_files": {
                "before": count.before, "after": count.after, "shared": count.shared,
                "added": count.added, "modified": count.modified, "renamed": count.renamed,
                "deleted": count.deleted,
            },
        },
    })
}

fn side(audit: &SlopAudit, top: Option<usize>, limit: usize) -> Value {
    let rows = top.unwrap_or(audit.files.len()).min(audit.files.len());
    let mut doc = render::document(audit, &audit.files[..rows], limit);
    doc["files_count"] = json!(audit.files.len());
    doc["top_files"] = doc["files"].clone();
    doc
}
