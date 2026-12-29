//! Stop-phase target preparation and sloppiness evaluation helpers for [`super::CheckSession`].

pub(super) mod policy;
pub(super) mod preparation;
pub(super) mod slop;

use std::collections::BTreeSet;
use std::path::PathBuf;

use hookah_domain::light::{Admission, Budgets, Skip};
use hookah_domain::project::Project;
use hookah_domain::session::{ChangedLines, FileRole, mutation_applies};
use hookah_domain::toolchain::{CheckKind, MutationSelection, TestSelection, Toolchain};
use hookah_domain::verdict::ReportingFilter;

use super::baseline::lookup;
use super::request::RunLog;
use crate::ports::Ports;

pub(super) struct PreparedProject {
    pub filter: ReportingFilter,
    pub static_targets: Vec<String>,
    pub touched: BTreeSet<PathBuf>,
    pub tests: Vec<PathBuf>,
    pub sources: Vec<PathBuf>,
    pub line_counts: Vec<(PathBuf, Option<usize>)>,
}

pub(super) struct MutantPlan {
    pub applies: bool,
    pub targets: Vec<String>,
    pub budget_skip: Option<(Skip, Vec<String>)>,
}

pub(super) fn prepare_project(
    ports: &Ports<'_>,
    project: &Project,
    files: &BTreeSet<PathBuf>,
    session: Option<&str>,
) -> PreparedProject {
    let mut filter = ReportingFilter::new();
    if let Some(baseline) = lookup(ports, project, session, false) {
        filter = filter.with_baseline(baseline);
    }
    let mut prep = PreparedProject {
        filter,
        static_targets: Vec::new(),
        touched: BTreeSet::new(),
        tests: Vec::new(),
        sources: Vec::new(),
        line_counts: Vec::new(),
    };
    for file in files {
        let Ok(rel) = project.relative(file) else {
            continue;
        };
        prep.static_targets.push(rel.to_string_lossy().into_owned());
        let lines = ports.changes.changed_lines(&project.root, file).ok();
        let fallback = ChangedLines::All;
        let role = ports
            .detector
            .classify(project, file, lines.as_ref().unwrap_or(&fallback));
        match role {
            FileRole::Test => prep.tests.push(file.clone()),
            FileRole::Source => prep.sources.push(file.clone()),
        }
        prep.line_counts
            .push((file.clone(), lines.as_ref().and_then(ChangedLines::count)));
        if let Some(lines) = lines {
            prep.filter.track(&rel, lines);
        }
        prep.touched.insert(rel);
    }
    prep
}

pub(super) fn select_test_targets(
    ports: &Ports<'_>,
    budgets: &Budgets,
    project: &Project,
    files: &BTreeSet<PathBuf>,
    log: &mut RunLog,
) -> Vec<String> {
    let changed: Vec<_> = files.iter().cloned().collect();
    match ports.detector.select_tests_with_coverage(project, &changed) {
        Ok(outcome) => {
            for skip in outcome.skipped {
                log.record_skipped(CheckKind::Test, skip.tool, skip.targets, skip.reason);
            }
            match outcome.selection {
                TestSelection::Targets(t) => match budgets.admit_tests(t.len()) {
                    Admission::Run => t,
                    Admission::Off => {
                        if !t.is_empty() {
                            log.record_skipped(CheckKind::Test, "tests", t, "disabled by budget=0");
                        }
                        vec![]
                    }
                    Admission::Skip(skip) => {
                        log.skipped(&skip);
                        log.record_skipped(CheckKind::Test, "tests", t, skip.to_string());
                        vec![]
                    }
                },
                TestSelection::None => vec![],
            }
        }
        Err(e) => {
            log.record_error(
                CheckKind::Test,
                "tests",
                Vec::new(),
                format!("selecting tests: {e}"),
            );
            vec![]
        }
    }
}

pub(super) fn select_mutation_targets(
    ports: &Ports<'_>,
    budgets: &Budgets,
    project: &Project,
    toolchain: &Toolchain,
    prep: &PreparedProject,
    log: &mut RunLog,
) -> MutantPlan {
    let applies = mutation_applies(
        std::iter::repeat_n(FileRole::Test, prep.tests.len())
            .chain(std::iter::repeat_n(FileRole::Source, prep.sources.len())),
    );
    let mut targets = if applies {
        match ports
            .detector
            .select_mutants(project, &prep.tests, &prep.sources)
        {
            MutationSelection::Targets(t) => t,
            MutationSelection::None => vec![],
        }
    } else {
        vec![]
    };
    let mut budget_skip = None;
    if !targets.is_empty() && toolchain.of_kind(CheckKind::Mutation).next().is_some() {
        let lines = changed_line_total(ports, &prep.line_counts);
        match budgets.admit_mutation(prep.line_counts.len(), lines) {
            Admission::Run => {}
            Admission::Off => {
                let skipped = std::mem::take(&mut targets);
                log.record_skipped(
                    CheckKind::Mutation,
                    "mutation",
                    skipped,
                    "disabled by budget=0",
                );
            }
            Admission::Skip(skip) => {
                let skipped = std::mem::take(&mut targets);
                budget_skip = Some((skip, skipped));
            }
        }
    }
    MutantPlan {
        applies,
        targets,
        budget_skip,
    }
}

fn changed_line_total(ports: &Ports<'_>, counts: &[(PathBuf, Option<usize>)]) -> usize {
    counts
        .iter()
        .map(|(file, count)| count.unwrap_or_else(|| ports.changes.line_count(file).unwrap_or(0)))
        .sum()
}
