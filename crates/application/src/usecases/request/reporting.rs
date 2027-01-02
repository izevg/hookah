//! Filter and combine project results before deciding the verdict.
use super::{CheckRun, Outcome, RunLog};
use hookah_domain::finding::Finding;
use hookah_domain::light::{CheckPolicy, evaluate_policy};
use hookah_domain::path::display_path;
use hookah_domain::session::Phase;
use hookah_domain::slop::SlopMode;
use hookah_domain::toolchain::{CheckKind, Toolchain};
use hookah_domain::verdict::{CheckStatus, Notice, Report, ReportingFilter, Verdict};
use std::path::{Path, PathBuf};

impl RunLog {
    /// Drops duplicate findings at the exact same location emitted across distinct check runs of
    /// the same tool (such as multiple C/C++ translation units including the same header), keeping
    /// the first occurrence while preserving distinct locations and within-process findings.
    pub fn dedup_cross_check_findings(&mut self) {
        let findings = std::mem::take(&mut self.findings);
        let mut owners = std::mem::take(&mut self.finding_checks);
        owners.resize(findings.len(), None);
        let mut kept_findings = Vec::with_capacity(findings.len());
        let mut kept_owners = Vec::with_capacity(owners.len());
        let mut seen: Vec<(String, Finding, Option<usize>)> = Vec::new();
        for (finding, owner) in findings.into_iter().zip(owners) {
            let tool_name = owner
                .and_then(|idx| self.checks.get(idx))
                .map(|record| record.tool.as_str())
                .unwrap_or_default();
            let duplicate = seen.iter().any(|(prev_tool, prev_finding, prev_owner)| {
                prev_tool == tool_name && prev_owner != &owner && prev_finding == &finding
            });
            if duplicate {
                continue;
            }
            seen.push((tool_name.to_owned(), finding.clone(), owner));
            kept_findings.push(finding);
            kept_owners.push(owner);
        }
        self.findings = kept_findings;
        self.finding_checks = kept_owners;
    }

    /// Keeps reportable findings (by project-relative path), drops waived findings, updates
    /// post-filter per-check counts, and renders finding paths relative to `display_root`.
    pub fn filter(
        &mut self,
        filter: &ReportingFilter,
        policy: &CheckPolicy,
        project_root: &Path,
        display_root: &Path,
    ) {
        self.dedup_cross_check_findings();
        let findings = std::mem::take(&mut self.findings);
        let mut owners = std::mem::take(&mut self.finding_checks);
        owners.resize(findings.len(), None);
        let mask = filter.keep_mask(&findings);
        let mut counts = vec![0usize; self.checks.len()];
        let mut kept = Vec::new();
        let mut kept_owners = Vec::new();
        for ((finding, owner), pass_filter) in findings.into_iter().zip(owners).zip(mask) {
            if !pass_filter {
                continue;
            }
            let tool_name = owner
                .and_then(|idx| self.checks.get(idx))
                .map(|record| record.tool.as_str());
            if policy.is_finding_waived(&finding, tool_name) {
                continue;
            }
            if let Some(idx) = owner {
                counts[idx] += 1;
            }
            kept.push(finding);
            kept_owners.push(owner);
        }
        for (idx, record) in self.checks.iter_mut().enumerate() {
            if matches!(record.status, CheckStatus::Pass | CheckStatus::Fail) {
                let count = counts[idx];
                record.findings_count = count;
                record.status = if count > 0 {
                    CheckStatus::Fail
                } else {
                    CheckStatus::Pass
                };
            }
        }
        display_findings(&mut kept, project_root, display_root);
        self.findings = kept;
        self.finding_checks = kept_owners;
    }

    /// Evaluates `policy` for `phase` against recorded checks and appends strict failure findings.
    pub fn apply_policy(&mut self, policy: &CheckPolicy, phase: Phase) {
        let policy_findings =
            evaluate_policy(policy, phase, &mut self.checks, &self.project_display);
        self.push_findings(policy_findings, None);
    }

    /// Renders selected sloppiness findings in the requested mode.
    pub fn report_slop(
        &mut self,
        mode: SlopMode,
        mut findings: Vec<Finding>,
        project_root: &Path,
        display_root: &Path,
        limit: usize,
    ) {
        display_findings(&mut findings, project_root, display_root);
        match mode {
            SlopMode::Off => {}
            SlopMode::Warn => {
                if let Some(report) = Report::new(findings, limit) {
                    self.notices
                        .extend(report.lines().into_iter().map(Notice::Advisory));
                }
            }
            SlopMode::Block => self.push_findings(findings, None),
        }
    }

    /// Adds a `MissingTool` notice and `Skipped` check record for each missing tool whose kind
    /// satisfies `wanted`, and a notice (plus `Skipped` record when `skipped_tool` is set) for
    /// each tool note of such a kind.
    pub fn report_missing(&mut self, toolchain: &Toolchain, wanted: impl Fn(CheckKind) -> bool) {
        self.report_missing_matching(toolchain, &wanted, &wanted);
    }

    /// Like [`RunLog::report_missing`], also preserving notes flagged with
    /// [`hookah_domain::toolchain::ToolNote::always_in_phase`] whenever their kind belongs to
    /// `phase` (for example an explicitly invalid test configuration even with zero selected
    /// tests).
    pub fn report_missing_in_phase(
        &mut self,
        toolchain: &Toolchain,
        phase: Phase,
        wanted: impl Fn(CheckKind) -> bool,
    ) {
        let phase_kinds = phase.check_kinds();
        self.report_missing_matching(toolchain, &wanted, &wanted);
        for note in toolchain
            .notes()
            .iter()
            .filter(|n| n.always_in_phase && phase_kinds.contains(&n.kind) && !wanted(n.kind))
        {
            self.record_note(note);
        }
    }

    fn report_missing_matching(
        &mut self,
        toolchain: &Toolchain,
        wanted_note: impl Fn(CheckKind) -> bool,
        wanted_missing: impl Fn(CheckKind) -> bool,
    ) {
        for note in toolchain.notes().iter().filter(|n| wanted_note(n.kind)) {
            self.record_note(note);
        }
        for tool in toolchain
            .missing()
            .iter()
            .filter(|t| wanted_missing(t.kind))
        {
            let notice = Notice::MissingTool(tool.clone());
            if !self.notices.contains(&notice) {
                self.notices.push(notice);
            }
            self.record_skipped(
                tool.kind,
                tool.name.clone(),
                Vec::new(),
                format!("tool not installed: {}", tool.hint),
            );
        }
    }

    fn record_note(&mut self, note: &hookah_domain::toolchain::ToolNote) {
        let notice = Notice::Degraded(note.text.clone());
        if !self.notices.contains(&notice) {
            self.notices.push(notice);
        }
        if let Some(tool_name) = &note.skipped_tool {
            self.record_skipped(note.kind, tool_name.clone(), Vec::new(), note.text.clone());
        }
    }

    /// Moves everything from `other` into `self`, deduplicating root-wide `slop/regression`
    /// findings emitted when sibling ecosystems share one project root.
    pub fn absorb_sibling_root(&mut self, other: RunLog) {
        let base = self.checks.len();
        self.checks.extend(other.checks);
        let mut owners = other.finding_checks;
        owners.resize(other.findings.len(), None);
        for (finding, owner) in other.findings.into_iter().zip(owners) {
            let duplicate_regression = finding.rule.as_deref() == Some("slop/regression")
                && self.findings.contains(&finding);
            if duplicate_regression {
                continue;
            }
            self.findings.push(finding);
            self.finding_checks.push(owner.map(|i| i + base));
        }
        for n in other.notices {
            if !self.notices.contains(&n) {
                self.notices.push(n);
            }
        }
        for f in other.failures {
            self.fail(f);
        }
    }

    /// Moves everything from `other` into `self`.
    pub fn absorb(&mut self, other: RunLog) {
        let base = self.checks.len();
        self.checks.extend(other.checks);
        self.findings.extend(other.findings);
        self.finding_checks.extend(
            other
                .finding_checks
                .into_iter()
                .map(|idx| idx.map(|i| i + base)),
        );
        for n in other.notices {
            if !self.notices.contains(&n) {
                self.notices.push(n);
            }
        }
        for f in other.failures {
            self.fail(f);
        }
    }

    /// Decides the verdict: findings make `Fail`; failures alone make `Degraded`.
    pub fn finish(self, limit: usize) -> Outcome {
        let mut notices = self.notices;
        let verdict = match Report::new(self.findings, limit) {
            Some(report) => {
                notices.extend(self.failures.into_iter().map(Notice::Degraded));
                Verdict::Fail(report)
            }
            None if self.failures.is_empty() => Verdict::Pass,
            None => Verdict::Degraded(self.failures.join("; ")),
        };
        Outcome { verdict, notices }
    }

    /// Builds a [`CheckRun`] preserving recorded checks alongside the finalized [`Outcome`].
    pub fn finish_run(
        mut self,
        limit: usize,
        policy: CheckPolicy,
        scope: Vec<PathBuf>,
    ) -> CheckRun {
        let checks = std::mem::take(&mut self.checks);
        let outcome = self.finish(limit);
        CheckRun {
            outcome,
            checks,
            policy,
            scope,
        }
    }
}

fn display_findings(findings: &mut [Finding], project_root: &Path, display_root: &Path) {
    for finding in findings {
        finding.location.path =
            display_path(&project_root.join(&finding.location.path), display_root);
    }
}
