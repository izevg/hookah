use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hookah_domain::path::slashed;
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::session::LineRange;
use hookah_domain::slop::{SlopConfig, SlopMode};

use super::{Measurement, SlopAudit, SlopSelection};
use crate::PortError;
use crate::ports::SlopAnalyzer;
use crate::ports::slop::branch::{BranchSource, SnapshotAnalyzer, SourceSnapshot, TouchedFiles};

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;

pub struct BranchAudit {
    pub requested_base: String,
    pub resolved_base: String,
    pub merge_base: String,
    pub include_uncommitted: bool,
    pub before: SlopAudit,
    pub after: SlopAudit,
    pub changed_lines: BTreeMap<PathBuf, Vec<LineRange>>,
    pub touched_files: TouchedFiles,
    pub diagnostics: Vec<String>,
}

pub struct AuditBranch<'a, A> {
    source: &'a dyn BranchSource,
    analyzer: &'a A,
}

impl<'a, A: SlopAnalyzer + SnapshotAnalyzer> AuditBranch<'a, A> {
    pub fn new(source: &'a dyn BranchSource, analyzer: &'a A) -> Self {
        Self { source, analyzer }
    }

    pub fn run(
        &self,
        root: &Path,
        base: &str,
        include_uncommitted: bool,
    ) -> Result<BranchAudit, PortError> {
        let snapshot = self
            .source
            .branch_snapshot(root, base, include_uncommitted)?;
        let project = Project {
            root: root.to_path_buf(),
            ecosystem: Ecosystem::Rust,
            manifests: Vec::new(),
        };
        let (mut config, diagnostics) = self.analyzer.config_with_warnings(&project);
        // An explicit audit still measures when the automatic hook checks are off.
        if config.mode == SlopMode::Off {
            config.mode = SlopMode::Warn;
        }
        let before = self.side(root, &snapshot.before, &config)?;
        let mut after = self.side(root, &snapshot.after, &config)?;
        if snapshot.changed_lines_partial {
            after.evidence.record_source_issue(
                "Changed-line ranges could not be computed completely and may be incomplete."
                    .into(),
            );
        }
        Ok(BranchAudit {
            requested_base: base.into(),
            resolved_base: snapshot.resolved_base,
            merge_base: snapshot.merge_base,
            include_uncommitted,
            before,
            after,
            changed_lines: snapshot.changed_lines,
            touched_files: snapshot.touched_files,
            diagnostics,
        })
    }

    fn side(
        &self,
        root: &Path,
        snapshot: &SourceSnapshot,
        config: &SlopConfig,
    ) -> Result<SlopAudit, PortError> {
        let (report, native) = self.analyzer.analyze_snapshot(snapshot, config)?;
        let source_issues: Vec<_> = report
            .files
            .iter()
            .filter_map(|file| snapshot_issue(snapshot, &file.path))
            .collect();
        let (mut evidence, files, findings) = Measurement {
            report,
            native,
            ..Measurement::default()
        }
        .present(config);
        for reason in source_issues
            .into_iter()
            .chain(unknown_source_issues(snapshot))
        {
            evidence.record_source_issue(reason);
        }
        Ok(SlopAudit {
            root: root.to_path_buf(),
            scope: "branch",
            changed_only: false,
            selection: SlopSelection {
                mode: "branch",
                selected_paths: snapshot.keys().cloned().collect(),
                peer_universe: "branch",
            },
            evidence,
            files,
            findings,
            external: Vec::new(),
            gate_failures: Vec::new(),
            diagnostics: Vec::new(),
        })
    }
}

fn snapshot_issue(snapshot: &SourceSnapshot, path: &Path) -> Option<String> {
    let error = snapshot.get(path)?.as_ref().err()?;
    Some(format!("{}: {error}", slashed(path)))
}

fn unknown_source_issues(snapshot: &SourceSnapshot) -> impl Iterator<Item = String> {
    snapshot
        .keys()
        .filter(|path| path.to_str().is_none())
        .filter_map(|path| snapshot_issue(snapshot, path))
}
