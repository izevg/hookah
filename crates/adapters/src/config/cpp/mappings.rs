//! Validate test selectors and reject conflicting CTest owners.
use super::{
    CppConfig, CppTestMapping, CppTestSection, InvalidCppTestMapping, is_safe_build_target,
    is_safe_relative_path,
};
use std::collections::HashMap;
use std::path::PathBuf;

pub(super) fn replace_mappings(
    target: &mut CppConfig,
    entries: Vec<CppTestSection>,
    mut invalid: Vec<InvalidCppTestMapping>,
    source: &str,
    warnings: &mut Vec<String>,
) {
    let mut accepted: Vec<CppTestMapping> = Vec::new();
    let mut owners: HashMap<String, (String, Option<PathBuf>)> = HashMap::new();
    for entry in entries {
        let mapping = match validate_test_mapping(entry, source, warnings) {
            Ok(mapping) => mapping,
            Err(failure) => {
                invalid.push(failure);
                continue;
            }
        };
        if let Some(conflict) = conflicting_test_name(&owners, &mapping) {
            let reason = format!(
                "conflicting [[cpp.test]] owner for CTest name {conflict:?} (target {:?})",
                mapping.target
            );
            warnings.push(format!("{source}: {reason}; skipping mapping"));
            let mut entry_sources = mapping.sources;
            entry_sources.extend(mapping.test_sources);
            let applies_to_all = entry_sources.is_empty();
            invalid.push(InvalidCppTestMapping {
                sources: entry_sources,
                applies_to_all,
                reason,
            });
            continue;
        }
        for name in &mapping.names {
            owners
                .entry(name.clone())
                .or_insert_with(|| (mapping.target.clone(), mapping.executable.clone()));
        }
        accepted.push(mapping);
    }
    target.test = accepted;
    target.invalid_tests = invalid;
}

pub(super) fn conflicting_test_name<'a>(
    owners: &HashMap<String, (String, Option<PathBuf>)>,
    candidate: &'a CppTestMapping,
) -> Option<&'a str> {
    for name in &candidate.names {
        if let Some((prev_target, prev_exe)) = owners.get(name)
            && (prev_target != &candidate.target || prev_exe != &candidate.executable)
        {
            return Some(name.as_str());
        }
    }
    None
}

fn validate_test_mapping(
    entry: CppTestSection,
    source: &str,
    warnings: &mut Vec<String>,
) -> Result<CppTestMapping, InvalidCppTestMapping> {
    let all_sources = collect_entry_safe_sources(&entry);
    let make_invalid = |reason: String| InvalidCppTestMapping {
        applies_to_all: all_sources.is_empty(),
        sources: all_sources.clone(),
        reason,
    };

    let target = validate_mapping_target(&entry, source, warnings).map_err(make_invalid)?;
    let executable = validate_mapping_executable(&entry, source, warnings).map_err(make_invalid)?;
    let (sources, test_sources) =
        validate_mapping_selectors(&entry, &target, source, warnings).map_err(make_invalid)?;
    let names = filter_non_empty_names(entry.names, source, warnings);
    if names.is_empty() {
        let reason = format!("cpp.test entry for target {target:?} has no valid test names");
        warnings.push(format!("{source}: {reason}; skipping mapping"));
        return Err(make_invalid(reason));
    }
    Ok(CppTestMapping {
        sources,
        test_sources,
        target,
        executable,
        names,
    })
}

fn collect_entry_safe_sources(entry: &CppTestSection) -> Vec<PathBuf> {
    let mut all_sources = collect_safe_paths(&entry.sources);
    all_sources.extend(collect_safe_paths(&entry.test_sources));
    for extra in &entry.fallback_sources {
        if !all_sources.contains(extra) {
            all_sources.push(extra.clone());
        }
    }
    all_sources
}

fn validate_mapping_target(
    entry: &CppTestSection,
    source: &str,
    warnings: &mut Vec<String>,
) -> Result<String, String> {
    if entry.target_invalid {
        return Err("cpp.test.target must be a string".into());
    }
    let target = entry.target.clone().unwrap_or_default();
    if !is_safe_build_target(&target) {
        let reason = format!("invalid cpp.test.target {target:?}");
        warnings.push(format!("{source}: {reason}; skipping mapping"));
        return Err(reason);
    }
    Ok(target)
}

fn validate_mapping_executable(
    entry: &CppTestSection,
    source: &str,
    warnings: &mut Vec<String>,
) -> Result<Option<PathBuf>, String> {
    if entry.executable_invalid {
        return Err("cpp.test.executable must be a string".into());
    }
    match &entry.executable {
        Some(raw) => {
            let path = PathBuf::from(raw.trim());
            if !is_safe_relative_path(&path) {
                let reason = format!("invalid cpp.test.executable {raw:?}");
                warnings.push(format!("{source}: {reason}; skipping mapping"));
                return Err(reason);
            }
            Ok(Some(path))
        }
        None => Ok(None),
    }
}

fn validate_mapping_selectors(
    entry: &CppTestSection,
    target: &str,
    source: &str,
    warnings: &mut Vec<String>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    if let Some(reason) = entry
        .sources_invalid
        .as_ref()
        .or(entry.test_sources_invalid.as_ref())
    {
        return Err(reason.clone());
    }
    let (sources, src_err) =
        validate_selector_paths(&entry.sources, "cpp.test.sources", source, warnings);
    let (test_sources, test_src_err) = validate_selector_paths(
        &entry.test_sources,
        "cpp.test.test_sources",
        source,
        warnings,
    );
    if let Some(reason) = src_err.or(test_src_err) {
        return Err(reason);
    }
    if sources.is_empty() && test_sources.is_empty() {
        let reason =
            format!("cpp.test entry for target {target:?} has no valid sources or test_sources");
        warnings.push(format!("{source}: {reason}; skipping mapping"));
        return Err(reason);
    }
    Ok((sources, test_sources))
}

fn collect_safe_paths(raw_paths: &[String]) -> Vec<PathBuf> {
    raw_paths
        .iter()
        .map(|raw| PathBuf::from(raw.trim()))
        .filter(|path| is_safe_relative_path(path))
        .collect()
}

fn validate_selector_paths(
    raw_paths: &[String],
    field: &str,
    source: &str,
    warnings: &mut Vec<String>,
) -> (Vec<PathBuf>, Option<String>) {
    let mut out = Vec::new();
    let mut first_error = None;
    for raw in raw_paths {
        let path = PathBuf::from(raw.trim());
        if is_safe_relative_path(&path) {
            out.push(path);
        } else {
            let reason = format!("invalid {field} path {raw:?}");
            warnings.push(format!("{source}: {reason}; skipping mapping"));
            if first_error.is_none() {
                first_error = Some(reason);
            }
        }
    }
    (out, first_error)
}

fn filter_non_empty_names(
    raw_names: Vec<String>,
    source: &str,
    warnings: &mut Vec<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for raw in raw_names {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            warnings.push(format!("{source}: empty cpp.test.names entry; ignoring it"));
        } else {
            out.push(trimmed.to_owned());
        }
    }
    out
}
