//! Compile-command effective dependency-generation analysis, probe command parsing, and Make
//! depfile edge collection for Unix Makefiles builds.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use hookah_application::error::PortError;

use crate::ecosystems::cpp::compilation::database::{canonical_key, canonical_key_from_canonical};
use crate::ecosystems::cpp::compilation::parse_command_string;
use crate::ecosystems::output::normalize;

use super::super::super::probe::ProbeCommand;
use super::super::super::{
    has_drive_prefix, is_make_ascii_whitespace, join_make_continuations, split_make_dep_words,
};
use super::super::vars::split_make_rule_header;

pub(super) type DepTable = BTreeMap<PathBuf, BTreeMap<PathBuf, Vec<PathBuf>>>;

/// Parses a `build.make` compile recipe into an explicit `(cwd, argv)` without invoking a shell.
/// Recognizes ONLY the exact CMake subdirectory prefix `cd <dir> && <rest>` where `<dir>` stays
/// inside `abs_build`; all other compound or shell-operator forms remain rejected downstream.
pub(in crate::ecosystems::cpp::tests::cmake::make) fn parse_make_probe_command(
    abs_build: &Path,
    expanded: &str,
) -> Result<ProbeCommand, PortError> {
    let argv = parse_command_string(expanded)?;
    if argv.first().map(String::as_str) != Some("cd") {
        return Ok(ProbeCommand::Argv {
            cwd: abs_build.to_path_buf(),
            argv,
        });
    }
    if argv.len() < 4 || argv[2] != "&&" {
        return Err(PortError::new(
            "compile command contains unsupported cd shell form",
        ));
    }
    let raw_dir = Path::new(&argv[1]);
    let candidate = if raw_dir.is_absolute() || has_drive_prefix(&argv[1]) {
        raw_dir.to_path_buf()
    } else {
        abs_build.join(raw_dir)
    };
    let canon_dir = dunce::canonicalize(&candidate).map_err(|err| {
        PortError::new(format!(
            "cannot resolve compile command working directory {}: {err}",
            candidate.display()
        ))
    })?;
    if !canon_dir.is_dir()
        || !canonical_key_from_canonical(canon_dir.clone()).starts_with(canonical_key(abs_build))
    {
        return Err(PortError::new(format!(
            "compile command working directory {} resolves outside build tree {}",
            canon_dir.display(),
            abs_build.display()
        )));
    }
    Ok(ProbeCommand::Argv {
        cwd: canon_dir,
        argv: argv[3..].to_vec(),
    })
}

#[derive(Default)]
struct DepGenState {
    enabled: bool,
    last_depfile: Option<PathBuf>,
}

/// Evaluates the full compile command left-to-right to determine whether compiler dependency
/// generation is actually enabled and whether its final effective output destination is `<obj>.d`.
/// Conservatively returns `false` on any ambiguous `-Wp,` / `-Xpreprocessor` / `-Xclang` / `-MT`
/// / `-MQ` flag so scanner-only verification stays active and ignores stale leftover `.o.d` files.
pub(super) fn compile_command_writes_dot_d(
    abs_build: &Path,
    subdir_base: &Path,
    obj_path: &Path,
    cmd: &str,
) -> bool {
    let Ok(ProbeCommand::Argv { cwd, argv }) = parse_make_probe_command(abs_build, cmd) else {
        return false;
    };
    let Some((_, flags)) = argv.split_first() else {
        return false;
    };
    let dot_d_key = canonical_key(&PathBuf::from(format!("{}.d", obj_path.to_string_lossy())));
    let obj_key = canonical_key(obj_path);
    let mut state = DepGenState::default();
    let mut idx = 0usize;
    while idx < flags.len() {
        let tok = flags[idx].as_str();
        if tok == "--" {
            break;
        }
        let Some(step) = consume_depgen_flag(
            flags,
            idx,
            (&cwd, abs_build, subdir_base),
            &obj_key,
            &mut state,
        ) else {
            return false;
        };
        idx += step;
    }
    state.enabled && state.last_depfile.as_deref() == Some(dot_d_key.as_path())
}

fn consume_depgen_flag(
    flags: &[String],
    idx: usize,
    dirs: (&Path, &Path, &Path),
    obj_key: &Path,
    state: &mut DepGenState,
) -> Option<usize> {
    let (cwd, abs_build, subdir_base) = dirs;
    let tok = flags[idx].as_str();
    if matches!(tok, "-MD" | "-MMD" | "-M" | "-MM") {
        state.enabled = true;
        return Some(1);
    }
    if tok == "-MF" {
        let raw = flags.get(idx + 1).filter(|s| !s.is_empty())?;
        state.last_depfile = Some(resolve_dep_target(cwd, raw));
        return Some(2);
    }
    if let Some(rest) = tok.strip_prefix("-MF").filter(|r| !r.is_empty()) {
        state.last_depfile = Some(resolve_dep_target(cwd, rest));
        return Some(1);
    }
    if let Some(rest) = tok.strip_prefix("-Wp,") {
        consume_wp_depgen(rest, cwd, state)?;
        return Some(1);
    }
    consume_secondary_depgen_flag(flags, idx, (cwd, abs_build, subdir_base), obj_key)
}

fn consume_secondary_depgen_flag(
    flags: &[String],
    idx: usize,
    dirs: (&Path, &Path, &Path),
    obj_key: &Path,
) -> Option<usize> {
    let tok = flags[idx].as_str();
    if matches!(tok, "-MT" | "-MQ") {
        let raw = flags.get(idx + 1)?;
        return mt_target_matches_obj(raw, dirs, obj_key).then_some(2);
    }
    if let Some(rest) = tok
        .strip_prefix("-MT")
        .or_else(|| tok.strip_prefix("-MQ"))
        .filter(|r| !r.is_empty())
    {
        return mt_target_matches_obj(rest, dirs, obj_key).then_some(1);
    }
    if matches!(tok, "-Xpreprocessor" | "-Xclang") {
        let next = flags.get(idx + 1)?;
        return (!is_dep_related_flag(next)).then_some(2);
    }
    if matches!(tok, "-dependency-file" | "-sys-header-deps") {
        return None;
    }
    Some(1)
}

fn consume_wp_depgen(rest: &str, cwd: &Path, state: &mut DepGenState) -> Option<()> {
    let parts: Vec<&str> = rest.split(',').collect();
    let mut i = 0usize;
    while i < parts.len() {
        let part = parts[i];
        if matches!(part, "-MD" | "-MMD") {
            let raw = parts.get(i + 1).filter(|s| !s.is_empty())?;
            state.enabled = true;
            state.last_depfile = Some(resolve_dep_target(cwd, raw));
            i += 2;
        } else if part == "-MF" {
            let raw = parts.get(i + 1).filter(|s| !s.is_empty())?;
            state.last_depfile = Some(resolve_dep_target(cwd, raw));
            i += 2;
        } else if let Some(raw) = part.strip_prefix("-MF").filter(|r| !r.is_empty()) {
            state.last_depfile = Some(resolve_dep_target(cwd, raw));
            i += 1;
        } else if is_dep_related_flag(part) {
            return None;
        } else {
            i += 1;
        }
    }
    Some(())
}

fn is_dep_related_flag(flag: &str) -> bool {
    flag == "-M"
        || flag.starts_with("-MD")
        || flag.starts_with("-MM")
        || flag.starts_with("-MF")
        || flag.starts_with("-MT")
        || flag.starts_with("-MQ")
        || matches!(
            flag,
            "-MG" | "-MP" | "-MV" | "-dependency-file" | "-sys-header-deps"
        )
}

fn mt_target_matches_obj(raw: &str, dirs: (&Path, &Path, &Path), obj_key: &Path) -> bool {
    let (cwd, abs_build, subdir_base) = dirs;
    if raw.is_empty() {
        return false;
    }
    resolve_dep_target(cwd, raw) == obj_key
        || resolve_dep_target(abs_build, raw) == obj_key
        || resolve_dep_target(subdir_base, raw) == obj_key
}

fn resolve_dep_target(cwd: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() || has_drive_prefix(raw) {
        canonical_key(&normalize(path))
    } else {
        canonical_key(&normalize(&cwd.join(path)))
    }
}

pub(super) fn merge_optional_dep_table(
    dst: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
    table: &DepTable,
    obj_key: &Path,
) -> bool {
    if let Some(src) = table.get(obj_key)
        && !src.is_empty()
    {
        merge_dep_map(dst, src);
        return true;
    }
    false
}

pub(super) fn merge_dot_d_deps(
    abs_build: &Path,
    subdir_base: &Path,
    obj_path: &Path,
    deps: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
) -> Result<bool, PortError> {
    let dot_d = PathBuf::from(format!("{}.d", obj_path.to_string_lossy()));
    let Ok(text) = fs::read_to_string(&dot_d) else {
        return Ok(false);
    };
    let mut per_obj = BTreeMap::new();
    collect_make_depfile_edges(abs_build, subdir_base, &text, &mut per_obj)?;
    let mut merged = false;
    for dep_map in per_obj.values() {
        if !dep_map.is_empty() {
            merge_dep_map(deps, dep_map);
            merged = true;
        }
    }
    Ok(merged)
}

fn merge_dep_map(dst: &mut BTreeMap<PathBuf, Vec<PathBuf>>, src: &BTreeMap<PathBuf, Vec<PathBuf>>) {
    for (key, raws) in src {
        dst.entry(key.clone())
            .or_default()
            .extend(raws.iter().cloned());
    }
}

/// Resolves a Make dependency path against its actual working directory (`abs_build`, then
/// `subdir_base`) using filesystem canonicalization BEFORE any lexical `..` collapse so
/// symlinked parent traversals such as `link/../a.hpp` resolve to their real physical target,
/// while retaining the uncanonicalized candidate path for symlink and ancestor freshness checks.
pub(super) fn resolve_make_dep_entry(
    abs_build: &Path,
    subdir_base: &Path,
    raw: &str,
) -> Result<(PathBuf, PathBuf), PortError> {
    let path = Path::new(raw);
    if path.is_absolute() || has_drive_prefix(raw) {
        return resolve_abs_make_dep(path, raw);
    }
    let from_build = abs_build.join(path);
    if let Ok(canon) = dunce::canonicalize(&from_build) {
        return Ok((canonical_key_from_canonical(canon), from_build));
    }
    let from_subdir = subdir_base.join(path);
    if let Ok(canon) = dunce::canonicalize(&from_subdir) {
        return Ok((canonical_key_from_canonical(canon), from_subdir));
    }
    if path
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return Err(PortError::new(format!(
            "cannot resolve Make dependency path {raw:?} against {}; cannot prove freshness",
            abs_build.display()
        )));
    }
    Ok((
        canonical_key_from_canonical(normalize(&from_build)),
        from_build,
    ))
}

fn resolve_abs_make_dep(path: &Path, raw: &str) -> Result<(PathBuf, PathBuf), PortError> {
    if let Ok(canon) = dunce::canonicalize(path) {
        return Ok((canonical_key_from_canonical(canon), path.to_path_buf()));
    }
    if path
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return Err(PortError::new(format!(
            "cannot resolve Make dependency path {raw:?}; cannot prove freshness"
        )));
    }
    Ok((
        canonical_key_from_canonical(normalize(path)),
        path.to_path_buf(),
    ))
}

pub(super) fn collect_make_depfile_edges(
    abs_build: &Path,
    subdir_base: &Path,
    text: &str,
    out: &mut DepTable,
) -> Result<(), PortError> {
    for line in join_make_continuations(text) {
        let trimmed = line.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((lhs, rhs)) = split_make_rule_header(&line) else {
            continue;
        };
        let lhs_words = split_make_dep_words(lhs);
        let rhs_words = split_make_dep_words(rhs);
        if rhs_words.is_empty() {
            continue;
        }
        let mut rhs_entries = Vec::with_capacity(rhs_words.len());
        for dep in &rhs_words {
            rhs_entries.push(resolve_make_dep_entry(abs_build, subdir_base, dep)?);
        }
        for target in lhs_words {
            let (target_key, _) = resolve_make_dep_entry(abs_build, subdir_base, &target)?;
            let target_map = out.entry(target_key).or_default();
            for (dep_key, dep_raw) in &rhs_entries {
                target_map
                    .entry(dep_key.clone())
                    .or_default()
                    .push(dep_raw.clone());
            }
        }
    }
    Ok(())
}
