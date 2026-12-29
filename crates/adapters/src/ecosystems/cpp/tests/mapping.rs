//! Explicit `[[cpp.test]]` matching, deduplication, and build target validation.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_domain::project::Project;

use crate::config::cpp::{CppConfig, CppTestMapping, CppTestRunner, is_safe_build_target};
use crate::ecosystems::output::normalize;

/// Maximum distinct CMake build targets permitted in one stop-phase barrier.
pub(crate) const MAX_BUILD_TARGETS: usize = 16;

/// Returns `true` when `rel` is a test file via explicit `[[cpp.test]]` `test_sources` or
/// conservative directory/filename conventions.
pub(crate) fn is_test_file(rel: &Path, cfg: &CppConfig) -> bool {
    let norm = normalized_rel(rel);
    let explicit = cfg.test.iter().any(|mapping| {
        mapping
            .test_sources
            .iter()
            .any(|src| normalized_rel(src) == norm)
    });
    if explicit {
        return true;
    }
    is_heuristic_test_path(rel)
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

/// Collects deduplicated exact CTest names mapped to `changed` files in stable order.
pub(crate) fn select_test_names(
    project: &Project,
    changed: &[PathBuf],
    cfg: &CppConfig,
) -> Vec<String> {
    if cfg.tests != Some(CppTestRunner::Ctest) || cfg.test.is_empty() {
        return Vec::new();
    }
    let mut selected = Vec::new();
    let mut seen = BTreeSet::new();
    for file in changed {
        let rel = project
            .relative(file)
            .unwrap_or_else(|_| file.to_path_buf());
        let norm = normalized_rel(&rel);
        collect_matching_names(&norm, &cfg.test, &mut seen, &mut selected);
    }
    selected
}

fn collect_matching_names(
    norm_rel: &str,
    mappings: &[CppTestMapping],
    seen: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    for mapping in mappings {
        if !mapping_matches(mapping, norm_rel) {
            continue;
        }
        for name in &mapping.names {
            if seen.insert(name.clone()) {
                out.push(name.clone());
            }
        }
    }
}

fn mapping_matches(mapping: &CppTestMapping, norm_rel: &str) -> bool {
    mapping
        .sources
        .iter()
        .chain(&mapping.test_sources)
        .any(|path| normalized_rel(path) == norm_rel)
}

/// Returns every `[[cpp.test]]` mapping owning at least one target in `targets`.
pub(crate) fn mappings_for_targets<'a>(
    cfg: &'a CppConfig,
    targets: &[String],
) -> Result<Vec<&'a CppTestMapping>, PortError> {
    if targets.is_empty() {
        return Err(PortError::new("no ctest targets selected"));
    }
    let mut chosen_indices = Vec::new();
    for target_name in targets {
        let mut matched_any = false;
        for (idx, mapping) in cfg.test.iter().enumerate() {
            if mapping.names.iter().any(|name| name == target_name) {
                matched_any = true;
                if !chosen_indices.contains(&idx) {
                    chosen_indices.push(idx);
                }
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
pub(crate) fn expected_executable<'a>(cfg: &'a CppConfig, test_name: &str) -> Option<&'a Path> {
    cfg.test
        .iter()
        .find(|mapping| mapping.names.iter().any(|name| name == test_name))
        .and_then(|mapping| mapping.executable.as_deref())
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
                    sources: vec![PathBuf::from("src/math.cpp")],
                    test_sources: vec![PathBuf::from("tests/extra_test.cpp")],
                    target: "extra_unit".into(),
                    executable: None,
                    names: vec!["Math.Subs".into(), "Extra.Runs".into()],
                },
            ],
            ..CppConfig::default()
        }
    }

    #[test]
    fn is_test_file_prefers_explicit_test_sources_over_naming_heuristics() {
        let cfg = sample_cfg();

        let explicit = is_test_file(Path::new("specs/math_spec.cpp"), &cfg);
        let heuristic = is_test_file(Path::new("src/foo_test.cpp"), &cfg);
        let prod = is_test_file(Path::new("src/math.cpp"), &cfg);

        assert_eq!((explicit, heuristic, prod), (true, true, false));
    }

    #[test]
    fn select_test_names_matches_sources_headers_and_test_sources_with_stable_dedup() {
        let proj = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let cfg = sample_cfg();

        let names = select_test_names(
            &proj,
            &[
                abs("/ws/proj/src/math.cpp"),
                abs("/ws/proj/include/math.hpp"),
            ],
            &cfg,
        );

        assert_eq!(names, vec!["Math.Adds", "Math.Subs", "Extra.Runs"]);
    }

    #[test]
    fn select_test_names_returns_empty_for_unmapped_file() {
        let proj = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };

        let names = select_test_names(&proj, &[abs("/ws/proj/src/other.cpp")], &sample_cfg());

        assert!(names.is_empty());
    }

    #[test]
    fn mappings_for_targets_rejects_undeclared_test_name() {
        let err = mappings_for_targets(&sample_cfg(), &["Unknown.Case".into()]).unwrap_err();

        assert!(err.message().contains("Unknown.Case"));
    }

    #[test]
    fn unique_build_targets_deduplicates_and_enforces_cap() {
        let many: Vec<CppTestMapping> = (0..=MAX_BUILD_TARGETS)
            .map(|i| CppTestMapping {
                target: format!("unit_{i}"),
                names: vec![format!("T.{i}")],
                ..CppTestMapping::default()
            })
            .collect();
        let refs: Vec<&CppTestMapping> = many.iter().collect();

        let err = unique_build_targets(&refs).unwrap_err();

        assert!(err.message().contains("max 16"));
    }

    #[test]
    fn mapping_helpers_handle_boundaries_dedup_unsafe_targets_and_expected_executable() {
        let cfg = sample_cfg();
        let proj = Project {
            root: abs("/ws/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let disabled_cfg = CppConfig {
            tests: None,
            ..sample_cfg()
        };
        let exact_cap: Vec<CppTestMapping> = (0..MAX_BUILD_TARGETS)
            .map(|i| CppTestMapping {
                target: format!("unit_{i}"),
                names: vec![format!("T.{i}")],
                ..CppTestMapping::default()
            })
            .collect();
        let exact_refs: Vec<&CppTestMapping> = exact_cap.iter().collect();
        let dup_refs = [&cfg.test[0], &cfg.test[0]];
        let unsafe_mapping = CppTestMapping {
            target: "all".into(),
            names: vec!["X".into()],
            ..CppTestMapping::default()
        };

        assert!(is_test_file(
            Path::new("__tests__/a.cpp"),
            &CppConfig::default()
        ));
        assert!(
            select_test_names(&proj, &[abs("/ws/proj/src/math.cpp")], &disabled_cfg).is_empty()
        );
        assert_eq!(
            select_test_names(&proj, &[abs("/ws/proj/specs/math_spec.cpp")], &cfg),
            vec!["Math.Adds", "Math.Subs"]
        );
        assert!(mappings_for_targets(&cfg, &[]).is_err());
        assert_eq!(
            mappings_for_targets(&cfg, &["Math.Adds".into(), "Math.Adds".into()])
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            unique_build_targets(&exact_refs).unwrap().len(),
            MAX_BUILD_TARGETS
        );
        assert_eq!(unique_build_targets(&dup_refs).unwrap(), vec!["math_unit"]);
        assert!(unique_build_targets(&[]).is_err());
        assert!(unique_build_targets(&[&unsafe_mapping]).is_err());
        assert_eq!(
            expected_executable(&cfg, "Math.Adds"),
            Some(Path::new("build/math_unit"))
        );
        assert_eq!(expected_executable(&cfg, "Extra.Runs"), None);
    }
}
