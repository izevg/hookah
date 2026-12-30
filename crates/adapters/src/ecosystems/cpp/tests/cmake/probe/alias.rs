//! Cheap alias pre-filtering for direct-hit compiled objects.
//!
//! Avoids running compiler `-M` probes on clean multi-object targets where no collapsed symlink
//! or parent-directory `#include` alias is possible, while still triggering probes whenever a
//! direct-hit object shares a basename with another recorded dependency, traverses a project-local
//! symlink, or contains a `..` / macro `#include`.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::output::normalize;

pub(super) fn direct_hit_needs_alias_probe(
    include_scan: &mut HashMap<PathBuf, bool>,
    project_root: &Path,
    historical_deps: &BTreeMap<PathBuf, Vec<PathBuf>>,
    input_key: &Path,
) -> bool {
    let target_name = input_key.file_name();
    let norm_root = normalize(project_root);
    let canon_root = canonical_key(project_root);
    for (dep_key, raw_paths) in historical_deps {
        if dep_key != input_key && same_file_name(dep_key.file_name(), target_name) {
            return true;
        }
        if raw_paths
            .iter()
            .any(|p| has_project_symlink(p, &norm_root, &canon_root))
        {
            return true;
        }
        if dep_key.starts_with(&canon_root) && file_has_alias_include(include_scan, dep_key) {
            return true;
        }
    }
    false
}

fn file_has_alias_include(include_scan: &mut HashMap<PathBuf, bool>, path: &Path) -> bool {
    if let Some(&cached) = include_scan.get(path) {
        return cached;
    }
    let result = fs::read_to_string(path)
        .map(|text| text.lines().any(line_has_alias_include))
        .unwrap_or(true);
    include_scan.insert(path.to_path_buf(), result);
    result
}

fn same_file_name(a: Option<&OsStr>, b: Option<&OsStr>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) if cfg!(windows) => x.eq_ignore_ascii_case(y),
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

fn has_project_symlink(raw: &Path, norm_root: &Path, canon_root: &Path) -> bool {
    let Some((base, rel)) = raw
        .strip_prefix(norm_root)
        .ok()
        .map(|r| (norm_root, r))
        .or_else(|| raw.strip_prefix(canon_root).ok().map(|r| (canon_root, r)))
    else {
        return false;
    };
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if matches!(comp, Component::Normal(_))
            && fs::symlink_metadata(&cur)
                .ok()
                .is_some_and(|m| m.file_type().is_symlink())
        {
            return true;
        }
    }
    false
}

fn line_has_alias_include(raw: &str) -> bool {
    let mut s = raw.trim_start();
    while let Some(rest) = s.strip_prefix("/*") {
        let Some((_, after)) = rest.split_once("*/") else {
            return false;
        };
        s = after.trim_start();
    }
    let Some(rest) = s.strip_prefix('#').map(str::trim_start) else {
        return false;
    };
    let Some(tail) = rest
        .strip_prefix("include_next")
        .or_else(|| rest.strip_prefix("include"))
    else {
        return false;
    };
    if tail
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return false;
    }
    raw.trim_end_matches('\r').ends_with('\\') || include_arg_has_alias(tail.trim_start())
}

fn include_arg_has_alias(arg: &str) -> bool {
    let close = match arg.as_bytes().first() {
        Some(b'"') => '"',
        Some(b'<') => '>',
        _ => return true,
    };
    arg[1..]
        .split_once(close)
        .is_none_or(|(inner, _)| inner.contains(".."))
}
