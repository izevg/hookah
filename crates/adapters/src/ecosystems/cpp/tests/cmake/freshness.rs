//! Post-build freshness types, symlink/ancestor timestamp inspection, safe-artifact checks,
//! and Make/Ninja path and dependency-word helpers.

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;
#[cfg(unix)]
use std::time::{Duration, UNIX_EPOCH};

use hookah_application::error::PortError;

use crate::ecosystems::cpp::compilation::database::{canonical_key, canonical_key_from_canonical};
use crate::ecosystems::output::normalize;

use super::cache::is_make_ascii_whitespace;

pub(super) struct FreshnessCheck<'a> {
    pub(super) project_root: &'a Path,
    pub(super) abs_build: &'a Path,
    pub(super) target: &'a str,
    pub(super) configuration: Option<&'a str>,
    pub(super) name: &'a str,
    pub(super) exe_path: Option<&'a Path>,
    pub(super) matched_inputs: &'a [PathBuf],
    pub(super) allow_repair: bool,
}

#[derive(Debug, Default)]
pub(super) struct FreshnessOutcome {
    pub(super) ambiguous_objects: BTreeSet<PathBuf>,
    pub(super) ambiguous_make_consumers: BTreeSet<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SymlinkCheck {
    Fresh,
    Changed(SystemTime),
    DepthLimitExceeded,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RecordedDepTime {
    pub(super) definite_time: SystemTime,
    pub(super) ancestor_ctime: Option<SystemTime>,
    pub(super) symlink_time: Option<SystemTime>,
}

pub(super) fn same_target_token(actual: &str, expected: &str) -> bool {
    if cfg!(windows) {
        windows_target_token(actual, expected)
    } else {
        actual == expected
    }
}

fn windows_target_token(actual: &str, expected: &str) -> bool {
    actual.eq_ignore_ascii_case(expected) || actual.eq_ignore_ascii_case(&format!("{expected}.exe"))
}

pub(super) fn resolve_build_artifact(abs_build: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&abs_build.join(path))
    }
}

pub(super) fn artifact_matches_abs(
    abs_build: &Path,
    raw_output: &str,
    expected_abs: &Path,
) -> bool {
    let actual_abs = resolve_build_artifact(abs_build, raw_output);
    paths_match_executable(&actual_abs, expected_abs)
        || paths_match_executable(&canonical_key(&actual_abs), &canonical_key(expected_abs))
}

pub(super) fn paths_match_executable(actual: &Path, expected: &Path) -> bool {
    let a = actual.to_string_lossy().replace('\\', "/");
    let e = expected.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        windows_executable_path(&a, &e)
    } else {
        a == e
    }
}

fn windows_executable_path(actual: &str, expected: &str) -> bool {
    windows_target_token(actual, expected) || format!("{actual}.exe").eq_ignore_ascii_case(expected)
}

pub(super) fn parse_cmake_cache_value(cache_text: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    for line in cache_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix)
            && let Some((_, value)) = rest.split_once('=')
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

pub(super) fn resolve_existing_executable(exe_path: &Path) -> Option<PathBuf> {
    if exe_path.is_file() {
        return Some(exe_path.to_path_buf());
    }
    if cfg!(windows) && exe_path.extension().is_none() {
        let with_exe = exe_path.with_extension("exe");
        if with_exe.is_file() {
            return Some(with_exe);
        }
    }
    None
}

/// Returns `input`'s own modification time (taking the symlink's own mtime when `input` itself is
/// a symlink, never walking ancestor directories).
pub(super) fn input_modified_time(input: &Path) -> Option<SystemTime> {
    let mut latest = fs::metadata(input).ok()?.modified().ok()?;
    if let Ok(lmeta) = fs::symlink_metadata(input)
        && let Ok(lt) = lmeta.modified()
    {
        latest = latest.max(lt);
    }
    Some(latest)
}

pub(super) fn metadata_ctime(meta: &fs::Metadata) -> Option<SystemTime> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let secs = u64::try_from(meta.ctime()).ok()?;
        let nsecs = u64::try_from(meta.ctime_nsec()).ok()?;
        UNIX_EPOCH
            .checked_add(Duration::from_secs(secs))
            .and_then(|t| t.checked_add(Duration::from_nanos(nsecs)))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

pub(super) fn is_safe_removable_build_artifact(abs_build: &Path, path: &Path) -> bool {
    let Ok(lmeta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !lmeta.file_type().is_file() {
        return false;
    }
    let Ok(canon_obj) = dunce::canonicalize(path) else {
        return false;
    };
    let build_key = canonical_key(abs_build);
    let obj_key = canonical_key_from_canonical(canon_obj);
    obj_key.starts_with(&build_key) && obj_key != build_key
}

pub(super) fn is_safe_removable_object(abs_build: &Path, obj_path: &Path) -> bool {
    let is_obj_ext = obj_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("o") || e.eq_ignore_ascii_case("obj"));
    is_obj_ext && is_safe_removable_build_artifact(abs_build, obj_path)
}

pub(super) fn ambiguous_unresolved_err(outcome: &FreshnessOutcome, name: &str) -> PortError {
    let sample = outcome
        .ambiguous_objects
        .iter()
        .next()
        .map_or_else(|| "<object>".to_owned(), |p| p.display().to_string());
    PortError::new(format!(
        "built object {sample} for ctest {name:?} predates an ancestor directory mutation and could not be refreshed"
    ))
}

pub(super) fn invalidate_ambiguous_artifacts(
    abs_build: &Path,
    ambiguous_objects: &BTreeSet<PathBuf>,
    make_consumers: &BTreeSet<PathBuf>,
    name: &str,
) -> Result<(), PortError> {
    for obj in ambiguous_objects {
        if !is_safe_removable_object(abs_build, obj) {
            return Err(PortError::new(format!(
                "refusing to invalidate unsafe object path {} for ctest {name:?}",
                obj.display()
            )));
        }
        fs::remove_file(obj).map_err(|err| {
            PortError::new(format!(
                "cannot invalidate ambiguous object {} for ctest {name:?}: {err}",
                obj.display()
            ))
        })?;
    }
    for artifact in make_consumers {
        if is_safe_removable_build_artifact(abs_build, artifact) {
            fs::remove_file(artifact).map_err(|err| {
                PortError::new(format!(
                    "cannot invalidate Make consumer artifact {} for ctest {name:?}: {err}",
                    artifact.display()
                ))
            })?;
        }
    }
    Ok(())
}

fn merge_symlink_check(a: SymlinkCheck, b: SymlinkCheck) -> SymlinkCheck {
    match (a, b) {
        (SymlinkCheck::DepthLimitExceeded, _) | (_, SymlinkCheck::DepthLimitExceeded) => {
            SymlinkCheck::DepthLimitExceeded
        }
        (SymlinkCheck::Changed(t1), SymlinkCheck::Changed(t2)) => SymlinkCheck::Changed(t1.max(t2)),
        (SymlinkCheck::Changed(t), SymlinkCheck::Fresh)
        | (SymlinkCheck::Fresh, SymlinkCheck::Changed(t)) => SymlinkCheck::Changed(t),
        (SymlinkCheck::Fresh, SymlinkCheck::Fresh) => SymlinkCheck::Fresh,
    }
}

/// Walks every prefix component of `path` with `symlink_metadata` (`lstat`) and returns the newest
/// `mtime` or Unix `ctime` among any traversed symlink (recursively following chained targets up
/// to `MAX_SYMLINK_CHAIN` hops). Exceeding the hop bound fails closed as
/// [`SymlinkCheck::DepthLimitExceeded`].
pub(super) fn latest_symlink_change_along(path: &Path) -> SymlinkCheck {
    latest_symlink_change_bounded(path, 0)
}

fn latest_symlink_change_bounded(path: &Path, depth: u8) -> SymlinkCheck {
    const MAX_SYMLINK_CHAIN: u8 = 40;
    if depth >= MAX_SYMLINK_CHAIN {
        return SymlinkCheck::DepthLimitExceeded;
    }
    let mut cur = PathBuf::new();
    let mut state = SymlinkCheck::Fresh;
    for comp in path.components() {
        cur.push(comp);
        if !matches!(comp, Component::Normal(_)) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            continue;
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        state = merge_symlink_meta(state, &meta);
        state = merge_symlink_target_hop(state, &cur, depth + 1);
        if state == SymlinkCheck::DepthLimitExceeded {
            return state;
        }
    }
    state
}

fn merge_symlink_target_hop(state: SymlinkCheck, link_path: &Path, next_depth: u8) -> SymlinkCheck {
    let Ok(target) = fs::read_link(link_path) else {
        return state;
    };
    let resolved_target = if target.is_absolute() {
        target
    } else {
        link_path
            .parent()
            .map_or(target.clone(), |p| p.join(&target))
    };
    merge_symlink_check(
        state,
        latest_symlink_change_bounded(&resolved_target, next_depth),
    )
}

fn merge_symlink_meta(mut state: SymlinkCheck, meta: &fs::Metadata) -> SymlinkCheck {
    if let Ok(mt) = meta.modified() {
        state = merge_symlink_check(state, SymlinkCheck::Changed(mt));
    }
    if let Some(ct) = metadata_ctime(meta) {
        state = merge_symlink_check(state, SymlinkCheck::Changed(ct));
    }
    state
}

fn ancestor_change_time(path: &Path, canon_root: &Path, norm_root: &Path) -> Option<SystemTime> {
    let mut latest: Option<SystemTime> = None;
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir == canon_root
            || dir == norm_root
            || (!dir.starts_with(canon_root) && !dir.starts_with(norm_root))
        {
            break;
        }
        if let Ok(meta) = fs::metadata(dir)
            && let Some(ct) = metadata_ctime(&meta)
        {
            latest = Some(latest.map_or(ct, |prev| prev.max(ct)));
        }
        cur = dir.parent();
    }
    latest
}

fn merge_opt_time(dst: &mut Option<SystemTime>, cand: Option<SystemTime>) {
    if let Some(t) = cand {
        *dst = Some(dst.map_or(t, |prev| prev.max(t)));
    }
}

/// Computes definite, symlink, and ambiguous-ancestor change times for a recorded dependency hit.
/// Fails closed if any traversed symlink chain exceeds the hop bound.
pub(super) fn effective_recorded_dep_time(
    project_root: &Path,
    input: &Path,
    input_mtime: SystemTime,
    raw_paths: &[PathBuf],
) -> Result<RecordedDepTime, PortError> {
    let mut definite_time = input_mtime;
    let mut symlink_time: Option<SystemTime> = None;
    if let Some(ct) = fs::metadata(input).ok().and_then(|m| metadata_ctime(&m)) {
        definite_time = definite_time.max(ct);
    }
    if let Some(ct) = fs::symlink_metadata(input)
        .ok()
        .and_then(|m| metadata_ctime(&m))
    {
        definite_time = definite_time.max(ct);
    }
    apply_symlink_check(
        input,
        latest_symlink_change_along(input),
        &mut definite_time,
        &mut symlink_time,
    )?;
    let norm_root = normalize(project_root);
    let canon_root = dunce::canonicalize(project_root).unwrap_or_else(|_| norm_root.clone());
    let mut ancestor_ctime: Option<SystemTime> = None;
    if let Ok(canon_input) = dunce::canonicalize(input) {
        merge_opt_time(
            &mut ancestor_ctime,
            ancestor_change_time(&canon_input, &canon_root, &norm_root),
        );
    }
    for raw in raw_paths {
        apply_symlink_check(
            raw,
            latest_symlink_change_along(raw),
            &mut definite_time,
            &mut symlink_time,
        )?;
        let norm_raw = normalize(raw);
        merge_opt_time(
            &mut ancestor_ctime,
            ancestor_change_time(&norm_raw, &canon_root, &norm_root),
        );
        let prefix = raw_prefix_before_parent(raw);
        merge_opt_time(
            &mut ancestor_ctime,
            ancestor_change_time(&prefix, &canon_root, &norm_root),
        );
    }
    Ok(RecordedDepTime {
        definite_time,
        ancestor_ctime,
        symlink_time,
    })
}

fn raw_prefix_before_parent(raw: &Path) -> PathBuf {
    let mut prefix = PathBuf::new();
    for comp in raw.components() {
        if matches!(comp, Component::ParentDir) {
            break;
        }
        prefix.push(comp);
    }
    prefix
}

fn apply_symlink_check(
    path: &Path,
    check: SymlinkCheck,
    definite_time: &mut SystemTime,
    symlink_time: &mut Option<SystemTime>,
) -> Result<(), PortError> {
    match check {
        SymlinkCheck::Fresh => Ok(()),
        SymlinkCheck::Changed(st) => {
            *definite_time = (*definite_time).max(st);
            merge_opt_time(symlink_time, Some(st));
            Ok(())
        }
        SymlinkCheck::DepthLimitExceeded => Err(PortError::new(format!(
            "symlink chain depth limit exceeded for {}; cannot prove freshness",
            path.display()
        ))),
    }
}

/// Splits Make dependency-file tokens strictly on ASCII whitespace (`' '`, `'\t'`, `'\r'`,
/// `'\n'`), unescaping `$$` -> `$`, `\ ` -> ` `, `\#` -> `#`, and doubled backslashes preceding
/// ASCII whitespace or `#` per GNU Make / Clang `DependencyFile` rules while preserving Unicode
/// whitespace characters such as U+00A0 and U+2003 verbatim.
pub(crate) fn split_make_dep_words(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '$' && chars.next_if_eq(&'$').is_some() {
            cur.push('$');
        } else if ch == '\\' {
            consume_make_dep_backslashes(&mut chars, &mut cur);
        } else if is_make_ascii_whitespace(ch) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn consume_make_dep_backslashes(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    cur: &mut String,
) {
    let mut count = 1;
    while chars.next_if_eq(&'\\').is_some() {
        count += 1;
    }
    if let Some(&next) = chars.peek()
        && (is_make_ascii_whitespace(next) || next == '#')
    {
        cur.extend(std::iter::repeat_n('\\', count / 2));
        if count % 2 == 1 {
            cur.push(next);
            chars.next();
        }
    } else {
        cur.extend(std::iter::repeat_n('\\', count));
    }
}
