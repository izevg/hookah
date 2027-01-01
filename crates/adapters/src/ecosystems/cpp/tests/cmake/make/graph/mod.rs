//! `build.make` artifact verification, target object/link graph extraction, and object
//! prerequisite collection for Unix Makefiles builds.

mod depgen;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;

use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::output::normalize;

use super::super::{
    artifact_matches_abs, is_make_ascii_whitespace, join_make_continuations,
    paths_match_executable, resolve_build_artifact, same_target_token,
};
use super::vars::{
    MakeFlagsTable, extract_make_compile_command, load_make_flags, parse_make_vars_into,
    split_make_rule_header, split_make_words, strip_make_comment,
};

pub(super) use depgen::parse_make_probe_command;

use depgen::{
    DepTable, collect_make_depfile_edges, compile_command_writes_dot_d, merge_dot_d_deps,
    merge_optional_dep_table, resolve_make_dep_entry,
};

pub(super) struct MakeObjectNode {
    pub(super) path: PathBuf,
    pub(super) deps: BTreeMap<PathBuf, Vec<PathBuf>>,
    pub(super) build_prereqs: Vec<PathBuf>,
    pub(super) compile_command: Option<String>,
    pub(super) has_scanner_deps: bool,
}

pub(super) struct MakeTargetGraph {
    pub(super) is_root: bool,
    pub(super) concrete_outputs: Vec<PathBuf>,
    pub(super) objects: Vec<MakeObjectNode>,
    pub(super) link_deps: BTreeSet<PathBuf>,
}

pub(super) fn verify_build_make_artifact(
    abs_build: &Path,
    target_dir: &Path,
    make_text: &str,
    target: &str,
    expected_abs: &Path,
) -> Result<(), PortError> {
    let build_marker = build_make_marker(abs_build, target_dir, target);
    let canon_build = canonical_key(abs_build);
    let parsed = parse_build_make_rules(make_text, &build_marker);
    let concrete_outputs: Vec<String> = parsed
        .candidate_outputs
        .into_iter()
        .filter(|out| {
            !make_token_matches_any(abs_build, &canon_build, out, &parsed.phony_targets)
                && make_token_matches_any(abs_build, &canon_build, out, &parsed.recipe_targets)
        })
        .collect();
    if concrete_outputs.is_empty() {
        return Err(PortError::new(format!(
            "CMake target {target:?} produces no verifiable non-phony artifact for mapped executable {}",
            expected_abs.display()
        )));
    }
    if concrete_outputs
        .iter()
        .any(|out| artifact_matches_abs(abs_build, out, expected_abs))
    {
        return Ok(());
    }
    Err(PortError::new(format!(
        "CMake target {target:?} produces {} instead of mapped executable {}",
        concrete_outputs.join(", "),
        expected_abs.display()
    )))
}

fn build_make_marker(abs_build: &Path, target_dir: &Path, target: &str) -> String {
    let norm_build = normalize(abs_build);
    let norm_dir = normalize(target_dir);
    if let Ok(rel) = norm_dir.strip_prefix(&norm_build) {
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !rel_str.is_empty() {
            return format!("{rel_str}/build");
        }
    }
    if let (Ok(canon_build), Ok(canon_dir)) = (
        dunce::canonicalize(abs_build),
        dunce::canonicalize(target_dir),
    ) && let Ok(rel) = canon_dir.strip_prefix(&canon_build)
    {
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !rel_str.is_empty() {
            return format!("{rel_str}/build");
        }
    }
    format!("CMakeFiles/{target}.dir/build")
}

fn make_token_matches_any(
    abs_build: &Path,
    canon_build: &Path,
    candidate: &str,
    list: &[String],
) -> bool {
    let candidate_lex = lexical_build_path(abs_build, canon_build, candidate);
    list.iter().any(|item| {
        same_target_token(&item.replace('\\', "/"), &candidate.replace('\\', "/"))
            || paths_match_executable(
                &lexical_build_path(abs_build, canon_build, item),
                &candidate_lex,
            )
    })
}

fn lexical_build_path(abs_build: &Path, canon_build: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        let norm = normalize(path);
        let norm_build = normalize(abs_build);
        if let Ok(rel) = norm.strip_prefix(&norm_build) {
            normalize(&canon_build.join(rel))
        } else {
            norm
        }
    } else {
        normalize(&canon_build.join(path))
    }
}

pub(super) fn parse_make_target_graph(
    abs_build: &Path,
    dir_token: &str,
    is_root: bool,
    resolved_exe: Option<&Path>,
) -> Result<MakeTargetGraph, PortError> {
    let target_dir = resolve_build_artifact(abs_build, dir_token);
    let build_make = target_dir.join("build.make");
    let make_text = fs::read_to_string(&build_make)
        .map_err(|err| PortError::new(format!("cannot read {}: {err}", build_make.display())))?;
    let mut flags_table = load_make_flags(&target_dir);
    parse_make_vars_into(&make_text, &mut flags_table);
    let build_marker = format!("{dir_token}/build");
    let canon_build = canonical_key(abs_build);
    let subdir_base = target_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(abs_build);

    let parsed = parse_build_make_rules(&make_text, &build_marker);
    let concrete_outputs: Vec<PathBuf> = parsed
        .candidate_outputs
        .iter()
        .filter(|out| {
            !make_token_matches_any(abs_build, &canon_build, out, &parsed.phony_targets)
                && make_token_matches_any(abs_build, &canon_build, out, &parsed.recipe_targets)
        })
        .map(|out| resolve_build_artifact(abs_build, out))
        .collect();

    let mut compiler_obj_deps: DepTable = BTreeMap::new();
    if let Ok(text) = fs::read_to_string(target_dir.join("compiler_depend.make")) {
        collect_make_depfile_edges(abs_build, subdir_base, &text, &mut compiler_obj_deps)?;
    }
    let mut scanner_obj_deps: DepTable = BTreeMap::new();
    if let Ok(text) = fs::read_to_string(target_dir.join("depend.make")) {
        collect_make_depfile_edges(abs_build, subdir_base, &text, &mut scanner_obj_deps)?;
    }

    let objects = build_make_object_nodes(
        abs_build,
        &canon_build,
        subdir_base,
        &parsed,
        (&compiler_obj_deps, &scanner_obj_deps),
        &flags_table,
    )?;
    let link_deps = collect_make_link_deps(
        abs_build,
        subdir_base,
        is_root,
        resolved_exe,
        &concrete_outputs,
        &parsed.rule_deps,
    )?;

    Ok(MakeTargetGraph {
        is_root,
        concrete_outputs,
        objects,
        link_deps,
    })
}

struct ParsedBuildMake {
    phony_targets: Vec<String>,
    recipe_targets: Vec<String>,
    rule_recipes: BTreeMap<String, Vec<String>>,
    candidate_outputs: Vec<String>,
    rule_deps: BTreeMap<String, Vec<String>>,
}

fn parse_build_make_rules(make_text: &str, build_marker: &str) -> ParsedBuildMake {
    let mut parsed = ParsedBuildMake {
        phony_targets: Vec::new(),
        recipe_targets: Vec::new(),
        rule_recipes: BTreeMap::new(),
        candidate_outputs: Vec::new(),
        rule_deps: BTreeMap::new(),
    };
    let mut current_rule_targets: Vec<String> = Vec::new();
    for line in join_make_continuations(make_text) {
        process_build_make_line(&line, build_marker, &mut parsed, &mut current_rule_targets);
    }
    parsed
}

fn process_build_make_line(
    line: &str,
    build_marker: &str,
    parsed: &mut ParsedBuildMake,
    current_rule_targets: &mut Vec<String>,
) {
    if line.starts_with('\t') {
        for rule_target in current_rule_targets.iter() {
            if !parsed.recipe_targets.contains(rule_target) {
                parsed.recipe_targets.push(rule_target.clone());
            }
            parsed
                .rule_recipes
                .entry(rule_target.clone())
                .or_default()
                .push(line.to_owned());
        }
        return;
    }
    let uncommented = strip_make_comment(line);
    let trimmed = uncommented.trim_matches(is_make_ascii_whitespace);
    if trimmed.is_empty() {
        return;
    }
    if let Some(after_phony) = trimmed.strip_prefix(".PHONY")
        && let Some(rhs) = after_phony
            .trim_start_matches(is_make_ascii_whitespace)
            .strip_prefix(':')
    {
        parsed.phony_targets.extend(split_make_words(rhs));
        current_rule_targets.clear();
        return;
    }
    let Some((lhs, rhs)) = split_make_rule_header(uncommented) else {
        current_rule_targets.clear();
        return;
    };
    let lhs_words = split_make_words(lhs);
    let rhs_words: Vec<String> = split_make_words(rhs)
        .into_iter()
        .take_while(|word| word != "|")
        .collect();
    if lhs_words
        .iter()
        .any(|word| same_target_token(&word.replace('\\', "/"), build_marker))
    {
        parsed.candidate_outputs.extend(rhs_words.iter().cloned());
    }
    for rule_target in &lhs_words {
        parsed
            .rule_deps
            .entry(rule_target.clone())
            .or_default()
            .extend(rhs_words.iter().cloned());
    }
    *current_rule_targets = lhs_words;
}

fn build_make_object_nodes(
    abs_build: &Path,
    canon_build: &Path,
    subdir_base: &Path,
    parsed: &ParsedBuildMake,
    extra_deps: (&DepTable, &DepTable),
    flags_table: &MakeFlagsTable,
) -> Result<Vec<MakeObjectNode>, PortError> {
    let (compiler_obj_deps, scanner_obj_deps) = extra_deps;
    let mut objects = Vec::new();
    for (rule_target, prereqs) in &parsed.rule_deps {
        if !is_object_target(rule_target) || !parsed.recipe_targets.contains(rule_target) {
            continue;
        }
        let obj_path = resolve_build_artifact(abs_build, rule_target);
        let obj_key = canonical_key(&obj_path);
        let (mut deps, build_prereqs) = collect_object_build_prereqs(
            abs_build,
            canon_build,
            subdir_base,
            prereqs,
            &parsed.phony_targets,
        )?;
        let recipes = parsed
            .rule_recipes
            .get(rule_target)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let compile_command = extract_make_compile_command(rule_target, recipes, flags_table);
        let uses_compiler_dep = compile_command.as_deref().is_some_and(|cmd| {
            compile_command_writes_dot_d(abs_build, subdir_base, &obj_path, cmd)
        });
        let allow_compiler_table = compile_command.is_none() || uses_compiler_dep;
        let mut has_compiler_deps = allow_compiler_table
            && merge_optional_dep_table(&mut deps, compiler_obj_deps, &obj_key);
        let has_scanner_only = merge_optional_dep_table(&mut deps, scanner_obj_deps, &obj_key);
        if uses_compiler_dep {
            has_compiler_deps |= merge_dot_d_deps(abs_build, subdir_base, &obj_path, &mut deps)?;
        }
        objects.push(MakeObjectNode {
            path: obj_path,
            deps,
            build_prereqs,
            compile_command,
            has_scanner_deps: has_scanner_only && !has_compiler_deps,
        });
    }
    Ok(objects)
}

type ObjectPrereqs = (BTreeMap<PathBuf, Vec<PathBuf>>, Vec<PathBuf>);

fn collect_object_build_prereqs(
    abs_build: &Path,
    canon_build: &Path,
    subdir_base: &Path,
    prereqs: &[String],
    phony_targets: &[String],
) -> Result<ObjectPrereqs, PortError> {
    let mut deps: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    let mut build_prereqs = Vec::new();
    for prereq in prereqs {
        if make_token_matches_any(abs_build, canon_build, prereq, phony_targets) {
            continue;
        }
        let (key, raw) = resolve_make_dep_entry(abs_build, subdir_base, prereq)?;
        if !build_prereqs.contains(&key) {
            build_prereqs.push(key.clone());
        }
        deps.entry(key).or_default().push(raw);
    }
    Ok((deps, build_prereqs))
}

fn collect_make_link_deps(
    abs_build: &Path,
    subdir_base: &Path,
    is_root: bool,
    resolved_exe: Option<&Path>,
    concrete_outputs: &[PathBuf],
    rule_deps: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeSet<PathBuf>, PortError> {
    let mut link_deps = BTreeSet::new();
    for (rule_target, prereqs) in rule_deps {
        let matches_consumer = (is_root
            && resolved_exe.is_some_and(|exe| artifact_matches_abs(abs_build, rule_target, exe)))
            || concrete_outputs
                .iter()
                .any(|out| artifact_matches_abs(abs_build, rule_target, out));
        if matches_consumer {
            for prereq in prereqs {
                let (key, _) = resolve_make_dep_entry(abs_build, subdir_base, prereq)?;
                link_deps.insert(key);
            }
        }
    }
    Ok(link_deps)
}

fn is_object_target(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.ends_with(".o") || lower.ends_with(".obj")
}
