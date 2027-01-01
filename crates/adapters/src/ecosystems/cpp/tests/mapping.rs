//! Explicit `[[cpp.test]]` matching, deduplication, and build target validation.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::TestSelectionSkip;
use hookah_domain::project::Project;

use crate::config::cpp::{CppConfig, CppTestMapping, CppTestRunner, is_safe_build_target};
use crate::ecosystems::output::normalize;

/// Maximum distinct CMake build targets permitted in one stop-phase barrier.
pub(crate) const MAX_BUILD_TARGETS: usize = 16;

/// Builds a normalized lookup set of all explicit `[[cpp.test]]` `test_sources` paths so
/// repeated classification callbacks run in O(1) per file without reparsing configuration.
pub(crate) fn explicit_test_source_set(cfg: &CppConfig) -> HashSet<String> {
    cfg.test
        .iter()
        .flat_map(|mapping| mapping.test_sources.iter())
        .map(|src| normalized_rel(src))
        .collect()
}

/// Returns `true` when `rel` is a test file via the prebuilt explicit `test_sources` set or
/// conservative directory/filename conventions.
pub(crate) fn is_test_file_with_set(rel: &Path, explicit_sources: &HashSet<String>) -> bool {
    if is_heuristic_test_path(rel) {
        return true;
    }
    explicit_sources.contains(&normalized_rel(rel))
}

/// Returns `true` when `rel` is a test file via explicit `[[cpp.test]]` `test_sources` or
/// conservative directory/filename conventions.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn is_test_file(rel: &Path, cfg: &CppConfig) -> bool {
    let explicit = explicit_test_source_set(cfg);
    is_test_file_with_set(rel, &explicit)
}

fn is_heuristic_test_path(path: &Path) -> bool {
    let dirs = path.parent().unwrap_or_else(|| Path::new(""));
    if dirs
        .iter()
        .any(|part| part == "tests" || part == "test" || part == "__tests__")
    {
        return true;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    name.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
}

/// Result of selecting related CTest names for changed files, carrying per-test attribution
/// and matched changed inputs derived strictly from the mappings that matched `changed`.
pub(crate) struct SelectedTests {
    pub(crate) names: Vec<String>,
    /// Maps each selected CTest name to its unique attributed test source path, or `None` when
    /// none was declared or multiple matched mappings disagree (neutral location fallback).
    pub(crate) sources_by_name: BTreeMap<String, Option<PathBuf>>,
    /// Maps each selected CTest name to the absolute paths of changed input files that triggered
    /// its selection, used to verify post-build executable freshness.
    pub(crate) matched_inputs_by_name: BTreeMap<String, Vec<PathBuf>>,
}

/// Collects deduplicated exact CTest names mapped to `changed` files in stable order, along with
/// per-name test-source attribution and matched changed input paths.
pub(crate) fn select_tests_with_sources(
    project: &Project,
    changed: &[PathBuf],
    cfg: &CppConfig,
) -> SelectedTests {
    if cfg.tests != Some(CppTestRunner::Ctest) || cfg.test.is_empty() {
        return SelectedTests {
            names: Vec::new(),
            sources_by_name: BTreeMap::new(),
            matched_inputs_by_name: BTreeMap::new(),
        };
    }
    let changed_pairs: Vec<(&PathBuf, String)> = changed
        .iter()
        .map(|file| {
            let rel = project
                .relative(file)
                .unwrap_or_else(|_| file.to_path_buf());
            (file, normalized_rel(&rel))
        })
        .collect();
    let mut selected = Vec::new();
    let mut seen = BTreeSet::new();
    let mut candidate_sources: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
    let mut matched_inputs_by_name: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for mapping in &cfg.test {
        let matched_files: Vec<&PathBuf> = changed_pairs
            .iter()
            .filter_map(|(abs, norm)| mapping_matches(mapping, norm).then_some(*abs))
            .collect();
        if matched_files.is_empty() {
            continue;
        }
        for name in &mapping.names {
            if seen.insert(name.clone()) {
                selected.push(name.clone());
            }
            let entry = candidate_sources.entry(name.clone()).or_default();
            if let Some(src) = mapping.test_sources.first() {
                entry.insert(src.clone());
            }
            let inputs = matched_inputs_by_name.entry(name.clone()).or_default();
            for &abs in &matched_files {
                if !inputs.contains(abs) {
                    inputs.push(abs.clone());
                }
            }
        }
    }
    let sources_by_name = candidate_sources
        .into_iter()
        .map(|(name, set)| {
            let unique = if set.len() == 1 {
                set.into_iter().next()
            } else {
                None
            };
            (name, unique)
        })
        .collect();
    SelectedTests {
        names: selected,
        sources_by_name,
        matched_inputs_by_name,
    }
}

/// Collects deduplicated exact CTest names mapped to `changed` files in stable order.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn select_test_names(
    project: &Project,
    changed: &[PathBuf],
    cfg: &CppConfig,
) -> Vec<String> {
    select_tests_with_sources(project, changed, cfg).names
}

/// Returns skipped CTest selection records for changed files matching source-scoped invalid
/// `[[cpp.test]]` mappings, even when no valid mappings remain (unless an unattributed entry
/// already triggers a project-wide `always_in_phase` skip note).
pub(crate) fn invalid_mapping_skips(
    project: &Project,
    changed: &[PathBuf],
    cfg: &CppConfig,
) -> Vec<TestSelectionSkip> {
    if cfg.tests != Some(CppTestRunner::Ctest)
        || cfg.invalid_tests.iter().any(|inv| inv.applies_to_all)
    {
        return Vec::new();
    }
    let changed_rels: Vec<String> = changed
        .iter()
        .map(|file| {
            let rel = project
                .relative(file)
                .unwrap_or_else(|_| file.to_path_buf());
            normalized_rel(&rel)
        })
        .collect();
    let mut skips = Vec::new();
    for invalid in &cfg.invalid_tests {
        let matched: Vec<String> = changed_rels
            .iter()
            .filter(|norm| {
                invalid
                    .sources
                    .iter()
                    .any(|src| normalized_rel(src) == **norm)
            })
            .cloned()
            .collect();
        if !matched.is_empty() {
            skips.push(TestSelectionSkip {
                tool: "ctest".into(),
                targets: matched,
                reason: format!("ctest skipped: {}", invalid.reason),
            });
        }
    }
    skips
}

fn mapping_matches(mapping: &CppTestMapping, norm_rel: &str) -> bool {
    mapping
        .sources
        .iter()
        .chain(&mapping.test_sources)
        .any(|path| normalized_rel(path) == norm_rel)
}

/// Returns every `[[cpp.test]]` mapping owning at least one target in `targets`, rejecting
/// conflicting owners (different `target` or `executable`) for the same CTest name while allowing
/// equivalent duplicate entries to deduplicate.
pub(crate) fn mappings_for_targets<'a>(
    cfg: &'a CppConfig,
    targets: &[String],
) -> Result<Vec<&'a CppTestMapping>, PortError> {
    if targets.is_empty() {
        return Err(PortError::new("no ctest targets selected"));
    }
    let mut owners: BTreeMap<&str, (&str, Option<&Path>)> = BTreeMap::new();
    let mut chosen_indices = Vec::new();
    for target_name in targets {
        let mut matched_any = false;
        for (idx, mapping) in cfg.test.iter().enumerate() {
            if !mapping.names.iter().any(|name| name == target_name) {
                continue;
            }
            matched_any = true;
            let owner = (mapping.target.as_str(), mapping.executable.as_deref());
            if let Some(&prev) = owners.get(target_name.as_str()) {
                if prev != owner {
                    return Err(PortError::new(format!(
                        "conflicting [[cpp.test]] owners for ctest target {target_name:?}: target {:?} vs {:?}",
                        prev.0, owner.0
                    )));
                }
            } else {
                owners.insert(target_name.as_str(), owner);
            }
            if !chosen_indices.contains(&idx) {
                chosen_indices.push(idx);
            }
        }
        if !matched_any {
            return Err(PortError::new(format!(
                "ctest target {target_name:?} is not declared in [[cpp.test]]"
            )));
        }
    }
    Ok(chosen_indices.into_iter().map(|i| &cfg.test[i]).collect())
}

/// Extracts validated, deduplicated CMake build targets from `mappings`, enforcing the cap.
pub(crate) fn unique_build_targets(mappings: &[&CppTestMapping]) -> Result<Vec<String>, PortError> {
    let mut targets = Vec::new();
    let mut seen = BTreeSet::new();
    for mapping in mappings {
        if !is_safe_build_target(&mapping.target) {
            return Err(PortError::new(format!(
                "unsafe CMake build target {:?}",
                mapping.target
            )));
        }
        if seen.insert(mapping.target.clone()) {
            targets.push(mapping.target.clone());
        }
    }
    if targets.is_empty() {
        return Err(PortError::new("no CMake build targets configured"));
    }
    if targets.len() > MAX_BUILD_TARGETS {
        return Err(PortError::new(format!(
            "selected tests require {} CMake build targets (max {MAX_BUILD_TARGETS})",
            targets.len()
        )));
    }
    Ok(targets)
}

/// Returns the optional expected executable path declared for `test_name`, if any.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn expected_executable<'a>(cfg: &'a CppConfig, test_name: &str) -> Option<&'a Path> {
    cfg.test
        .iter()
        .find(|mapping| mapping.names.iter().any(|name| name == test_name))
        .and_then(|mapping| mapping.executable.as_deref())
}

/// Returns the owning `[[cpp.test]]` mapping for `test_name`.
pub(crate) fn mapping_for_test_name<'a>(
    cfg: &'a CppConfig,
    test_name: &str,
) -> Result<&'a CppTestMapping, PortError> {
    cfg.test
        .iter()
        .find(|mapping| mapping.names.iter().any(|name| name == test_name))
        .ok_or_else(|| {
            PortError::new(format!(
                "ctest target {test_name:?} is not declared in [[cpp.test]]"
            ))
        })
}

fn normalized_rel(path: &Path) -> String {
    normalize(path).to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use hookah_domain::project::Ecosystem;

    use crate::ecosystems::testing::abs;

    use super::*;

    #[test]
    fn invalid_mapping_skips_are_local_to_ctest_and_source_scoped_errors() {
        let project = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let changed = [project.root.join("src/math.cpp")];
        let mut ctest = sample_cfg();
        ctest
            .invalid_tests
            .push(crate::config::cpp::InvalidCppTestMapping {
                sources: vec!["src/math.cpp".into()],
                applies_to_all: false,
                reason: "invalid local mapping".into(),
            });
        let disabled = CppConfig {
            tests: None,
            ..ctest.clone()
        };
        let mut global = ctest.clone();
        global.invalid_tests[0].applies_to_all = true;

        let counts = [&ctest, &disabled, &global]
            .map(|cfg| invalid_mapping_skips(&project, &changed, cfg).len());

        assert_eq!(counts, [1, 0, 0]);
    }

    fn sample_cfg() -> CppConfig {
        CppConfig {
            tests: Some(CppTestRunner::Ctest),
            test: vec![
                CppTestMapping {
                    sources: vec![
                        PathBuf::from("src/math.cpp"),
                        PathBuf::from("include/math.hpp"),
                    ],
                    test_sources: vec![PathBuf::from("specs/math_spec.cpp")],
                    target: "math_unit".into(),
                    executable: Some(PathBuf::from("build/math_unit")),
                    names: vec!["Math.Adds".into(), "Math.Subs".into()],
                },
                CppTestMapping {
                    sources: vec![PathBuf::from("src/extra.cpp")],
                    test_sources: vec![PathBuf::from("tests/extra_test.cpp")],
                    target: "extra_unit".into(),
                    executable: None,
                    names: vec!["Extra.Runs".into()],
                },
            ],
            ..CppConfig::default()
        }
    }

    fn numbered_mappings(count: usize) -> Vec<CppTestMapping> {
        (0..count)
            .map(|i| CppTestMapping {
                target: format!("unit_{i}"),
                names: vec![format!("T.{i}")],
                ..CppTestMapping::default()
            })
            .collect()
    }

    #[test]
    fn is_test_file_prefers_explicit_test_sources_over_naming_heuristics() {
        let cfg = sample_cfg();

        let explicit = is_test_file(Path::new("specs/math_spec.cpp"), &cfg);
        let heuristic = is_test_file(Path::new("src/foo_test.cpp"), &cfg);
        let dunder_dir = is_test_file(Path::new("__tests__/a.cpp"), &cfg);
        let prod = is_test_file(Path::new("src/math.cpp"), &cfg);

        assert_eq!(
            (explicit, heuristic, dunder_dir, prod),
            (true, true, true, false)
        );
    }

    #[test]
    fn select_test_names_matches_sources_headers_and_test_sources_with_stable_dedup() {
        let proj = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };

        let names = select_test_names(
            &proj,
            &[
                abs("/ws/proj/src/math.cpp"),
                abs("/ws/proj/include/math.hpp"),
            ],
            &sample_cfg(),
        );

        assert_eq!(names, vec!["Math.Adds", "Math.Subs"]);
    }

    #[test]
    fn select_test_names_returns_empty_when_unmapped_or_ctest_disabled() {
        let proj = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let disabled_cfg = CppConfig {
            tests: None,
            ..sample_cfg()
        };

        let unmapped = select_test_names(&proj, &[abs("/ws/proj/src/other.cpp")], &sample_cfg());
        let disabled = select_test_names(&proj, &[abs("/ws/proj/src/math.cpp")], &disabled_cfg);

        assert!(unmapped.is_empty());
        assert!(disabled.is_empty());
    }

    #[test]
    fn mappings_for_targets_rejects_empty_and_undeclared_names() {
        let cfg = sample_cfg();

        let empty = mappings_for_targets(&cfg, &[]);
        let unknown = mappings_for_targets(&cfg, &["Unknown.Case".into()]);

        assert!(empty.is_err());
        assert!(unknown.unwrap_err().message().contains("Unknown.Case"));
    }

    #[test]
    fn mappings_for_targets_deduplicates_equivalent_owners_and_rejects_conflicting_owners() {
        let equivalent = CppConfig {
            tests: Some(CppTestRunner::Ctest),
            test: vec![
                CppTestMapping {
                    sources: vec![PathBuf::from("src/a.cpp")],
                    target: "shared_unit".into(),
                    executable: Some(PathBuf::from("build/shared_unit")),
                    names: vec!["CaseA".into()],
                    ..CppTestMapping::default()
                },
                CppTestMapping {
                    sources: vec![PathBuf::from("src/b.cpp")],
                    target: "shared_unit".into(),
                    executable: Some(PathBuf::from("build/shared_unit")),
                    names: vec!["CaseA".into()],
                    ..CppTestMapping::default()
                },
            ],
            ..CppConfig::default()
        };
        let conflicting = CppConfig {
            tests: Some(CppTestRunner::Ctest),
            test: vec![
                CppTestMapping {
                    sources: vec![PathBuf::from("src/a.cpp")],
                    target: "unit_a".into(),
                    names: vec!["CaseA".into()],
                    ..CppTestMapping::default()
                },
                CppTestMapping {
                    sources: vec![PathBuf::from("src/b.cpp")],
                    target: "unused".into(),
                    names: vec!["CaseA".into()],
                    ..CppTestMapping::default()
                },
            ],
            ..CppConfig::default()
        };

        let eq_mappings = mappings_for_targets(&equivalent, &["CaseA".into()]).unwrap();
        let eq_targets = unique_build_targets(&eq_mappings).unwrap();
        let conflict_err = mappings_for_targets(&conflicting, &["CaseA".into()]).unwrap_err();

        assert_eq!(eq_targets, vec!["shared_unit"]);
        assert!(conflict_err.message().contains("conflicting"));
    }

    #[test]
    fn unique_build_targets_accepts_literal_16_and_rejects_literal_17() {
        let sixteen = numbered_mappings(16);
        let seventeen = numbered_mappings(17);
        let refs_16: Vec<&CppTestMapping> = sixteen.iter().collect();
        let refs_17: Vec<&CppTestMapping> = seventeen.iter().collect();

        let ok = unique_build_targets(&refs_16).unwrap();
        let err = unique_build_targets(&refs_17).unwrap_err();

        assert_eq!(ok.len(), 16);
        assert!(err.message().contains("max 16"));
    }

    #[test]
    fn unique_build_targets_rejects_empty_slice() {
        let res = unique_build_targets(&[]);

        assert!(res.is_err());
    }

    #[test]
    fn unique_build_targets_rejects_unsafe_housekeeping_target() {
        let unsafe_mapping = CppTestMapping {
            target: "help".into(),
            names: vec!["X".into()],
            ..CppTestMapping::default()
        };

        let res = unique_build_targets(&[&unsafe_mapping]);

        assert!(res.is_err());
    }

    #[test]
    fn expected_executable_returns_declared_path() {
        let cfg = sample_cfg();

        let exe = expected_executable(&cfg, "Math.Adds");

        assert_eq!(exe, Some(Path::new("build/math_unit")));
    }

    #[test]
    fn expected_executable_returns_none_when_omitted() {
        let cfg = sample_cfg();

        let exe = expected_executable(&cfg, "Extra.Runs");

        assert_eq!(exe, None);
    }
}
