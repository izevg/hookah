//! Stop-phase policy merging and manifestless source evaluation helpers.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hookah_domain::light::{CheckPolicy, PolicyMode};
use hookah_domain::path::display_path;
use hookah_domain::project::Ecosystem;
use hookah_domain::session::Phase;
use hookah_domain::toolchain::CheckKind;

use super::super::request::{RunLog, StopRequest};

pub(crate) struct ManifestlessEval {
    pub evaluated: bool,
    pub policy: CheckPolicy,
    pub scope: BTreeSet<PathBuf>,
    pub log: RunLog,
}

pub(crate) fn is_supported_source(file: &Path) -> bool {
    Ecosystem::ALL.iter().any(|eco| eco.can_check(file))
}

pub(crate) fn evaluate_manifestless(
    files: &[PathBuf],
    request: &StopRequest,
    allows: &dyn Fn(&Path) -> bool,
    policy_for: &dyn Fn(&Path) -> CheckPolicy,
) -> ManifestlessEval {
    let mut evaluated = false;
    let mut policy = CheckPolicy::assist();
    let mut scope = BTreeSet::new();
    let mut total = RunLog::default();
    for file in files {
        let dir = file.parent().unwrap_or(&request.root);
        if !allows(dir) {
            continue;
        }
        let file_policy = policy_for(dir);
        if !file_policy.is_strict() {
            continue;
        }
        evaluated = true;
        let shown = display_path(file, &request.display_root);
        scope.insert(shown.clone());
        let mut log = RunLog::for_project(shown.clone());
        if file_policy.required_checks.is_empty() {
            log.record_skipped(
                CheckKind::Lint,
                "project",
                vec![shown.display().to_string()],
                "no project manifest found",
            );
        }
        log.apply_policy(&file_policy, Phase::Stop);
        merge_policy(&mut policy, file_policy);
        total.absorb(log);
    }
    ManifestlessEval {
        evaluated,
        policy,
        scope,
        log: total,
    }
}

pub(crate) fn merge_policy(target: &mut CheckPolicy, next: CheckPolicy) {
    if next.is_strict() {
        target.mode = PolicyMode::Strict;
    }
    for kind in next.required_checks {
        if !target.required_checks.contains(&kind) {
            target.required_checks.push(kind);
        }
    }
    for waiver in next.waivers {
        if !target.waivers.contains(&waiver) {
            target.waivers.push(waiver);
        }
    }
    for waiver in next.finding_waivers {
        if !target.finding_waivers.contains(&waiver) {
            target.finding_waivers.push(waiver);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_supported_source_recognizes_cpp_files() {
        let supported = (
            is_supported_source(Path::new("src/main.cpp")),
            is_supported_source(Path::new("include/api.hpp")),
            is_supported_source(Path::new("src/util.c")),
            is_supported_source(Path::new("include/util.h")),
            is_supported_source(Path::new("README.md")),
        );

        assert_eq!(supported, (true, true, true, true, false));
    }
}
