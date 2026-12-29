use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::finding::{Finding, Location, Severity};
use crate::toolchain::CheckKind;

use super::{
    AnalysisState, CloneGroup, FileSlop, FunctionMetrics, FunctionSnapshot, NativeEvidence,
    ProjectSlop, RULE_VERSION, SCHEMA_VERSION, SlopConfig, SlopMode, SlopThresholds,
};

#[cfg(test)]
mod tests;

pub const PROJECT_SCOPE: &str = "project:production";
pub type FunctionKey = (PathBuf, String);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlopSnapshot {
    pub schema_version: String,
    pub rule_version: String,
    pub scope: String,
    pub policy: String,
    pub functions: BTreeMap<FunctionKey, FunctionSnapshot>,
    pub ambiguous: BTreeSet<FunctionKey>,
    pub file_sloc: BTreeMap<PathBuf, u32>,
    pub incomplete_files: BTreeSet<PathBuf>,
    pub test_files: BTreeSet<PathBuf>,
    pub population_complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparisonReason {
    Absent,
    InProgress,
    Failed,
    Schema,
    Scope,
    Policy,
    Partial,
    Ambiguous,
}

impl ComparisonReason {
    pub fn message(self) -> &'static str {
        match self {
            Self::Absent => "Absent: no session evidence baseline",
            Self::InProgress => "InProgress: the session baseline is still being computed",
            Self::Failed => "Failed: the session baseline could not be computed",
            Self::Schema => "Schema: incompatible evidence baseline version",
            Self::Scope => "Scope: the baseline covers a different population",
            Self::Policy => "Policy: the evidence rules or thresholds changed",
            Self::Partial => "Partial: source evidence is incomplete",
            Self::Ambiguous => "Ambiguous: function identities are not unique or stable",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum PriorEvidence<'a> {
    Unavailable(ComparisonReason),
    Ready(&'a SlopSnapshot),
}

#[derive(Debug, Default)]
pub struct SlopComparison {
    pub compared: bool,
    pub findings: Vec<Finding>,
    pub diagnostics: Vec<(ComparisonReason, Option<PathBuf>)>,
}

pub fn excess(value: u32, threshold: u32) -> u32 {
    value.saturating_sub(threshold)
}

pub fn warning(path: &Path, line: u32, rule: &'static str, message: impl Into<String>) -> Finding {
    Finding::new(
        CheckKind::Slop,
        Severity::Warning,
        Location::line(path, line),
        message,
    )
    .with_rule(rule)
}

pub fn is_hotspot_rule(rule: Option<&str>) -> bool {
    matches!(
        rule,
        Some(
            "slop/complexity"
                | "slop/nesting"
                | "slop/function-size"
                | "slop/param-bloat"
                | "slop/file-size"
        )
    )
}

/// Absolute observations for an audit. Regression callers use the baseline comparison.
pub fn hotspot_findings(file: &FileSlop, thresholds: &SlopThresholds) -> Vec<Finding> {
    let mut findings = Vec::new();
    for function in &file.functions {
        function_findings(
            file,
            function,
            &FunctionSnapshot::default(),
            thresholds,
            &mut findings,
        );
    }
    file_findings(file, 0, thresholds, &mut findings);
    findings
}

fn function_findings(
    file: &FileSlop,
    function: &FunctionMetrics,
    before: &FunctionSnapshot,
    limits: &SlopThresholds,
    findings: &mut Vec<Finding>,
) {
    let measurements = [
        (
            "slop/complexity",
            "cyclomatic complexity",
            function.cc,
            before.cc,
            limits.max_cc,
        ),
        (
            "slop/nesting",
            "nesting depth",
            function.max_nesting,
            before.max_nesting,
            limits.max_nesting,
        ),
        (
            "slop/function-size",
            "source lines",
            function.sloc,
            before.sloc,
            limits.max_function_sloc,
        ),
        (
            "slop/param-bloat",
            "parameters",
            function.param_count,
            before.param_count,
            limits.max_params,
        ),
    ];
    for (rule, label, after, before, limit) in measurements {
        if excess(after, limit) > excess(before, limit) {
            findings.push(warning(
                &file.path,
                function.start_line,
                rule,
                format!("{} has {label} {after} (limit {limit})", function.name),
            ));
        }
    }
}

fn file_findings(
    file: &FileSlop,
    before: u32,
    limits: &SlopThresholds,
    findings: &mut Vec<Finding>,
) {
    let limit = limits.max_file_sloc;
    if excess(file.sloc, limit) > excess(before, limit) {
        findings.push(warning(
            &file.path,
            1,
            "slop/file-size",
            format!("File has {} source lines (limit {limit})", file.sloc),
        ));
    }
}

fn policy_fingerprint(config: &SlopConfig) -> String {
    format!("{:?}/{:?}", config.thresholds, config.rules)
}

fn structure_state<'a>(file: &'a FileSlop, native: &'a NativeEvidence) -> &'a AnalysisState {
    native
        .get(&file.path)
        .map_or(&file.state, |native| &native.structure_state)
}

fn keys(
    file: &FileSlop,
) -> (
    BTreeMap<FunctionKey, &FunctionMetrics>,
    BTreeSet<FunctionKey>,
) {
    let mut unique = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    for function in &file.functions {
        let key = (file.path.clone(), function.name.clone());
        if function.name.is_empty()
            || function.name.starts_with('<')
            || unique.insert(key.clone(), function).is_some()
        {
            ambiguous.insert(key);
        }
    }
    unique.retain(|key, _| !ambiguous.contains(key));
    (unique, ambiguous)
}

pub fn snapshot_from_project(
    project: &ProjectSlop,
    native: &NativeEvidence,
    config: &SlopConfig,
) -> SlopSnapshot {
    let mut snapshot = unavailable_snapshot(config);
    snapshot.population_complete = true;
    for file in &project.files {
        if file.is_test {
            snapshot.test_files.insert(file.path.clone());
            continue;
        }
        match structure_state(file, native) {
            AnalysisState::Complete => {
                snapshot.file_sloc.insert(file.path.clone(), file.sloc);
                let (unique, ambiguous) = keys(file);
                snapshot.ambiguous.extend(ambiguous);
                snapshot
                    .functions
                    .extend(unique.into_iter().map(|(key, f)| {
                        (
                            key,
                            FunctionSnapshot {
                                cc: f.cc,
                                max_nesting: f.max_nesting,
                                sloc: f.sloc,
                                param_count: f.param_count,
                            },
                        )
                    }));
            }
            AnalysisState::Incomplete(_) => {
                snapshot.incomplete_files.insert(file.path.clone());
            }
            AnalysisState::Unsupported | AnalysisState::NotApplicable => {}
        }
    }
    snapshot
}

/// A claimed population whose pre-edit epoch could not be verified.
pub fn unavailable_snapshot(config: &SlopConfig) -> SlopSnapshot {
    SlopSnapshot {
        schema_version: SCHEMA_VERSION.into(),
        rule_version: RULE_VERSION.into(),
        scope: PROJECT_SCOPE.into(),
        policy: policy_fingerprint(config),
        ..SlopSnapshot::default()
    }
}

pub fn compare<'a>(
    prior: PriorEvidence<'_>,
    files: impl IntoIterator<Item = &'a FileSlop>,
    native: &NativeEvidence,
    config: &SlopConfig,
    scope: &str,
    mode: SlopMode,
) -> SlopComparison {
    if mode == SlopMode::Off {
        return SlopComparison::default();
    }
    let mut comparison = SlopComparison::default();
    let before = match compatible_envelope(prior, scope) {
        Ok(before) => before,
        Err(reason) => {
            comparison.diagnostics.push((reason, None));
            return comparison;
        }
    };
    let remaining = partition_role_scope(before, files, &mut comparison);
    if let Some(reason) = post_role_incompatibility(before, config) {
        if !remaining.is_empty() || comparison.diagnostics.is_empty() {
            comparison.diagnostics.push((reason, None));
        }
        return comparison;
    }
    if config.rules.complexity {
        for file in remaining {
            compare_file(
                before,
                file,
                structure_state(file, native),
                &config.thresholds,
                &mut comparison,
            );
        }
    }
    comparison
}

fn partition_role_scope<'a>(
    before: &SlopSnapshot,
    files: impl IntoIterator<Item = &'a FileSlop>,
    comparison: &mut SlopComparison,
) -> Vec<&'a FileSlop> {
    let mut remaining = Vec::new();
    for file in files {
        if file.is_test {
            continue;
        }
        if before.test_files.contains(&file.path) {
            comparison
                .diagnostics
                .push((ComparisonReason::Scope, Some(file.path.clone())));
        } else {
            remaining.push(file);
        }
    }
    remaining
}

fn post_role_incompatibility(
    before: &SlopSnapshot,
    config: &SlopConfig,
) -> Option<ComparisonReason> {
    if before.policy != policy_fingerprint(config) {
        Some(ComparisonReason::Policy)
    } else if !before.population_complete {
        Some(ComparisonReason::Partial)
    } else {
        None
    }
}

fn compatible_envelope<'a>(
    prior: PriorEvidence<'a>,
    scope: &str,
) -> Result<&'a SlopSnapshot, ComparisonReason> {
    let before = match prior {
        PriorEvidence::Unavailable(reason) => return Err(reason),
        PriorEvidence::Ready(before) => before,
    };
    if before.schema_version != SCHEMA_VERSION || before.rule_version != RULE_VERSION {
        return Err(ComparisonReason::Schema);
    }
    if before.scope != scope {
        return Err(ComparisonReason::Scope);
    }
    Ok(before)
}

fn file_evidence_partial(
    before: &SlopSnapshot,
    path: &Path,
    state: &AnalysisState,
    previous_sloc: Option<u32>,
) -> bool {
    before.incomplete_files.contains(path)
        || *state != AnalysisState::Complete
        || (previous_sloc.is_none() && !before.incomplete_files.is_empty())
}

fn compare_file(
    before: &SlopSnapshot,
    file: &FileSlop,
    state: &AnalysisState,
    limits: &SlopThresholds,
    result: &mut SlopComparison,
) {
    if matches!(
        state,
        AnalysisState::Unsupported | AnalysisState::NotApplicable
    ) {
        return;
    }
    let previous_sloc = before.file_sloc.get(&file.path).copied();
    if file_evidence_partial(before, &file.path, state, previous_sloc) {
        result
            .diagnostics
            .push((ComparisonReason::Partial, Some(file.path.clone())));
        return;
    }
    let (unique, ambiguous) = keys(file);
    if !ambiguous.is_empty() || before.ambiguous.iter().any(|key| key.0 == file.path) {
        result
            .diagnostics
            .push((ComparisonReason::Ambiguous, Some(file.path.clone())));
    }
    result.compared = true;
    let new = FunctionSnapshot::default();
    for (key, function) in unique {
        if !before.ambiguous.contains(&key) {
            let previous = before.functions.get(&key).unwrap_or(&new);
            function_findings(file, function, previous, limits, &mut result.findings);
        }
    }
    file_findings(
        file,
        previous_sloc.unwrap_or_default(),
        limits,
        &mut result.findings,
    );
}

pub fn clone_findings(groups: &[CloneGroup], touched: Option<&BTreeSet<PathBuf>>) -> Vec<Finding> {
    let mut findings = Vec::new();
    for group in groups {
        for (index, member) in group.members.iter().enumerate() {
            if touched.is_some_and(|paths| !paths.contains(&member.path)) {
                continue;
            }
            if let Some(peer) = group.members.get(usize::from(index == 0)) {
                let location = Location::line(&peer.path, peer.start_line);
                findings.push(warning(
                    &member.path,
                    member.start_line,
                    "slop/duplication",
                    format!(
                        "{} duplicated tokens also occur at {location}",
                        group.token_count
                    ),
                ));
            }
        }
    }
    findings
}
