//! CMake build directory ownership checks, generator target validation, command builders, regex
//! escaping, and filtered CTest registration verification for the ordered barrier.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hookah_application::error::PortError;
use hookah_application::ports::CheckRunner;
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool};

use crate::config::cpp::{CppConfig, is_safe_build_target, is_safe_relative_path};
use crate::ecosystems::cpp::compilation::database::{canonical_key, canonical_key_from_canonical};
use crate::ecosystems::cpp::compilation::headers::escape_regex;
use crate::ecosystems::cpp::output::ctest::{JUNIT_FLAG, RegisteredTest};
use crate::ecosystems::output::normalize;
use crate::process::ProcessRunner;
use crate::store::cache_dir::project_cache_dir;

use super::mapping::mapping_for_test_name;

const MAKE_SPECIAL_TARGETS: &[&str] = &[
    ".PHONY",
    ".SUFFIXES",
    ".DEFAULT",
    ".PRECIOUS",
    ".INTERMEDIATE",
    ".SECONDARY",
    ".SECONDEXPANSION",
    ".DELETE_ON_ERROR",
    ".IGNORE",
    ".LOW_RESOLUTION_TIME",
    ".SILENT",
    ".EXPORT_ALL_VARIABLES",
    ".NOTPARALLEL",
    ".ONESHELL",
    ".POSIX",
    ".WAIT",
    ".NOEXPORT",
    ".MAKE",
];

const BUILD_TIMEOUT: Duration = Duration::from_secs(15);
const INSPECT_TIMEOUT: Duration = Duration::from_secs(10);
const RUN_TIMEOUT: Duration = Duration::from_secs(120);

/// Validates that the configured CMake build directory exists inside `project_root` and that any
/// `CMakeCache.txt` in it belongs to `project_root`. Returns the project-relative build dir.
pub(crate) fn validated_build_dir(
    project_root: &Path,
    cfg: &CppConfig,
) -> Result<PathBuf, PortError> {
    let rel = cfg
        .build_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("build"));
    if !is_safe_relative_path(&rel) {
        return Err(PortError::new(format!(
            "invalid CMake build_dir {:?}",
            rel.display()
        )));
    }
    let abs_build = project_root.join(&rel);
    if !abs_build.is_dir() {
        return Err(PortError::new(format!(
            "CMake build directory {} does not exist",
            rel.display()
        )));
    }
    let root_key = canonical_key(project_root);
    let build_key = canonical_key(&abs_build);
    if !build_key.starts_with(&root_key) {
        return Err(PortError::new(format!(
            "CMake build directory {} resolves outside project root",
            rel.display()
        )));
    }
    verify_cmake_cache_owner(&abs_build, &root_key)?;
    Ok(rel)
}

/// Verifies `target` has affirmative evidence of being a concrete CMake project target (never a
/// housekeeping rule or intermediate object target) capable of producing `expected_executable`
/// when configured in the build tree at `abs_build`.
pub(crate) fn verify_configured_build_target(
    project_root: &Path,
    abs_build: &Path,
    target: &str,
    expected_executable: Option<&Path>,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    let expected_abs = expected_executable.map(|rel| normalize(&project_root.join(rel)));
    verify_configured_build_target_abs(abs_build, target, expected_abs.as_deref(), configuration)
}

/// Active CMake generator parsed from `<abs_build>/CMakeCache.txt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveGenerator {
    UnixMakefiles,
    Ninja,
    NinjaMultiConfig,
}

fn read_active_generator(abs_build: &Path) -> Result<ActiveGenerator, PortError> {
    let cache_path = abs_build.join("CMakeCache.txt");
    let text = fs::read_to_string(&cache_path).map_err(|err| {
        PortError::new(format!(
            "cannot read {} to verify active CMake generator: {err}",
            cache_path.display()
        ))
    })?;
    let generator = parse_cmake_cache_value(&text, "CMAKE_GENERATOR").ok_or_else(|| {
        PortError::new(format!(
            "{} does not specify CMAKE_GENERATOR; cannot verify build graph",
            cache_path.display()
        ))
    })?;
    match generator.as_str() {
        "Unix Makefiles" => Ok(ActiveGenerator::UnixMakefiles),
        "Ninja" => Ok(ActiveGenerator::Ninja),
        "Ninja Multi-Config" => Ok(ActiveGenerator::NinjaMultiConfig),
        other => Err(PortError::new(format!(
            "unsupported CMake generator {other:?}; cannot verify build graph for target"
        ))),
    }
}

/// Verifies `target` in `abs_build` is a concrete CMake project target and, when `expected_abs`
/// is supplied, proves a non-phony build rule produces that exact artifact under the active
/// `CMAKE_GENERATOR` recorded in `CMakeCache.txt`.
pub(crate) fn verify_configured_build_target_abs(
    abs_build: &Path,
    target: &str,
    expected_abs: Option<&Path>,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    if !is_safe_build_target(target) {
        return Err(PortError::new(format!(
            "CMake target {target:?} is a housekeeping rule or intermediate artifact, not a buildable project target"
        )));
    }
    match read_active_generator(abs_build)? {
        ActiveGenerator::UnixMakefiles => {
            verify_unix_makefiles_target(abs_build, target, expected_abs)
        }
        ActiveGenerator::Ninja => {
            let ninja_path = abs_build.join("build.ninja");
            if !ninja_path.is_file() {
                return Err(PortError::new(format!(
                    "active Ninja generator is missing {}; cannot verify target {target:?}",
                    ninja_path.display()
                )));
            }
            verify_ninja_target(abs_build, &ninja_path, target, expected_abs, None)
        }
        ActiveGenerator::NinjaMultiConfig => {
            let ninja_path = ninja_multi_config_manifest_path(abs_build, configuration)?;
            verify_ninja_target(abs_build, &ninja_path, target, expected_abs, configuration)
        }
    }
}

fn verify_unix_makefiles_target(
    abs_build: &Path,
    target: &str,
    expected_abs: Option<&Path>,
) -> Result<(), PortError> {
    let mf2 = parse_makefile2(abs_build)?;
    let (_, target_dir) = resolve_makefile2_target_dir(abs_build, &mf2, target)?;
    if let Some(expected_exe) = expected_abs {
        let build_make = target_dir.join("build.make");
        if !build_make.is_file() {
            return Err(PortError::new(format!(
                "missing {} for CMake target {target:?}; cannot verify mapped executable {}",
                build_make.display(),
                expected_exe.display()
            )));
        }
        let make_text = fs::read_to_string(&build_make).map_err(|err| {
            PortError::new(format!("cannot read {}: {err}", build_make.display()))
        })?;
        return verify_build_make_artifact(
            abs_build,
            &target_dir,
            &make_text,
            target,
            expected_exe,
        );
    }
    Ok(())
}

struct Makefile2 {
    deps: HashMap<String, Vec<String>>,
    recipes: HashMap<String, Vec<String>>,
    makesilent_safe: bool,
}

fn make_target_lookup_key(token: &str) -> String {
    let norm = token.replace('\\', "/");
    if cfg!(windows) {
        let lower = norm.to_ascii_lowercase();
        lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
    } else {
        norm
    }
}

fn parse_makefile2(abs_build: &Path) -> Result<Makefile2, PortError> {
    let mf2_path = abs_build.join("CMakeFiles").join("Makefile2");
    if !mf2_path.is_file() {
        return Err(PortError::new(format!(
            "active Unix Makefiles build at {} is missing CMakeFiles/Makefile2; cannot verify target dispatch",
            abs_build.display()
        )));
    }
    let text = fs::read_to_string(&mf2_path)
        .map_err(|err| PortError::new(format!("cannot read {}: {err}", mf2_path.display())))?;
    let mut deps: HashMap<String, Vec<String>> = HashMap::new();
    let mut recipes: HashMap<String, Vec<String>> = HashMap::new();
    let mut makesilent_safe = true;
    let mut current_targets: Vec<String> = Vec::new();
    for line in join_make_continuations(&text) {
        if line.starts_with('\t') {
            for rule_target in &current_targets {
                recipes
                    .entry(rule_target.clone())
                    .or_default()
                    .push(line.clone());
            }
            continue;
        }
        let trimmed = line.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((var_name, var_val)) = split_make_assignment(trimmed) {
            if (var_name == "MAKESILENT" && !is_safe_makesilent_value(var_val))
                || matches!(var_name, "MAKE" | "MAKEFLAGS" | "GNUMAKEFLAGS")
                    && !is_safe_make_override(var_name, var_val)
            {
                makesilent_safe = false;
            }
            current_targets.clear();
            continue;
        }
        if let Some((lhs, rhs)) = split_make_rule_header(&line) {
            let lhs_keys: Vec<String> = split_make_words(lhs)
                .into_iter()
                .map(|tok| make_target_lookup_key(&tok))
                .collect();
            let rhs_words = split_make_words(rhs);
            for rule_target in &lhs_keys {
                deps.entry(rule_target.clone())
                    .or_default()
                    .extend(rhs_words.iter().cloned());
            }
            current_targets = lhs_keys;
        } else {
            current_targets.clear();
        }
    }
    Ok(Makefile2 {
        deps,
        recipes,
        makesilent_safe,
    })
}

fn resolve_makefile2_target_dir(
    abs_build: &Path,
    mf2: &Makefile2,
    target: &str,
) -> Result<(String, PathBuf), PortError> {
    let target_key = make_target_lookup_key(target);
    let Some(rule_prereqs) = mf2.deps.get(&target_key) else {
        return Err(PortError::new(format!(
            "CMake target {target:?} has no verifiable active build.make dispatch in CMakeFiles/Makefile2 at {}",
            abs_build.display()
        )));
    };
    let mut rule_dirs: Vec<String> = Vec::new();
    for prereq in rule_prereqs {
        let norm_prereq = prereq.replace('\\', "/");
        let Some(dir_token) = norm_prereq.strip_suffix("/rule") else {
            continue;
        };
        if !rule_dirs.iter().any(|existing| existing == dir_token) {
            rule_dirs.push(dir_token.to_owned());
        }
    }
    if rule_dirs.len() != 1 {
        return Err(PortError::new(format!(
            "CMake target {target:?} has missing or conflicting /rule dispatch in CMakeFiles/Makefile2 at {}",
            abs_build.display()
        )));
    }
    let dir_token = &rule_dirs[0];
    if !verify_makefile2_rule_dispatch(mf2, dir_token) {
        return Err(PortError::new(format!(
            "CMake target {target:?} rule {dir_token}/rule does not dispatch CMakeFiles/Makefile2 {dir_token}/all"
        )));
    }
    if !verify_makefile2_all_dispatch(abs_build, mf2, dir_token) {
        return Err(PortError::new(format!(
            "CMake target {target:?} has no verifiable active build.make dispatch in CMakeFiles/Makefile2 at {}",
            abs_build.display()
        )));
    }
    let target_dir = resolve_build_artifact(abs_build, dir_token);
    Ok((dir_token.clone(), target_dir))
}

fn split_make_assignment(trimmed: &str) -> Option<(&str, &str)> {
    let eq_pos = trimmed.find('=')?;
    let before = trimmed[..eq_pos].trim_end_matches([':', '?', '+', '!']);
    let name = before.trim_matches(is_make_ascii_whitespace);
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some((
        name,
        trimmed[eq_pos + 1..].trim_matches(is_make_ascii_whitespace),
    ))
}

fn is_safe_makesilent_value(val: &str) -> bool {
    split_recipe_tokens(val).iter().all(|tok| {
        matches!(
            tok.as_str(),
            "-s" | "--silent" | "--quiet" | "--no-print-directory"
        )
    })
}

fn is_safe_make_override(var_name: &str, val: &str) -> bool {
    if var_name == "MAKE" {
        let tokens = split_recipe_tokens(val);
        return tokens.len() == 1 && recipe_is_recursive_make(&tokens);
    }
    is_safe_makesilent_value(val)
}

fn verify_makefile2_rule_dispatch(mf2: &Makefile2, dir_token: &str) -> bool {
    let rule_key = make_target_lookup_key(&format!("{dir_token}/rule"));
    let Some(lines) = mf2.recipes.get(&rule_key) else {
        return false;
    };
    let expected_all = format!("{dir_token}/all");
    let mut saw_expected = false;
    for recipe in lines {
        let tokens = split_recipe_tokens(recipe);
        if !recipe_is_recursive_make(&tokens) {
            if recipe_mentions_make_anywhere(&tokens) {
                return false;
            }
            continue;
        }
        let Some((manifest, goals)) = parse_recursive_make_invocation(&tokens, mf2.makesilent_safe)
        else {
            return false;
        };
        if !same_target_token(&manifest.replace('\\', "/"), "CMakeFiles/Makefile2") {
            return false;
        }
        if goals.len() != 1 || !same_target_token(&goals[0].replace('\\', "/"), &expected_all) {
            return false;
        }
        saw_expected = true;
    }
    saw_expected
}

fn recipe_is_recursive_make(tokens: &[String]) -> bool {
    let Some(first) = tokens.first() else {
        return false;
    };
    let stripped = first.trim_start_matches(['@', '+']);
    if matches!(stripped, "$(MAKE)" | "${MAKE}") {
        return true;
    }
    let base = stripped.rsplit(['/', '\\']).next().unwrap_or(stripped);
    let lower = base.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "make" | "make.exe" | "gmake" | "gmake.exe" | "mingw32-make" | "mingw32-make.exe"
    )
}

fn recipe_mentions_make_anywhere(tokens: &[String]) -> bool {
    tokens.iter().any(|tok| {
        let stripped = tok.trim_start_matches(['@', '-', '+']);
        matches!(stripped, "$(MAKE)" | "${MAKE}")
            || tok.contains("$(MAKE)")
            || tok.contains("${MAKE}")
    })
}

fn contains_make_recipe_shell_op(tok: &str) -> bool {
    matches!(tok, ";" | "&&" | "||" | "|" | "&" | ">" | ">>" | "<")
        || tok.contains([';', '|', '&', '>', '<', '`'])
}

fn parse_recursive_make_invocation(
    tokens: &[String],
    makesilent_safe: bool,
) -> Option<(String, Vec<String>)> {
    if !recipe_is_recursive_make(tokens) {
        return None;
    }
    let mut manifest: Option<String> = None;
    let mut goals = Vec::new();
    let mut idx = 1usize;
    while idx < tokens.len() {
        let tok = tokens[idx].as_str();
        if contains_make_recipe_shell_op(tok) {
            return None;
        }
        if tok == "-f" || tok == "--file" || tok == "--makefile" {
            let next = tokens.get(idx + 1)?;
            if manifest.is_some() || contains_make_recipe_shell_op(next) {
                return None;
            }
            manifest = Some(next.clone());
            idx += 2;
            continue;
        }
        if let Some(rest) = tok
            .strip_prefix("-f")
            .or_else(|| tok.strip_prefix("--file="))
            .or_else(|| tok.strip_prefix("--makefile="))
            && !rest.is_empty()
        {
            if manifest.is_some() {
                return None;
            }
            manifest = Some(rest.to_owned());
            idx += 1;
            continue;
        }
        if matches!(tok, "-s" | "--silent" | "--quiet" | "--no-print-directory") {
            idx += 1;
            continue;
        }
        if matches!(tok, "$(MAKESILENT)" | "${MAKESILENT}") {
            if !makesilent_safe {
                return None;
            }
            idx += 1;
            continue;
        }
        if tok.starts_with('-')
            || tok.starts_with("$(")
            || tok.starts_with("${")
            || tok.contains('=')
        {
            return None;
        }
        goals.push(tok.to_owned());
        idx += 1;
    }
    if goals.is_empty() {
        return None;
    }
    Some((manifest?, goals))
}

fn verify_makefile2_all_dispatch(abs_build: &Path, mf2: &Makefile2, dir_token: &str) -> bool {
    let all_key = make_target_lookup_key(&format!("{dir_token}/all"));
    let expected_build_make = format!("{dir_token}/build.make");
    let expected_build_goal = format!("{dir_token}/build");
    let expected_goal_prefix = format!("{dir_token}/");
    let Some(lines) = mf2.recipes.get(&all_key) else {
        return false;
    };
    let mut saw_build_goal = false;
    for recipe in lines {
        let tokens = split_recipe_tokens(recipe);
        if !recipe_is_recursive_make(&tokens) {
            if recipe_mentions_make_anywhere(&tokens) {
                return false;
            }
            continue;
        }
        let Some((manifest, goals)) = parse_recursive_make_invocation(&tokens, mf2.makesilent_safe)
        else {
            return false;
        };
        if !same_target_token(&manifest.replace('\\', "/"), &expected_build_make) {
            return false;
        }
        if goals.len() != 1 {
            return false;
        }
        let goal_norm = goals[0].replace('\\', "/");
        if same_target_token(&goal_norm, &expected_build_goal) {
            saw_build_goal = true;
        } else if !goal_norm.starts_with(&expected_goal_prefix) {
            return false;
        }
    }
    saw_build_goal && resolve_build_artifact(abs_build, &expected_build_make).is_file()
}

fn split_recipe_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                if let Some(esc) = chars.next() {
                    cur.push(esc);
                }
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '\\' {
            if let Some(esc) = chars.next() {
                cur.push(esc);
            }
        } else if matches!(ch, '"' | '\'') {
            quote = Some(ch);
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

fn verify_build_make_artifact(
    abs_build: &Path,
    target_dir: &Path,
    make_text: &str,
    target: &str,
    expected_abs: &Path,
) -> Result<(), PortError> {
    let build_marker = build_make_marker(abs_build, target_dir, target);
    let canon_build = canonical_key(abs_build);
    let mut phony_targets: Vec<String> = Vec::new();
    let mut recipe_targets: Vec<String> = Vec::new();
    let mut candidate_outputs: Vec<String> = Vec::new();
    let mut current_rule_targets: Vec<String> = Vec::new();

    for line in join_make_continuations(make_text) {
        if line.starts_with('\t') {
            for rule_target in &current_rule_targets {
                if !recipe_targets.contains(rule_target) {
                    recipe_targets.push(rule_target.clone());
                }
            }
            continue;
        }
        let trimmed = line.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(after_phony) = trimmed.strip_prefix(".PHONY")
            && let Some(rhs) = after_phony
                .trim_start_matches(is_make_ascii_whitespace)
                .strip_prefix(':')
        {
            phony_targets.extend(split_make_words(rhs));
            current_rule_targets.clear();
            continue;
        }
        if let Some((lhs, rhs)) = split_make_rule_header(&line) {
            let lhs_words = split_make_words(lhs);
            if lhs_words
                .iter()
                .any(|word| same_target_token(&word.replace('\\', "/"), &build_marker))
            {
                candidate_outputs.extend(split_make_words(rhs));
            }
            current_rule_targets = lhs_words;
        } else {
            current_rule_targets.clear();
        }
    }

    let concrete_outputs: Vec<String> = candidate_outputs
        .into_iter()
        .filter(|out| {
            !make_token_matches_any(abs_build, &canon_build, out, &phony_targets)
                && make_token_matches_any(abs_build, &canon_build, out, &recipe_targets)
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

fn split_make_rule_header(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'=' {
            return None;
        }
        if bytes[i] == b':' {
            let is_win_drive = i >= 1
                && bytes[i - 1].is_ascii_alphabetic()
                && (i == 1 || bytes[i - 2].is_ascii_whitespace())
                && bytes.get(i + 1).is_some_and(|b| matches!(b, b'/' | b'\\'));
            if is_win_drive {
                i += 1;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'=') {
                return None;
            }
            let rhs_start = if bytes.get(i + 1) == Some(&b':') {
                if bytes.get(i + 2) == Some(&b'=') {
                    return None;
                }
                i + 2
            } else {
                i + 1
            };
            let lhs = line[..i].trim_matches(is_make_ascii_whitespace);
            if lhs.is_empty() || MAKE_SPECIAL_TARGETS.contains(&lhs) {
                return None;
            }
            return Some((lhs, &line[rhs_start..]));
        }
        i += 1;
    }
    None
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

fn resolve_build_artifact(abs_build: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&abs_build.join(path))
    }
}

fn join_make_continuations(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for raw in text.lines() {
        let trimmed_cr = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(prefix) = trimmed_cr.strip_suffix('\\') {
            current.push_str(prefix);
            current.push(' ');
        } else {
            current.push_str(trimmed_cr);
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

pub(crate) fn is_make_ascii_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

fn split_make_words(rhs: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = rhs.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && chars
                .peek()
                .is_some_and(|next| is_make_ascii_whitespace(*next) || *next == '#')
        {
            if let Some(escaped) = chars.next() {
                cur.push(escaped);
            }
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

fn ninja_multi_config_manifest_path(
    abs_build: &Path,
    configuration: Option<&str>,
) -> Result<PathBuf, PortError> {
    if let Some(cfg) = configuration {
        let multi = abs_build.join(format!("build-{cfg}.ninja"));
        if multi.is_file() {
            return Ok(multi);
        }
        return Err(PortError::new(format!(
            "active Ninja Multi-Config generator is missing {} for configuration {cfg:?}",
            multi.display()
        )));
    }
    let single = abs_build.join("build.ninja");
    if single.is_file() {
        return Ok(single);
    }
    Err(PortError::new(format!(
        "active Ninja Multi-Config generator is missing {}",
        single.display()
    )))
}

fn verify_ninja_target(
    abs_build: &Path,
    ninja_path: &Path,
    target: &str,
    expected_abs: Option<&Path>,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    let edges = load_ninja_build_edges(abs_build, ninja_path)?;
    let has_edge = edges.iter().any(|edge| {
        !edge.rule.contains("_COMPILER__")
            && edge
                .outputs
                .iter()
                .any(|out| ninja_output_names_target(out, target, configuration))
    });
    if !has_edge {
        return Err(PortError::new(format!(
            "CMake target {target:?} is not defined in {}",
            ninja_path.display()
        )));
    }
    if let Some(expected_exe) = expected_abs {
        verify_ninja_artifact_edges(abs_build, &edges, target, expected_exe, configuration)?;
    }
    Ok(())
}

struct NinjaBuildEdge {
    outputs: Vec<String>,
    implicit_outputs: Vec<String>,
    rule: String,
    inputs: Vec<String>,
    implicit_inputs: Vec<String>,
    order_only_inputs: Vec<String>,
    has_depfile: bool,
}

fn load_ninja_build_edges(
    abs_build: &Path,
    ninja_path: &Path,
) -> Result<Vec<NinjaBuildEdge>, PortError> {
    const MAX_NINJA_FILES: usize = 4_096;
    let build_key = canonical_key(abs_build);
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    let initial_key = canonical_key(ninja_path);
    visited.insert(initial_key);
    queue.push_back(ninja_path.to_path_buf());
    let mut edges = Vec::new();
    while let Some(path) = queue.pop_front() {
        let text = fs::read_to_string(&path)
            .map_err(|err| PortError::new(format!("cannot read {}: {err}", path.display())))?;
        let includes = parse_ninja_manifest_into(&text, &mut edges);
        for inc in includes {
            let resolved = resolve_build_artifact(abs_build, &inc);
            let key = canonical_key(&resolved);
            if key.starts_with(&build_key) && resolved.is_file() && visited.insert(key) {
                if visited.len() > MAX_NINJA_FILES {
                    return Err(PortError::new(format!(
                        "Ninja build manifest include graph exceeds {MAX_NINJA_FILES} files; cannot verify build graph"
                    )));
                }
                queue.push_back(resolved);
            }
        }
    }
    Ok(edges)
}

fn parse_ninja_manifest_into(ninja_text: &str, edges: &mut Vec<NinjaBuildEdge>) -> Vec<String> {
    let mut includes = Vec::new();
    let mut lines = ninja_text.lines().peekable();
    let mut in_build_edge = false;
    while let Some(raw_line) = lines.next() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if in_build_edge && (line.starts_with(' ') || line.starts_with('\t')) {
            let trimmed = line.trim_start_matches([' ', '\t']);
            if let Some(rest) = trimmed.strip_prefix("DEP_FILE")
                && rest.trim_start_matches([' ', '\t']).starts_with('=')
                && let Some(last) = edges.last_mut()
            {
                last.has_depfile = true;
            }
            continue;
        }
        let is_build = line.starts_with("build ");
        let is_include = line.starts_with("include ") || line.starts_with("subninja ");
        if !is_build && !is_include {
            in_build_edge = false;
            continue;
        }
        let mut stmt = line.to_owned();
        while ends_with_unescaped_dollar(&stmt) {
            stmt.pop();
            let Some(next) = lines.next() else {
                break;
            };
            let next_clean = next
                .strip_suffix('\r')
                .unwrap_or(next)
                .trim_start_matches([' ', '\t']);
            stmt.push_str(next_clean);
        }
        if is_build {
            if let Some(edge) = parse_one_ninja_edge(&stmt) {
                edges.push(edge);
                in_build_edge = true;
            } else {
                in_build_edge = false;
            }
        } else {
            in_build_edge = false;
            if let Some(rest) = stmt
                .strip_prefix("include ")
                .or_else(|| stmt.strip_prefix("subninja "))
                && let Some(path) = split_ninja_words(rest).into_iter().next()
            {
                includes.push(path);
            }
        }
    }
    includes
}

fn ends_with_unescaped_dollar(line: &str) -> bool {
    let trailing_dollars = line.bytes().rev().take_while(|&b| b == b'$').count();
    trailing_dollars % 2 == 1
}

fn parse_one_ninja_edge(stmt: &str) -> Option<NinjaBuildEdge> {
    let rest = stmt.strip_prefix("build ")?;
    let (lhs, rhs) = split_first_unescaped(rest, ':')?;
    let (explicit_lhs, implicit_lhs) = split_first_unescaped(lhs, '|').unwrap_or((lhs, ""));
    let outputs = split_ninja_words(explicit_lhs);
    if outputs.is_empty() {
        return None;
    }
    let implicit_outputs = split_ninja_words(implicit_lhs);
    let (before_order, order_only_str) =
        split_first_unescaped_pair(rhs, '|', '|').unwrap_or((rhs, ""));
    let (explicit_rhs, implicit_rhs) =
        split_first_unescaped(before_order, '|').unwrap_or((before_order, ""));
    let mut rhs_words = split_ninja_words(explicit_rhs).into_iter();
    let rule = rhs_words.next()?;
    let inputs = rhs_words.collect();
    let implicit_inputs = split_ninja_words(implicit_rhs);
    let order_only_inputs = split_ninja_words(order_only_str);
    Some(NinjaBuildEdge {
        outputs,
        implicit_outputs,
        rule,
        inputs,
        implicit_inputs,
        order_only_inputs,
        has_depfile: false,
    })
}

fn split_first_unescaped_pair(input: &str, first: char, second: char) -> Option<(&str, &str)> {
    let mut iter = input.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if ch == '$' {
            iter.next();
        } else if ch == first
            && let Some(&(next_idx, next_ch)) = iter.peek()
            && next_ch == second
        {
            return Some((&input[..idx], &input[next_idx + next_ch.len_utf8()..]));
        }
    }
    None
}

fn split_first_unescaped(input: &str, needle: char) -> Option<(&str, &str)> {
    let mut iter = input.char_indices();
    while let Some((idx, ch)) = iter.next() {
        if ch == '$' {
            iter.next();
        } else if ch == needle {
            return Some((&input[..idx], &input[idx + ch.len_utf8()..]));
        }
    }
    None
}

fn split_ninja_words(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '$' {
            if let Some(escaped) = chars.next() {
                cur.push(escaped);
            }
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

fn ninja_output_names_target(out: &str, target: &str, configuration: Option<&str>) -> bool {
    let norm = out.replace('\\', "/");
    if same_target_token(&norm, target) || norm.ends_with(&format!("/{target}")) {
        return true;
    }
    if let Some(cfg) = configuration {
        let qualified = format!("{target}:{cfg}");
        if same_target_token(&norm, &qualified) {
            return true;
        }
    }
    false
}

fn same_target_token(actual: &str, expected: &str) -> bool {
    if cfg!(windows) {
        actual.eq_ignore_ascii_case(expected)
            || actual.eq_ignore_ascii_case(&format!("{expected}.exe"))
    } else {
        actual == expected
    }
}

fn verify_ninja_artifact_edges(
    abs_build: &Path,
    edges: &[NinjaBuildEdge],
    target: &str,
    expected_abs: &Path,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    const MAX_ALIAS_DEPTH: usize = 8;
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut visited = BTreeSet::new();
    visited.insert(ninja_node_key(target));
    queue.push_back((target.to_owned(), 0));
    if let Some(cfg) = configuration {
        let qualified = format!("{target}:{cfg}");
        let qkey = ninja_node_key(&qualified);
        if visited.insert(qkey) {
            queue.push_back((qualified, 0));
        }
    }
    let mut observed = BTreeSet::new();
    while let Some((node, depth)) = queue.pop_front() {
        for edge in edges {
            if edge.rule.contains("_COMPILER__") {
                continue;
            }
            if !edge
                .outputs
                .iter()
                .any(|out| ninja_edge_output_matches_node(out, &node))
            {
                continue;
            }
            if edge.rule == "phony" {
                for dep in &edge.inputs {
                    let dep_key = ninja_node_key(dep);
                    if depth < MAX_ALIAS_DEPTH && visited.insert(dep_key) {
                        queue.push_back((dep.clone(), depth + 1));
                    }
                }
            } else {
                for out in &edge.outputs {
                    if artifact_matches_abs(abs_build, out, expected_abs) {
                        return Ok(());
                    }
                    observed.insert(out.clone());
                }
            }
        }
    }
    if observed.is_empty() {
        return Err(PortError::new(format!(
            "CMake target {target:?} has no concrete Ninja producing rule matching mapped executable {}",
            expected_abs.display()
        )));
    }
    let list: Vec<String> = observed.into_iter().collect();
    Err(PortError::new(format!(
        "CMake target {target:?} produces {} instead of mapped executable {}",
        list.join(", "),
        expected_abs.display()
    )))
}

fn ninja_edge_output_matches_node(out: &str, node: &str) -> bool {
    let out_key = ninja_node_key(out);
    let node_key = ninja_node_key(node);
    if out_key == node_key {
        return true;
    }
    if cfg!(windows) && !out_key.starts_with("cfg:") && !node_key.starts_with("cfg:") {
        return out_key == format!("{node_key}.exe") || format!("{out_key}.exe") == node_key;
    }
    false
}

/// Computes Ninja's own lexical node identity, keeping relative nodes (`rel:...`), absolute
/// nodes (`abs:...`), and config-qualified targets (`cfg:...`) strictly disjoint so traversal
/// never merges an absolute path with a relative Ninja output.
fn ninja_node_key(raw: &str) -> String {
    let norm = if cfg!(windows) {
        raw.replace('\\', "/")
    } else {
        raw.to_owned()
    };
    if is_config_qualified_node(&norm) {
        let body = if cfg!(windows) {
            norm.to_ascii_lowercase()
        } else {
            norm
        };
        return format!("cfg:{body}");
    }
    let is_abs = norm.starts_with('/') || (cfg!(windows) && has_drive_prefix(&norm));
    let collapsed = ninja_canonicalize_lexical(&norm, is_abs);
    let body = if cfg!(windows) {
        collapsed.to_ascii_lowercase()
    } else {
        collapsed
    };
    if is_abs {
        format!("abs:{body}")
    } else {
        format!("rel:{body}")
    }
}

fn ninja_canonicalize_lexical(norm: &str, is_abs: bool) -> String {
    if is_abs {
        let (prefix, rest) = if has_drive_prefix(norm) {
            (&norm[..2], &norm[2..])
        } else {
            ("", norm)
        };
        let mut parts: Vec<&str> = Vec::new();
        for seg in rest.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        return format!("{prefix}/{}", parts.join("/"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in norm.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|&last| last != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

fn is_config_qualified_node(norm: &str) -> bool {
    norm.contains(':') && !Path::new(norm).is_absolute() && !has_drive_prefix(norm)
}

fn has_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn artifact_matches_abs(abs_build: &Path, raw_output: &str, expected_abs: &Path) -> bool {
    let out_path = Path::new(raw_output);
    let actual_abs = if out_path.is_absolute() {
        normalize(out_path)
    } else {
        normalize(&abs_build.join(out_path))
    };
    if paths_match_executable(&actual_abs, expected_abs) {
        return true;
    }
    let actual_key = canonical_key(&actual_abs);
    let expected_key = canonical_key(expected_abs);
    paths_match_executable(&actual_key, &expected_key)
}

fn paths_match_executable(actual: &Path, expected: &Path) -> bool {
    let a = actual.to_string_lossy().replace('\\', "/");
    let e = expected.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        a.eq_ignore_ascii_case(&e)
            || a.eq_ignore_ascii_case(&format!("{e}.exe"))
            || format!("{a}.exe").eq_ignore_ascii_case(&e)
    } else {
        a == e
    }
}

fn verify_cmake_cache_owner(abs_build: &Path, root_key: &Path) -> Result<(), PortError> {
    let cache_path = abs_build.join("CMakeCache.txt");
    if !cache_path.is_file() {
        return Ok(());
    }
    let text = fs::read_to_string(&cache_path)
        .map_err(|err| PortError::new(format!("cannot read CMakeCache.txt: {err}")))?;
    let Some(home_dir) = parse_cmake_home_dir(&text) else {
        return Ok(());
    };
    let home_key = canonical_key(Path::new(&home_dir));
    if home_key != root_key {
        return Err(PortError::new(format!(
            "CMakeCache.txt CMAKE_HOME_DIRECTORY ({home_dir}) does not match project root"
        )));
    }
    Ok(())
}

fn parse_cmake_home_dir(cache_text: &str) -> Option<String> {
    parse_cmake_cache_value(cache_text, "CMAKE_HOME_DIRECTORY")
}

fn parse_cmake_cache_value(cache_text: &str, key: &str) -> Option<String> {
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

/// Builds a `cmake --build <build_dir> [--config <cfg>] --target <target>` command.
pub(crate) fn build_command(
    cmake_program: &str,
    project_root: &Path,
    build_dir: &Path,
    configuration: Option<&str>,
    target: &str,
) -> Tool {
    let mut args = vec![
        Arg::Literal("--build".into()),
        Arg::Literal(build_dir.to_string_lossy().into_owned()),
    ];
    if let Some(cfg) = configuration {
        args.push(Arg::Literal("--config".into()));
        args.push(Arg::Literal(cfg.into()));
    }
    args.push(Arg::Literal("--target".into()));
    args.push(Arg::Literal(target.into()));
    Tool {
        name: "cmake-build".into(),
        kind: CheckKind::Test,
        command: CommandSpec::new(cmake_program, args, project_root, BUILD_TIMEOUT),
    }
}

/// Builds a filtered `ctest --test-dir <build_dir> [-C <cfg>] -R <regex> --show-only=json-v1`
/// inspection command so CTest itself reveals the exact plan including any fixture dependencies.
pub(crate) fn inspect_command(
    ctest_program: &str,
    project_root: &Path,
    build_dir: &Path,
    configuration: Option<&str>,
    anchored_regex: &str,
) -> Tool {
    let mut args = vec![
        Arg::Literal("--test-dir".into()),
        Arg::Literal(build_dir.to_string_lossy().into_owned()),
    ];
    if let Some(cfg) = configuration {
        args.push(Arg::Literal("-C".into()));
        args.push(Arg::Literal(cfg.into()));
    }
    args.extend([
        Arg::Literal("-R".into()),
        Arg::Literal(anchored_regex.into()),
        Arg::Literal("--show-only=json-v1".into()),
    ]);
    Tool {
        name: "ctest-inspect".into(),
        kind: CheckKind::Test,
        command: CommandSpec::new(ctest_program, args, project_root, INSPECT_TIMEOUT),
    }
}

/// Builds the finalized `ctest` invocation writing JUnit XML to `junit_path`.
pub(crate) fn run_command(
    ctest_program: &str,
    project_root: &Path,
    build_dir: &Path,
    configuration: Option<&str>,
    anchored_regex: &str,
    junit_path: &Path,
) -> Tool {
    let mut args = vec![
        Arg::Literal("--test-dir".into()),
        Arg::Literal(build_dir.to_string_lossy().into_owned()),
    ];
    if let Some(cfg) = configuration {
        args.push(Arg::Literal("-C".into()));
        args.push(Arg::Literal(cfg.into()));
    }
    args.extend([
        Arg::Literal("-R".into()),
        Arg::Literal(anchored_regex.into()),
        Arg::Literal("--output-on-failure".into()),
        Arg::Literal("--no-tests=error".into()),
        Arg::Literal(JUNIT_FLAG.into()),
        Arg::Literal(junit_path.to_string_lossy().into_owned()),
    ]);
    Tool {
        name: "ctest".into(),
        kind: CheckKind::Test,
        command: CommandSpec::new(ctest_program, args, project_root, RUN_TIMEOUT),
    }
}

/// Builds an anchored exact alternation regex `^(name1|name2)$` with every metacharacter escaped.
pub(crate) fn anchored_exact_regex(names: &[String]) -> String {
    let escaped: Vec<String> = names.iter().map(|name| escape_regex(name)).collect();
    format!("^({})$", escaped.join("|"))
}

/// Decodes an anchored exact alternation regex produced by [`anchored_exact_regex`] back into the
/// exact list of unescaped test names.
pub(crate) fn parse_anchored_exact_regex(pattern: &str) -> Option<Vec<String>> {
    let inner = pattern
        .strip_prefix("^(")
        .and_then(|p| p.strip_suffix(")$"))?;
    if inner.is_empty() {
        return None;
    }
    let names: Vec<String> = split_unescaped_alternates(inner)
        .into_iter()
        .map(|alt| unescape_regex_literal(&alt))
        .collect();
    (!names.is_empty() && names.iter().all(|name| !name.is_empty())).then_some(names)
}

/// Deduplicates non-empty selected CTest target names in stable order.
pub(crate) fn deduplicate_targets(targets: &[String]) -> Result<Vec<String>, PortError> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for target in targets {
        if !target.is_empty() && seen.insert(target.clone()) {
            out.push(target.clone());
        }
    }
    if out.is_empty() {
        return Err(PortError::new("no ctest targets selected"));
    }
    Ok(out)
}

#[derive(Default)]
struct PostBuildVerificationCache {
    generator: Option<ActiveGenerator>,
    makefile2: Option<Makefile2>,
    ninja_snapshots: HashMap<(PathBuf, Option<String>), NinjaSnapshot>,
}

struct NinjaSnapshot {
    ninja_path: PathBuf,
    edges: Vec<NinjaBuildEdge>,
    producers: HashMap<String, Vec<usize>>,
    deps: Option<HashMap<String, NinjaDepRecord>>,
    symlink_presence: Option<SymlinkPresence>,
}

#[derive(Debug, Clone, Copy)]
struct SymlinkPresence {
    has_dir_symlink: bool,
    has_file_symlink: bool,
    scan_incomplete: bool,
}

impl PostBuildVerificationCache {
    fn generator(&mut self, abs_build: &Path) -> Result<ActiveGenerator, PortError> {
        if let Some(active) = self.generator {
            return Ok(active);
        }
        let active = read_active_generator(abs_build)?;
        self.generator = Some(active);
        Ok(active)
    }

    fn makefile2(&mut self, abs_build: &Path) -> Result<&Makefile2, PortError> {
        if self.makefile2.is_none() {
            self.makefile2 = Some(parse_makefile2(abs_build)?);
        }
        self.makefile2
            .as_ref()
            .ok_or_else(|| PortError::new("failed to cache CMakeFiles/Makefile2"))
    }

    fn ninja_snapshot(
        &mut self,
        abs_build: &Path,
        configuration: Option<&str>,
    ) -> Result<&mut NinjaSnapshot, PortError> {
        let key = (canonical_key(abs_build), configuration.map(str::to_owned));
        if !self.ninja_snapshots.contains_key(&key) {
            let ninja_path = match self.generator(abs_build)? {
                ActiveGenerator::Ninja => {
                    let path = abs_build.join("build.ninja");
                    if !path.is_file() {
                        return Err(PortError::new(format!(
                            "active Ninja generator is missing {}; cannot verify build graph",
                            path.display()
                        )));
                    }
                    path
                }
                ActiveGenerator::NinjaMultiConfig => {
                    ninja_multi_config_manifest_path(abs_build, configuration)?
                }
                ActiveGenerator::UnixMakefiles => {
                    return Err(PortError::new(
                        "unexpected Ninja snapshot request for Unix Makefiles build",
                    ));
                }
            };
            let edges = load_ninja_build_edges(abs_build, &ninja_path)?;
            let mut producers: HashMap<String, Vec<usize>> = HashMap::new();
            for (idx, edge) in edges.iter().enumerate() {
                for out in edge.outputs.iter().chain(&edge.implicit_outputs) {
                    producers.entry(ninja_node_key(out)).or_default().push(idx);
                }
            }
            self.ninja_snapshots.insert(
                key.clone(),
                NinjaSnapshot {
                    ninja_path,
                    edges,
                    producers,
                    deps: None,
                    symlink_presence: None,
                },
            );
        }
        self.ninja_snapshots
            .get_mut(&key)
            .ok_or_else(|| PortError::new("failed to cache Ninja build snapshot"))
    }
}

fn verify_configured_build_target_abs_cached(
    abs_build: &Path,
    target: &str,
    expected_abs: Option<&Path>,
    configuration: Option<&str>,
    cache: &mut PostBuildVerificationCache,
) -> Result<(), PortError> {
    if !is_safe_build_target(target) {
        return Err(PortError::new(format!(
            "CMake target {target:?} is a housekeeping rule or intermediate artifact, not a buildable project target"
        )));
    }
    match cache.generator(abs_build)? {
        ActiveGenerator::UnixMakefiles => {
            let mf2 = cache.makefile2(abs_build)?;
            let (_, target_dir) = resolve_makefile2_target_dir(abs_build, mf2, target)?;
            if let Some(expected_exe) = expected_abs {
                let build_make = target_dir.join("build.make");
                if !build_make.is_file() {
                    return Err(PortError::new(format!(
                        "missing {} for CMake target {target:?}; cannot verify mapped executable {}",
                        build_make.display(),
                        expected_exe.display()
                    )));
                }
                let make_text = fs::read_to_string(&build_make).map_err(|err| {
                    PortError::new(format!("cannot read {}: {err}", build_make.display()))
                })?;
                verify_build_make_artifact(
                    abs_build,
                    &target_dir,
                    &make_text,
                    target,
                    expected_exe,
                )?;
            }
            Ok(())
        }
        ActiveGenerator::Ninja | ActiveGenerator::NinjaMultiConfig => {
            let active_cfg = match cache.generator(abs_build)? {
                ActiveGenerator::NinjaMultiConfig => configuration,
                _ => None,
            };
            let snap = cache.ninja_snapshot(abs_build, active_cfg)?;
            let has_edge = snap.edges.iter().any(|edge| {
                !edge.rule.contains("_COMPILER__")
                    && edge
                        .outputs
                        .iter()
                        .any(|out| ninja_output_names_target(out, target, active_cfg))
            });
            if !has_edge {
                return Err(PortError::new(format!(
                    "CMake target {target:?} is not defined in {}",
                    snap.ninja_path.display()
                )));
            }
            if let Some(expected_exe) = expected_abs {
                verify_ninja_artifact_edges(
                    abs_build,
                    &snap.edges,
                    target,
                    expected_exe,
                    active_cfg,
                )?;
            }
            Ok(())
        }
    }
}

/// Verifies every selected test is present in the filtered CTest plan with a non-empty command,
/// proves the mapped build target produces the registered executable (both when `executable` is
/// explicitly configured and when omitted), verifies the built executable and active compilation
/// graph are not stale relative to any matched changed input file at full filesystem timestamp
/// precision, and ensures CTest's filtered plan adds no unmapped extra tests (such as
/// `FIXTURES_REQUIRED` setup or cleanup tests not covered by `[[cpp.test]]`).
pub(crate) fn verify_registrations(
    project_root: &Path,
    abs_build: &Path,
    cfg: &CppConfig,
    configuration: Option<&str>,
    targets: &[String],
    planned: &[RegisteredTest],
    matched_inputs: &BTreeMap<String, Vec<PathBuf>>,
) -> Result<Vec<String>, PortError> {
    let unique = deduplicate_targets(targets)?;
    let allowed: BTreeSet<&str> = unique.iter().map(String::as_str).collect();
    let extras: Vec<&str> = planned
        .iter()
        .map(|entry| entry.name.as_str())
        .filter(|name| !allowed.contains(name))
        .collect();
    if !extras.is_empty() {
        return Err(PortError::new(format!(
            "ctest filtered plan includes unmapped test(s) or fixture dependencies: {}",
            extras.join(", ")
        )));
    }
    let mut cache = PostBuildVerificationCache::default();
    let mut verified_omitted_targets: BTreeSet<(String, PathBuf)> = BTreeSet::new();
    let mut freshness_groups: BTreeMap<(String, PathBuf), (PathBuf, String, BTreeSet<PathBuf>)> =
        BTreeMap::new();
    for name in &unique {
        let reg = find_unique_registration(planned, name)?;
        let exe = reg
            .command
            .first()
            .filter(|cmd| !cmd.trim().is_empty())
            .ok_or_else(|| {
                PortError::new(format!(
                    "ctest registration {name:?} has no executable command"
                ))
            })?;
        let mapping = mapping_for_test_name(cfg, name)?;
        let verified_exe = if let Some(expected_rel) = mapping.executable.as_deref() {
            verify_executable_path(
                project_root,
                abs_build,
                reg.working_directory.as_deref(),
                name,
                exe,
                expected_rel,
            )?
        } else {
            let candidate_abs = resolve_registered_artifact(
                abs_build,
                reg.working_directory.as_deref(),
                name,
                &mapping.target,
                exe,
            )?;
            let pair_key = (mapping.target.clone(), canonical_key(&candidate_abs));
            if verified_omitted_targets.insert(pair_key) {
                verify_configured_build_target_abs_cached(
                    abs_build,
                    &mapping.target,
                    Some(&candidate_abs),
                    configuration,
                    &mut cache,
                )?;
            }
            candidate_abs
        };
        if let Some(inputs) = matched_inputs.get(name)
            && !inputs.is_empty()
        {
            let group_key = (mapping.target.clone(), canonical_key(&verified_exe));
            let entry = freshness_groups
                .entry(group_key)
                .or_insert_with(|| (verified_exe.clone(), name.clone(), BTreeSet::new()));
            entry.2.extend(inputs.iter().cloned());
        }
    }
    for ((target, _), (verified_exe, rep_name, inputs_set)) in freshness_groups {
        let inputs: Vec<PathBuf> = inputs_set.into_iter().collect();
        let req = FreshnessCheck {
            project_root,
            abs_build,
            target: &target,
            configuration,
            name: &rep_name,
            exe_path: &verified_exe,
            matched_inputs: &inputs,
        };
        verify_post_build_freshness_cached(&req, &mut cache)?;
    }
    Ok(unique)
}

struct FreshnessCheck<'a> {
    project_root: &'a Path,
    abs_build: &'a Path,
    target: &'a str,
    configuration: Option<&'a str>,
    name: &'a str,
    exe_path: &'a Path,
    matched_inputs: &'a [PathBuf],
}

fn verify_post_build_freshness_cached(
    req: &FreshnessCheck<'_>,
    cache: &mut PostBuildVerificationCache,
) -> Result<(), PortError> {
    if req.matched_inputs.is_empty() {
        return Ok(());
    }
    let resolved_exe = resolve_existing_executable(req.exe_path).ok_or_else(|| {
        PortError::new(format!(
            "built executable {} for ctest {:?} does not exist after build",
            req.exe_path.display(),
            req.name
        ))
    })?;
    match cache.generator(req.abs_build)? {
        ActiveGenerator::UnixMakefiles => {
            let mf2 = cache.makefile2(req.abs_build)?;
            verify_unix_makefiles_freshness(
                req.abs_build,
                mf2,
                req.target,
                req.name,
                &resolved_exe,
                req.matched_inputs,
            )
        }
        ActiveGenerator::Ninja => verify_ninja_freshness(req, None, &resolved_exe, cache),
        ActiveGenerator::NinjaMultiConfig => {
            verify_ninja_freshness(req, req.configuration, &resolved_exe, cache)
        }
    }
}

struct NinjaDepRecord {
    valid: bool,
    raw_deps: Vec<String>,
}

fn verify_ninja_freshness(
    req: &FreshnessCheck<'_>,
    configuration: Option<&str>,
    resolved_exe: &Path,
    cache: &mut PostBuildVerificationCache,
) -> Result<(), PortError> {
    let project_root = req.project_root;
    let abs_build = req.abs_build;
    let target = req.target;
    let name = req.name;
    let matched_inputs = req.matched_inputs;
    const MAX_ACTIVE_EDGES: usize = 16_384;
    let exe_mtime = fs::metadata(resolved_exe)
        .and_then(|meta| meta.modified())
        .map_err(|err| {
            PortError::new(format!(
                "cannot read timestamp of built executable {} for ctest {name:?}: {err}",
                resolved_exe.display()
            ))
        })?;
    let snap = cache.ninja_snapshot(abs_build, configuration)?;

    let mut queue: VecDeque<String> = VecDeque::new();
    let mut visited_nodes: BTreeSet<String> = BTreeSet::new();
    let mut enqueue = |key: String| {
        if visited_nodes.insert(key.clone()) {
            queue.push_back(key);
        }
    };
    enqueue(ninja_node_key(target));
    if let Some(cfg) = configuration {
        enqueue(ninja_node_key(&format!("{target}:{cfg}")));
    }
    for edge in &snap.edges {
        if edge.rule == "phony" {
            continue;
        }
        for out in edge.outputs.iter().chain(&edge.implicit_outputs) {
            if artifact_matches_abs(abs_build, out, resolved_exe) {
                enqueue(ninja_node_key(out));
            }
        }
    }

    let mut active_edge_set: BTreeSet<usize> = BTreeSet::new();
    while let Some(node_key) = queue.pop_front() {
        let Some(edge_indices) = snap.producers.get(&node_key) else {
            continue;
        };
        for &ei in edge_indices {
            if !active_edge_set.insert(ei) {
                continue;
            }
            if active_edge_set.len() > MAX_ACTIVE_EDGES {
                return Err(PortError::new(format!(
                    "Ninja dependency graph for ctest {name:?} exceeds {MAX_ACTIVE_EDGES} edges; cannot prove freshness"
                )));
            }
            let edge = &snap.edges[ei];
            for inp in edge
                .inputs
                .iter()
                .chain(&edge.implicit_inputs)
                .chain(&edge.order_only_inputs)
            {
                let key = ninja_node_key(inp);
                if visited_nodes.insert(key.clone()) {
                    queue.push_back(key);
                }
            }
        }
    }

    let active_edges: Vec<usize> = active_edge_set.into_iter().collect();
    let needs_dep_query = active_edges
        .iter()
        .any(|&ei| snap.edges[ei].rule != "phony" && snap.edges[ei].has_depfile);
    if needs_dep_query && snap.deps.is_none() {
        snap.deps = Some(query_ninja_deps(abs_build, &snap.ninja_path)?);
    }

    let mut edge_dep_keys: HashMap<usize, BTreeSet<PathBuf>> = HashMap::new();
    let mut data_flow_consumers: HashMap<String, Vec<usize>> = HashMap::new();
    for &ei in &active_edges {
        let edge = &snap.edges[ei];
        for inp in edge.inputs.iter().chain(&edge.implicit_inputs) {
            data_flow_consumers
                .entry(ninja_node_key(inp))
                .or_default()
                .push(ei);
        }
        if edge.rule == "phony" {
            continue;
        }
        let mut deps = BTreeSet::new();
        for inp in edge.inputs.iter().chain(&edge.implicit_inputs) {
            deps.insert(resolve_ninja_dep_path(abs_build, inp)?);
        }
        if edge.has_depfile {
            let primary_key = ninja_node_key(&edge.outputs[0]);
            let Some(record) = snap.deps.as_ref().and_then(|map| map.get(&primary_key)) else {
                return Err(PortError::new(format!(
                    "Ninja dependency record for {} (ctest {name:?}) is missing after build; cannot prove freshness",
                    edge.outputs[0]
                )));
            };
            if !record.valid {
                return Err(PortError::new(format!(
                    "Ninja dependency record for {} (ctest {name:?}) is stale after build; cannot prove freshness",
                    edge.outputs[0]
                )));
            }
            for raw_dep in &record.raw_deps {
                deps.insert(resolve_ninja_depfile_entry(abs_build, raw_dep)?);
            }
        }
        edge_dep_keys.insert(ei, deps);
    }

    let mut required_artifacts: Vec<(usize, PathBuf, SystemTime)> = Vec::new();
    for &ei in &active_edges {
        let edge = &snap.edges[ei];
        if edge.rule == "phony" || !is_required_ninja_artifact_edge(abs_build, edge, resolved_exe) {
            continue;
        }
        for out in &edge.outputs {
            let out_path = resolve_build_artifact(abs_build, out);
            let existing = resolve_existing_executable(&out_path).ok_or_else(|| {
                PortError::new(format!(
                    "built artifact {} for ctest {name:?} is missing after build",
                    out_path.display()
                ))
            })?;
            let mtime = fs::metadata(&existing)
                .and_then(|meta| meta.modified())
                .map_err(|err| {
                    PortError::new(format!(
                        "cannot read timestamp of built artifact {} for ctest {name:?}: {err}",
                        existing.display()
                    ))
                })?;
            required_artifacts.push((ei, existing, mtime));
        }
    }

    let mut external_dir_symlink_cache: HashMap<PathBuf, bool> = HashMap::new();
    for input in matched_inputs {
        let Ok(input_mtime) = fs::metadata(input).and_then(|meta| meta.modified()) else {
            continue;
        };
        let input_key = canonical_key(input);
        let mut matched_any_edge = false;
        {
            let ctx = NinjaFreshnessCtx {
                abs_build,
                edges: &snap.edges,
                data_flow_consumers: &data_flow_consumers,
                resolved_exe,
                exe_mtime,
                name,
            };
            for &ei in &active_edges {
                if !edge_dep_keys
                    .get(&ei)
                    .is_some_and(|deps| deps.contains(&input_key))
                {
                    continue;
                }
                matched_any_edge = true;
                verify_ninja_edge_and_consumers_fresh(&ctx, ei, input, input_mtime)?;
            }
        }
        // Per-compilation trust check: never let one fresh object certify an older object whose
        // Ninja dep record lacks compiler depfile tracking or may have collapsed a symlink path.
        for &(ei, ref artifact_path, artifact_mtime) in &required_artifacts {
            if input_mtime <= artifact_mtime {
                continue;
            }
            if edge_dep_keys
                .get(&ei)
                .is_some_and(|deps| deps.contains(&input_key))
            {
                continue;
            }
            let edge = &snap.edges[ei];
            if !edge.has_depfile && !edge.rule.contains("_COMPILER__") {
                continue;
            }
            if !edge.has_depfile {
                return Err(PortError::new(format!(
                    "built artifact {} for ctest {name:?} lacks compiler dependency tracking and predates changed input {}; cannot prove freshness",
                    artifact_path.display(),
                    input.display()
                )));
            }
            let primary_key = ninja_node_key(&edge.outputs[0]);
            let Some(record) = snap.deps.as_ref().and_then(|map| map.get(&primary_key)) else {
                return Err(PortError::new(format!(
                    "Ninja dependency record for {} (ctest {name:?}) is missing after build; cannot prove freshness",
                    edge.outputs[0]
                )));
            };
            let presence = *snap
                .symlink_presence
                .get_or_insert_with(|| scan_project_symlinks(project_root, abs_build));
            if ninja_collapsed_dep_may_hide_input(
                project_root,
                abs_build,
                record,
                input,
                presence,
                &mut external_dir_symlink_cache,
            ) {
                return Err(PortError::new(format!(
                    "built artifact {} for ctest {name:?} predates changed input {}; Ninja dependency record collapses paths across symlinks so freshness cannot be proved",
                    artifact_path.display(),
                    input.display()
                )));
            }
        }
        if !matched_any_edge {
            if input_mtime > exe_mtime {
                return Err(PortError::new(format!(
                    "built executable {} for ctest {name:?} predates changed input {}; cannot prove freshness",
                    resolved_exe.display(),
                    input.display()
                )));
            }
            for &(_, ref artifact_path, artifact_mtime) in &required_artifacts {
                if input_mtime > artifact_mtime {
                    return Err(PortError::new(format!(
                        "built artifact {} for ctest {name:?} predates changed input {}; cannot prove freshness because Ninja dependency tracking does not cover the changed input",
                        artifact_path.display(),
                        input.display()
                    )));
                }
            }
            let ctx = NinjaFreshnessCtx {
                abs_build,
                edges: &snap.edges,
                data_flow_consumers: &data_flow_consumers,
                resolved_exe,
                exe_mtime,
                name,
            };
            for &(ei, _, artifact_mtime) in &required_artifacts {
                verify_ninja_downstream_fresh(&ctx, ei, artifact_mtime, input)?;
            }
        }
    }
    Ok(())
}

fn resolve_ninja_depfile_entry(abs_build: &Path, raw: &str) -> Result<PathBuf, PortError> {
    let path = Path::new(raw);
    let candidate = if path.is_absolute() || has_drive_prefix(raw) {
        path.to_path_buf()
    } else {
        abs_build.join(path)
    };
    if let Ok(canon) = dunce::canonicalize(&candidate) {
        return Ok(canonical_key_from_canonical(canon));
    }
    Err(PortError::new(format!(
        "Ninja dependency path {raw:?} does not resolve on disk against {}; cannot prove freshness",
        abs_build.display()
    )))
}

fn scan_project_symlinks(project_root: &Path, abs_build: &Path) -> SymlinkPresence {
    const MAX_SCAN_ENTRIES: usize = 16_384;
    let mut state = SymlinkPresence {
        has_dir_symlink: false,
        has_file_symlink: false,
        scan_incomplete: false,
    };
    let mut visited = 0usize;
    let mut stack = vec![project_root.to_path_buf()];
    let root_key = canonical_key(project_root);
    let build_key = canonical_key(abs_build);
    if !build_key.starts_with(&root_key) {
        stack.push(abs_build.to_path_buf());
    }
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            state.scan_incomplete = true;
            return state;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                state.scan_incomplete = true;
                return state;
            };
            visited += 1;
            if visited > MAX_SCAN_ENTRIES {
                state.scan_incomplete = true;
                return state;
            }
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                state.scan_incomplete = true;
                return state;
            };
            if ft.is_symlink() {
                match fs::metadata(entry.path()) {
                    Ok(meta) if meta.is_dir() => state.has_dir_symlink = true,
                    Ok(_) => state.has_file_symlink = true,
                    Err(_) => {
                        state.has_dir_symlink = true;
                        state.has_file_symlink = true;
                    }
                }
            } else if ft.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    state
}

fn ninja_collapsed_dep_may_hide_input(
    project_root: &Path,
    abs_build: &Path,
    record: &NinjaDepRecord,
    input: &Path,
    presence: SymlinkPresence,
    external_dir_cache: &mut HashMap<PathBuf, bool>,
) -> bool {
    if presence.scan_incomplete {
        return true;
    }
    if presence.has_dir_symlink && presence.has_file_symlink {
        return true;
    }
    let Some(input_name) = input.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    let matching_deps: Vec<&str> = record
        .raw_deps
        .iter()
        .map(String::as_str)
        .filter(|raw| {
            Path::new(raw)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(input_name))
        })
        .collect();
    if matching_deps.is_empty() {
        return false;
    }
    if presence.has_dir_symlink {
        return true;
    }
    let root_key = canonical_key(project_root);
    let build_key = canonical_key(abs_build);
    for raw_dep in matching_deps {
        let dep_path = if Path::new(raw_dep).is_absolute() || has_drive_prefix(raw_dep) {
            PathBuf::from(raw_dep)
        } else {
            abs_build.join(raw_dep)
        };
        let dep_key = canonical_key(&dep_path);
        if dep_key.starts_with(&root_key) || dep_key.starts_with(&build_key) {
            continue;
        }
        let Some(parent) = dep_path.parent() else {
            continue;
        };
        if is_os_system_dir(parent) {
            continue;
        }
        let parent_key = canonical_key(parent);
        let has_ext_symlink = *external_dir_cache
            .entry(parent_key)
            .or_insert_with(|| dir_tree_contains_symlink(parent));
        if has_ext_symlink {
            return true;
        }
    }
    false
}

fn is_os_system_dir(dir: &Path) -> bool {
    let norm = dir.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        let lower = norm.to_ascii_lowercase();
        lower.starts_with("c:/windows/")
            || lower.starts_with("c:/program files/")
            || lower.starts_with("c:/program files (x86)/")
    } else {
        norm == "/usr"
            || norm.starts_with("/usr/")
            || norm == "/Library"
            || norm.starts_with("/Library/")
            || norm == "/System"
            || norm.starts_with("/System/")
            || norm == "/opt/homebrew"
            || norm.starts_with("/opt/homebrew/")
            || norm == "/lib"
            || norm.starts_with("/lib/")
    }
}

fn dir_tree_contains_symlink(root: &Path) -> bool {
    const MAX_EXT_ENTRIES: usize = 2_048;
    let mut visited = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            return true;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return true;
            };
            visited += 1;
            if visited > MAX_EXT_ENTRIES {
                return true;
            }
            let Ok(ft) = entry.file_type() else {
                return true;
            };
            if ft.is_symlink() {
                return true;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    false
}

struct NinjaFreshnessCtx<'a> {
    abs_build: &'a Path,
    edges: &'a [NinjaBuildEdge],
    data_flow_consumers: &'a HashMap<String, Vec<usize>>,
    resolved_exe: &'a Path,
    exe_mtime: SystemTime,
    name: &'a str,
}

fn is_required_ninja_artifact_edge(
    abs_build: &Path,
    edge: &NinjaBuildEdge,
    resolved_exe: &Path,
) -> bool {
    edge.has_depfile
        || edge.rule.contains("_COMPILER__")
        || edge.rule.contains("_LINKER__")
        || edge.rule.contains("_ARCHIVE")
        || edge
            .outputs
            .iter()
            .any(|out| artifact_matches_abs(abs_build, out, resolved_exe))
}

fn verify_ninja_edge_and_consumers_fresh(
    ctx: &NinjaFreshnessCtx<'_>,
    ei: usize,
    input: &Path,
    input_mtime: SystemTime,
) -> Result<(), PortError> {
    let edge = &ctx.edges[ei];
    let mut latest_out_mtime: Option<SystemTime> = None;
    for out in &edge.outputs {
        let out_path = resolve_build_artifact(ctx.abs_build, out);
        let existing = resolve_existing_executable(&out_path).ok_or_else(|| {
            PortError::new(format!(
                "built artifact {} for ctest {:?} predates changed input {}; artifact is missing after build",
                out_path.display(),
                ctx.name,
                input.display()
            ))
        })?;
        let out_mtime = fs::metadata(&existing)
            .and_then(|meta| meta.modified())
            .map_err(|err| {
                PortError::new(format!(
                    "cannot read timestamp of built artifact {} for ctest {:?}: {err}",
                    existing.display(),
                    ctx.name
                ))
            })?;
        if input_mtime > out_mtime {
            return Err(PortError::new(format!(
                "built artifact {} for ctest {:?} predates changed input {}; rebuild did not refresh the artifact",
                existing.display(),
                ctx.name,
                input.display()
            )));
        }
        latest_out_mtime = Some(latest_out_mtime.map_or(out_mtime, |prev| prev.max(out_mtime)));
    }
    if let Some(out_mtime) = latest_out_mtime {
        verify_ninja_downstream_fresh(ctx, ei, out_mtime, input)?;
    }
    Ok(())
}

fn verify_ninja_downstream_fresh(
    ctx: &NinjaFreshnessCtx<'_>,
    start_edge: usize,
    start_mtime: SystemTime,
    input: &Path,
) -> Result<(), PortError> {
    let mut queue: VecDeque<(usize, SystemTime)> = VecDeque::new();
    let mut best_seen: HashMap<usize, SystemTime> = HashMap::new();
    queue.push_back((start_edge, start_mtime));
    best_seen.insert(start_edge, start_mtime);
    while let Some((producer_idx, producer_mtime)) = queue.pop_front() {
        let producer = &ctx.edges[producer_idx];
        for out in producer.outputs.iter().chain(&producer.implicit_outputs) {
            let out_key = ninja_node_key(out);
            let Some(consumers) = ctx.data_flow_consumers.get(&out_key) else {
                continue;
            };
            for &consumer_idx in consumers {
                let consumer = &ctx.edges[consumer_idx];
                if consumer.rule == "phony" {
                    let should_visit = best_seen
                        .get(&consumer_idx)
                        .is_none_or(|prev| producer_mtime > *prev);
                    if should_visit {
                        best_seen.insert(consumer_idx, producer_mtime);
                        queue.push_back((consumer_idx, producer_mtime));
                    }
                    continue;
                }
                let mut consumer_max: Option<SystemTime> = None;
                for c_out in &consumer.outputs {
                    if artifact_matches_abs(ctx.abs_build, c_out, ctx.resolved_exe) {
                        if producer_mtime > ctx.exe_mtime {
                            return Err(PortError::new(format!(
                                "built executable {} for ctest {:?} predates changed input {}; rebuild did not relink the binary",
                                ctx.resolved_exe.display(),
                                ctx.name,
                                input.display()
                            )));
                        }
                        consumer_max = Some(
                            consumer_max.map_or(ctx.exe_mtime, |prev| prev.max(ctx.exe_mtime)),
                        );
                        continue;
                    }
                    let c_path = resolve_build_artifact(ctx.abs_build, c_out);
                    let existing = resolve_existing_executable(&c_path).ok_or_else(|| {
                        PortError::new(format!(
                            "built artifact {} for ctest {:?} predates changed input {}; artifact is missing after build",
                            c_path.display(),
                            ctx.name,
                            input.display()
                        ))
                    })?;
                    let c_mtime = fs::metadata(&existing)
                        .and_then(|meta| meta.modified())
                        .map_err(|err| {
                            PortError::new(format!(
                                "cannot read timestamp of built artifact {} for ctest {:?}: {err}",
                                existing.display(),
                                ctx.name
                            ))
                        })?;
                    if producer_mtime > c_mtime {
                        return Err(PortError::new(format!(
                            "built artifact {} for ctest {:?} predates changed input {}; rebuild did not refresh the artifact",
                            existing.display(),
                            ctx.name,
                            input.display()
                        )));
                    }
                    consumer_max = Some(consumer_max.map_or(c_mtime, |prev| prev.max(c_mtime)));
                }
                if let Some(c_mtime) = consumer_max {
                    let should_visit = best_seen
                        .get(&consumer_idx)
                        .is_none_or(|prev| c_mtime > *prev);
                    if should_visit {
                        best_seen.insert(consumer_idx, c_mtime);
                        queue.push_back((consumer_idx, c_mtime));
                    }
                }
            }
        }
    }
    Ok(())
}

fn query_ninja_deps(
    abs_build: &Path,
    ninja_path: &Path,
) -> Result<HashMap<String, NinjaDepRecord>, PortError> {
    let ninja_program = resolve_ninja_program(abs_build);
    let mut args = vec![
        Arg::Literal("-C".into()),
        Arg::Literal(abs_build.to_string_lossy().into_owned()),
    ];
    if let Some(file_name) = ninja_path.file_name().and_then(|n| n.to_str())
        && file_name != "build.ninja"
    {
        args.push(Arg::Literal("-f".into()));
        args.push(Arg::Literal(file_name.to_owned()));
    }
    args.push(Arg::Literal("-t".into()));
    args.push(Arg::Literal("deps".into()));
    let spec = CommandSpec::new(ninja_program, args, abs_build, INSPECT_TIMEOUT);
    let output = ProcessRunner.run(&spec, &[]).map_err(|err| {
        PortError::new(format!(
            "cannot query Ninja dependencies in {}: {err}",
            abs_build.display()
        ))
    })?;
    if output.timed_out || output.output_incomplete || output.exit_code != Some(0) {
        return Err(PortError::new(format!(
            "ninja -t deps failed or returned incomplete output in {}; cannot prove freshness",
            abs_build.display()
        )));
    }
    Ok(parse_ninja_deps_output(&output.stdout))
}

fn resolve_ninja_program(abs_build: &Path) -> String {
    if let Ok(cache_text) = fs::read_to_string(abs_build.join("CMakeCache.txt"))
        && let Some(prog) = parse_cmake_cache_value(&cache_text, "CMAKE_MAKE_PROGRAM")
        && !prog.is_empty()
        && Path::new(&prog).is_file()
    {
        return prog;
    }
    "ninja".into()
}

fn parse_ninja_deps_output(stdout: &str) -> HashMap<String, NinjaDepRecord> {
    let mut records: HashMap<String, NinjaDepRecord> = HashMap::new();
    let mut current_key: Option<String> = None;
    for raw_line in stdout.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            current_key = None;
            continue;
        }
        if let Some(dep_path) = line.strip_prefix("    ") {
            if let Some(ref key) = current_key
                && let Some(rec) = records.get_mut(key)
            {
                rec.raw_deps.push(dep_path.to_owned());
            }
            continue;
        }
        if let Some((target_raw, meta)) = line.split_once(": #deps ") {
            let key = ninja_node_key(target_raw);
            let valid = meta.trim_end().ends_with("(VALID)");
            records.insert(
                key.clone(),
                NinjaDepRecord {
                    valid,
                    raw_deps: Vec::new(),
                },
            );
            current_key = Some(key);
        } else {
            current_key = None;
        }
    }
    records
}

fn resolve_ninja_dep_path(abs_build: &Path, raw: &str) -> Result<PathBuf, PortError> {
    let path = Path::new(raw);
    let candidate = if path.is_absolute() || has_drive_prefix(raw) {
        path.to_path_buf()
    } else {
        abs_build.join(path)
    };
    if let Ok(canon) = dunce::canonicalize(&candidate) {
        return Ok(canonical_key_from_canonical(canon));
    }
    if candidate
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return Err(PortError::new(format!(
            "cannot resolve Ninja dependency path {raw:?} against {}; cannot prove freshness",
            abs_build.display()
        )));
    }
    Ok(canonical_key_from_canonical(normalize(&candidate)))
}

struct MakeObjectNode {
    path: PathBuf,
    deps: BTreeSet<PathBuf>,
    has_compiler_depfile: bool,
}

struct MakeTargetGraph {
    is_root: bool,
    concrete_outputs: Vec<PathBuf>,
    objects: Vec<MakeObjectNode>,
    link_deps: BTreeSet<PathBuf>,
}

fn verify_unix_makefiles_freshness(
    abs_build: &Path,
    mf2: &Makefile2,
    target: &str,
    name: &str,
    resolved_exe: &Path,
    matched_inputs: &[PathBuf],
) -> Result<(), PortError> {
    let exe_mtime = fs::metadata(resolved_exe)
        .and_then(|meta| meta.modified())
        .map_err(|err| {
            PortError::new(format!(
                "cannot read timestamp of built executable {} for ctest {name:?}: {err}",
                resolved_exe.display()
            ))
        })?;
    let (root_dir_token, _) = resolve_makefile2_target_dir(abs_build, mf2, target)?;
    let closure = collect_makefile2_closure(abs_build, mf2, &root_dir_token)?;
    let mut graphs = Vec::with_capacity(closure.len());
    for dir_token in closure {
        let is_root = dir_token == root_dir_token;
        let graph = parse_make_target_graph(abs_build, &dir_token, is_root, resolved_exe)?;
        graphs.push(graph);
    }

    for input in matched_inputs {
        let Ok(input_mtime) = fs::metadata(input).and_then(|meta| meta.modified()) else {
            continue;
        };
        let input_key = canonical_key(input);
        let mut matched_any_object = false;
        let mut refreshed_deps: VecDeque<(PathBuf, SystemTime)> = VecDeque::new();
        for graph in &graphs {
            for obj in &graph.objects {
                if !obj.deps.contains(&input_key) {
                    continue;
                }
                matched_any_object = true;
                let obj_mtime = fs::metadata(&obj.path)
                    .and_then(|meta| meta.modified())
                    .map_err(|_| {
                        PortError::new(format!(
                            "built object {} for ctest {name:?} predates changed input {}; object is missing after build",
                            obj.path.display(),
                            input.display()
                        ))
                    })?;
                if input_mtime > obj_mtime {
                    return Err(PortError::new(format!(
                        "built object {} for ctest {name:?} predates changed input {}; rebuild did not refresh the object",
                        obj.path.display(),
                        input.display()
                    )));
                }
                refreshed_deps.push_back((canonical_key(&obj.path), obj_mtime));
                for artifact in &graph.concrete_outputs {
                    let existing = resolve_existing_executable(artifact).ok_or_else(|| {
                        PortError::new(format!(
                            "built artifact {} for ctest {name:?} predates changed input {}; artifact is missing after build",
                            artifact.display(),
                            input.display()
                        ))
                    })?;
                    let artifact_mtime = fs::metadata(&existing)
                        .and_then(|meta| meta.modified())
                        .map_err(|err| {
                        PortError::new(format!(
                            "cannot read timestamp of built artifact {} for ctest {name:?}: {err}",
                            existing.display()
                        ))
                    })?;
                    if obj_mtime > artifact_mtime {
                        return Err(PortError::new(format!(
                            "built artifact {} for ctest {name:?} predates changed input {}; rebuild did not refresh the artifact",
                            existing.display(),
                            input.display()
                        )));
                    }
                    refreshed_deps.push_back((canonical_key(&existing), artifact_mtime));
                }
            }
        }
        verify_make_consumer_link_freshness(
            &graphs,
            refreshed_deps,
            resolved_exe,
            exe_mtime,
            input,
            name,
        )?;
        // Never let another matched object certify an older object whose dependencies come only
        // from CMake's scanner (`depend.make` without a raw compiler `.o.d` file).
        for graph in &graphs {
            for obj in &graph.objects {
                if obj.deps.contains(&input_key) || obj.has_compiler_depfile {
                    continue;
                }
                let obj_mtime = fs::metadata(&obj.path)
                    .and_then(|meta| meta.modified())
                    .map_err(|_| {
                        PortError::new(format!(
                            "built object {} for ctest {name:?} is missing after build; cannot prove freshness for {}",
                            obj.path.display(),
                            input.display()
                        ))
                    })?;
                if input_mtime > obj_mtime {
                    return Err(PortError::new(format!(
                        "built object {} for ctest {name:?} uses scanner-only or missing compiler dependency tracking and predates changed input {}; cannot prove freshness",
                        obj.path.display(),
                        input.display()
                    )));
                }
            }
        }
        if !matched_any_object {
            if input_mtime > exe_mtime {
                return Err(PortError::new(format!(
                    "built executable {} for ctest {name:?} predates changed input {}; rebuild did not refresh the binary",
                    resolved_exe.display(),
                    input.display()
                )));
            }
            for graph in &graphs {
                for obj in &graph.objects {
                    let obj_mtime = fs::metadata(&obj.path)
                        .and_then(|meta| meta.modified())
                        .map_err(|_| {
                            PortError::new(format!(
                                "built object {} for ctest {name:?} is missing after build; cannot prove freshness for {}",
                                obj.path.display(),
                                input.display()
                            ))
                        })?;
                    if input_mtime > obj_mtime {
                        return Err(PortError::new(format!(
                            "built object {} for ctest {name:?} predates changed input {}; cannot prove freshness",
                            obj.path.display(),
                            input.display()
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

fn verify_make_consumer_link_freshness(
    graphs: &[MakeTargetGraph],
    mut queue: VecDeque<(PathBuf, SystemTime)>,
    resolved_exe: &Path,
    exe_mtime: SystemTime,
    input: &Path,
    name: &str,
) -> Result<(), PortError> {
    let mut best_seen: HashMap<PathBuf, SystemTime> = HashMap::new();
    while let Some((dep_key, dep_mtime)) = queue.pop_front() {
        if best_seen
            .get(&dep_key)
            .is_some_and(|prev| *prev >= dep_mtime)
        {
            continue;
        }
        best_seen.insert(dep_key.clone(), dep_mtime);
        for consumer in graphs {
            if !consumer.link_deps.contains(&dep_key) {
                continue;
            }
            if consumer.is_root && dep_mtime > exe_mtime {
                return Err(PortError::new(format!(
                    "built executable {} for ctest {name:?} predates changed input {}; rebuild did not relink the binary",
                    resolved_exe.display(),
                    input.display()
                )));
            }
            for artifact in &consumer.concrete_outputs {
                let existing = resolve_existing_executable(artifact).ok_or_else(|| {
                    PortError::new(format!(
                        "built artifact {} for ctest {name:?} predates changed input {}; artifact is missing after build",
                        artifact.display(),
                        input.display()
                    ))
                })?;
                let artifact_mtime = fs::metadata(&existing)
                    .and_then(|meta| meta.modified())
                    .map_err(|err| {
                        PortError::new(format!(
                            "cannot read timestamp of built artifact {} for ctest {name:?}: {err}",
                            existing.display()
                        ))
                    })?;
                if dep_mtime > artifact_mtime {
                    return Err(PortError::new(format!(
                        "built artifact {} for ctest {name:?} predates changed input {}; rebuild did not relink the artifact",
                        existing.display(),
                        input.display()
                    )));
                }
                queue.push_back((canonical_key(&existing), artifact_mtime));
            }
        }
    }
    Ok(())
}

fn collect_makefile2_closure(
    abs_build: &Path,
    mf2: &Makefile2,
    root_dir_token: &str,
) -> Result<Vec<String>, PortError> {
    const MAX_MAKE_TARGETS: usize = 4_096;
    let mut visited = BTreeSet::new();
    let mut queue: VecDeque<(String, bool)> = VecDeque::new();
    let mut out = Vec::new();
    visited.insert(make_target_lookup_key(root_dir_token));
    queue.push_back((root_dir_token.to_owned(), true));
    while let Some((dir_token, has_build_make)) = queue.pop_front() {
        if has_build_make {
            out.push(dir_token.clone());
        }
        let all_key = make_target_lookup_key(&format!("{dir_token}/all"));
        let Some(prereqs) = mf2.deps.get(&all_key) else {
            continue;
        };
        for prereq in prereqs {
            let norm = prereq.replace('\\', "/");
            let Some(dep_dir_token) = norm.strip_suffix("/all") else {
                continue;
            };
            let dep_key = make_target_lookup_key(dep_dir_token);
            if visited.contains(&dep_key) {
                continue;
            }
            if visited.len() >= MAX_MAKE_TARGETS {
                return Err(PortError::new(format!(
                    "CMakeFiles/Makefile2 dependency graph exceeds {MAX_MAKE_TARGETS} targets; cannot prove freshness"
                )));
            }
            if verify_makefile2_all_dispatch(abs_build, mf2, dep_dir_token) {
                visited.insert(dep_key);
                queue.push_back((dep_dir_token.to_owned(), true));
            } else if is_makefile2_directory_aggregator(mf2, dep_dir_token) {
                visited.insert(dep_key);
                queue.push_back((dep_dir_token.to_owned(), false));
            } else {
                return Err(PortError::new(format!(
                    "reachable target {dep_dir_token}/all in CMakeFiles/Makefile2 has an unverifiable dispatch; cannot prove freshness"
                )));
            }
        }
    }
    Ok(out)
}

fn is_makefile2_directory_aggregator(mf2: &Makefile2, dir_token: &str) -> bool {
    let all_key = make_target_lookup_key(&format!("{dir_token}/all"));
    let has_recipes = mf2
        .recipes
        .get(&all_key)
        .is_some_and(|lines| !lines.is_empty());
    if has_recipes {
        return false;
    }
    mf2.deps.get(&all_key).is_some_and(|prereqs| {
        !prereqs.is_empty()
            && prereqs
                .iter()
                .all(|p| p.replace('\\', "/").ends_with("/all"))
    })
}

fn parse_make_target_graph(
    abs_build: &Path,
    dir_token: &str,
    is_root: bool,
    resolved_exe: &Path,
) -> Result<MakeTargetGraph, PortError> {
    let target_dir = resolve_build_artifact(abs_build, dir_token);
    let build_make = target_dir.join("build.make");
    let make_text = fs::read_to_string(&build_make)
        .map_err(|err| PortError::new(format!("cannot read {}: {err}", build_make.display())))?;
    let build_marker = format!("{dir_token}/build");
    let canon_build = canonical_key(abs_build);
    let subdir_base = target_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(abs_build);

    let mut phony_targets: Vec<String> = Vec::new();
    let mut recipe_targets: Vec<String> = Vec::new();
    let mut rule_recipes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut candidate_outputs: Vec<String> = Vec::new();
    let mut rule_deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current_rule_targets: Vec<String> = Vec::new();

    for line in join_make_continuations(&make_text) {
        if line.starts_with('\t') {
            for rule_target in &current_rule_targets {
                if !recipe_targets.contains(rule_target) {
                    recipe_targets.push(rule_target.clone());
                }
                rule_recipes
                    .entry(rule_target.clone())
                    .or_default()
                    .push(line.clone());
            }
            continue;
        }
        let trimmed = line.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(after_phony) = trimmed.strip_prefix(".PHONY")
            && let Some(rhs) = after_phony
                .trim_start_matches(is_make_ascii_whitespace)
                .strip_prefix(':')
        {
            phony_targets.extend(split_make_words(rhs));
            current_rule_targets.clear();
            continue;
        }
        if let Some((lhs, rhs)) = split_make_rule_header(&line) {
            let lhs_words = split_make_words(lhs);
            let rhs_words = split_make_words(rhs);
            if lhs_words
                .iter()
                .any(|word| same_target_token(&word.replace('\\', "/"), &build_marker))
            {
                candidate_outputs.extend(rhs_words.iter().cloned());
            }
            for rule_target in &lhs_words {
                rule_deps
                    .entry(rule_target.clone())
                    .or_default()
                    .extend(rhs_words.iter().cloned());
            }
            current_rule_targets = lhs_words;
        } else {
            current_rule_targets.clear();
        }
    }

    let concrete_outputs: Vec<PathBuf> = candidate_outputs
        .into_iter()
        .filter(|out| {
            !make_token_matches_any(abs_build, &canon_build, out, &phony_targets)
                && make_token_matches_any(abs_build, &canon_build, out, &recipe_targets)
        })
        .map(|out| resolve_build_artifact(abs_build, &out))
        .collect();

    let mut extra_obj_deps: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for dep_file in [
        target_dir.join("compiler_depend.make"),
        target_dir.join("depend.make"),
    ] {
        if let Ok(text) = fs::read_to_string(&dep_file) {
            collect_make_depfile_edges(abs_build, subdir_base, &text, &mut extra_obj_deps)?;
        }
    }

    let mut objects = Vec::new();
    for (rule_target, prereqs) in &rule_deps {
        if !is_object_target(rule_target) || !recipe_targets.contains(rule_target) {
            continue;
        }
        let obj_path = resolve_build_artifact(abs_build, rule_target);
        let obj_key = canonical_key(&obj_path);
        let mut deps = BTreeSet::new();
        for prereq in prereqs {
            deps.insert(resolve_make_dep_path(abs_build, subdir_base, prereq)?);
        }
        if let Some(from_depend_make) = extra_obj_deps.get(&obj_key) {
            deps.extend(from_depend_make.iter().cloned());
        }
        let dot_d = PathBuf::from(format!("{}.d", obj_path.to_string_lossy()));
        let build_uses_compiler_dep = prereqs.iter().any(|p| {
            p.replace('\\', "/").ends_with("/compiler_depend.ts") || p == "compiler_depend.ts"
        }) || rule_recipes.get(rule_target).is_some_and(|lines| {
            lines.iter().any(|recipe| {
                split_recipe_tokens(recipe)
                    .iter()
                    .any(|t| t == "-MF" || t.starts_with("-MF"))
            })
        });
        let mut has_compiler_depfile = false;
        if let Ok(text) = fs::read_to_string(&dot_d) {
            let mut per_obj = BTreeMap::new();
            collect_make_depfile_edges(abs_build, subdir_base, &text, &mut per_obj)?;
            if build_uses_compiler_dep && per_obj.get(&obj_key).is_some_and(|set| !set.is_empty()) {
                has_compiler_depfile = true;
            }
            for dep_set in per_obj.into_values() {
                deps.extend(dep_set);
            }
        }
        objects.push(MakeObjectNode {
            path: obj_path,
            deps,
            has_compiler_depfile,
        });
    }

    let mut link_deps = BTreeSet::new();
    for (rule_target, prereqs) in &rule_deps {
        let matches_consumer = (is_root
            && artifact_matches_abs(abs_build, rule_target, resolved_exe))
            || concrete_outputs
                .iter()
                .any(|out| artifact_matches_abs(abs_build, rule_target, out));
        if matches_consumer {
            for prereq in prereqs {
                link_deps.insert(resolve_make_dep_path(abs_build, subdir_base, prereq)?);
            }
        }
    }

    Ok(MakeTargetGraph {
        is_root,
        concrete_outputs,
        objects,
        link_deps,
    })
}

fn is_object_target(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.ends_with(".o") || lower.ends_with(".obj")
}

/// Resolves a Make dependency path against its actual working directory (`abs_build`, then
/// `subdir_base`) using filesystem canonicalization BEFORE any lexical `..` collapse so
/// symlinked parent traversals such as `link/../a.hpp` resolve to their real physical target.
fn resolve_make_dep_path(
    abs_build: &Path,
    subdir_base: &Path,
    raw: &str,
) -> Result<PathBuf, PortError> {
    let path = Path::new(raw);
    if path.is_absolute() || has_drive_prefix(raw) {
        if let Ok(canon) = dunce::canonicalize(path) {
            return Ok(canonical_key_from_canonical(canon));
        }
        if path
            .components()
            .any(|comp| matches!(comp, Component::ParentDir))
        {
            return Err(PortError::new(format!(
                "cannot resolve Make dependency path {raw:?}; cannot prove freshness"
            )));
        }
        return Ok(canonical_key_from_canonical(normalize(path)));
    }
    let from_build = abs_build.join(path);
    if let Ok(canon) = dunce::canonicalize(&from_build) {
        return Ok(canonical_key_from_canonical(canon));
    }
    let from_subdir = subdir_base.join(path);
    if let Ok(canon) = dunce::canonicalize(&from_subdir) {
        return Ok(canonical_key_from_canonical(canon));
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
    Ok(canonical_key_from_canonical(normalize(&from_build)))
}

fn collect_make_depfile_edges(
    abs_build: &Path,
    subdir_base: &Path,
    text: &str,
    out: &mut BTreeMap<PathBuf, BTreeSet<PathBuf>>,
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
        let mut rhs_keys = Vec::with_capacity(rhs_words.len());
        for dep in &rhs_words {
            rhs_keys.push(resolve_make_dep_path(abs_build, subdir_base, dep)?);
        }
        for target in lhs_words {
            let target_key = resolve_make_dep_path(abs_build, subdir_base, &target)?;
            out.entry(target_key)
                .or_default()
                .extend(rhs_keys.iter().cloned());
        }
    }
    Ok(())
}

/// Splits Make dependency-file tokens strictly on ASCII whitespace (`' '`, `'\t'`, `'\r'`,
/// `'\n'`), unescaping `$$` -> `$`, `\ ` -> ` `, `\#` -> `#`, and doubled backslashes preceding
/// ASCII whitespace or `#` per GNU Make / Clang `DependencyFile` rules while preserving Unicode
/// whitespace characters such as U+00A0 and U+2003 verbatim.
pub(crate) fn split_make_dep_words(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '$' && chars.get(i + 1) == Some(&'$') {
            cur.push('$');
            i += 2;
            continue;
        }
        if ch == '\\' {
            let start = i;
            while i < chars.len() && chars[i] == '\\' {
                i += 1;
            }
            let count = i - start;
            if let Some(&next) = chars.get(i)
                && (is_make_ascii_whitespace(next) || next == '#')
            {
                for _ in 0..(count / 2) {
                    cur.push('\\');
                }
                if count % 2 == 1 {
                    cur.push(next);
                    i += 1;
                }
            } else {
                for _ in 0..count {
                    cur.push('\\');
                }
            }
            continue;
        }
        if is_make_ascii_whitespace(ch) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            i += 1;
            continue;
        }
        cur.push(ch);
        i += 1;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn resolve_existing_executable(exe_path: &Path) -> Option<PathBuf> {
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

fn find_unique_registration<'a>(
    registered: &'a [RegisteredTest],
    name: &str,
) -> Result<&'a RegisteredTest, PortError> {
    let mut matches = registered.iter().filter(|entry| entry.name == name);
    let first = matches
        .next()
        .ok_or_else(|| PortError::new(format!("ctest registration missing for {name:?}")))?;
    if matches.next().is_some() {
        return Err(PortError::new(format!(
            "duplicate ctest registration for {name:?}"
        )));
    }
    Ok(first)
}

fn resolve_registered_artifact(
    abs_build: &Path,
    working_dir: Option<&Path>,
    name: &str,
    target: &str,
    registered_exe: &str,
) -> Result<PathBuf, PortError> {
    let raw = Path::new(registered_exe);
    if raw.is_absolute() || has_drive_prefix(registered_exe) {
        return Ok(normalize(raw));
    }
    if registered_exe.contains(['/', '\\']) {
        let base = working_dir.unwrap_or(abs_build);
        return Ok(normalize(&base.join(raw)));
    }
    Err(PortError::new(format!(
        "ctest registration for {name:?} runs non-artifact command {registered_exe:?}; cannot verify CMake target {target:?} produces it"
    )))
}

fn verify_executable_path(
    project_root: &Path,
    abs_build: &Path,
    working_dir: Option<&Path>,
    name: &str,
    registered_exe: &str,
    expected_rel: &Path,
) -> Result<PathBuf, PortError> {
    let base = working_dir.unwrap_or(abs_build);
    let actual_path = resolve_against_base(base, project_root, Path::new(registered_exe));
    let actual_key = canonical_key(&actual_path);
    let expected_abs = project_root.join(expected_rel);
    if actual_key == canonical_key(&expected_abs) {
        return Ok(actual_path);
    }
    if cfg!(windows) && expected_abs.extension().is_none() {
        let with_exe = expected_abs.with_extension("exe");
        if actual_key == canonical_key(&with_exe) {
            return Ok(actual_path);
        }
    }
    Err(PortError::new(format!(
        "ctest registration for {name:?} runs {registered_exe:?}, expected {}",
        expected_rel.display()
    )))
}

fn resolve_against_base(base: &Path, fallback_root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        let from_base = base.join(path);
        if from_base.exists() {
            from_base
        } else {
            fallback_root.join(path)
        }
    }
}

fn split_unescaped_alternates(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push('\\');
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '|' {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    parts.push(current);
    parts
}

fn unescape_regex_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Allocates a unique temporary JUnit XML file path strictly inside Hookah's project cache
/// directory. Never redirects outside the cache boundary.
pub(crate) fn allocate_junit_path(project_root: &Path) -> Result<PathBuf, PortError> {
    allocate_junit_path_in(project_cache_dir(project_root))
}

fn allocate_junit_path_in(cache_dir: Result<PathBuf, PortError>) -> Result<PathBuf, PortError> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let base = cache_dir.map_err(|err| {
        PortError::new(format!(
            "cannot allocate ctest JUnit report inside project cache: {err}"
        ))
    })?;
    fs::create_dir_all(&base).map_err(|err| {
        PortError::new(format!(
            "cannot create project cache directory {}: {err}",
            base.display()
        ))
    })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(base.join(format!("ctest-{}-{nanos}-{seq}.xml", std::process::id())))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use crate::config::cpp::CppTestMapping;

    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hookah-cmake-test-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dunce::canonicalize(dir).unwrap()
    }

    #[test]
    fn validated_build_dir_rejects_cmake_cache_pointing_elsewhere() {
        let proj = scratch_dir("proj");
        let other = scratch_dir("other");
        let build = proj.join("build");
        fs::create_dir_all(&build).unwrap();
        fs::write(
            build.join("CMakeCache.txt"),
            format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", other.display()),
        )
        .unwrap();
        let cfg = CppConfig {
            build_dir: Some(PathBuf::from("build")),
            ..CppConfig::default()
        };

        let err = validated_build_dir(&proj, &cfg).unwrap_err();
        let _ = fs::remove_dir_all(&proj);
        let _ = fs::remove_dir_all(&other);

        assert!(err.message().contains("CMAKE_HOME_DIRECTORY"));
    }

    #[test]
    fn anchored_exact_regex_round_trips_all_metacharacters() {
        let names = vec![r"Foo.Case[0]+(a|b)?*\^${}".to_owned(), "Bar.Two".to_owned()];

        let regex = anchored_exact_regex(&names);
        let parsed = parse_anchored_exact_regex(&regex).unwrap();

        assert_eq!(
            regex,
            r"^(Foo\.Case\[0\]\+\(a\|b\)\?\*\\\^\$\{\}|Bar\.Two)$"
        );
        assert_eq!(parsed, names);
    }

    #[test]
    fn verify_registrations_rejects_unmapped_fixture_dependency_in_filtered_plan() {
        let proj = scratch_dir("fixture-extra");
        let exe = proj.join("build/unit_bin");
        fs::create_dir_all(proj.join("build")).unwrap();
        fs::write(&exe, "").unwrap();
        let cfg = CppConfig {
            test: vec![CppTestMapping {
                target: "unit".into(),
                executable: Some(PathBuf::from("build/unit_bin")),
                names: vec!["CaseC".into()],
                ..CppTestMapping::default()
            }],
            ..CppConfig::default()
        };
        let planned = vec![
            RegisteredTest {
                name: "FixtureSetup".into(),
                command: vec![exe.to_string_lossy().into_owned()],
                working_directory: None,
            },
            RegisteredTest {
                name: "CaseC".into(),
                command: vec![exe.to_string_lossy().into_owned()],
                working_directory: None,
            },
            RegisteredTest {
                name: "FixtureCleanup".into(),
                command: vec![exe.to_string_lossy().into_owned()],
                working_directory: None,
            },
        ];

        let err = verify_registrations(
            &proj,
            &proj.join("build"),
            &cfg,
            None,
            &["CaseC".into()],
            &planned,
            &BTreeMap::new(),
        )
        .unwrap_err();
        let _ = fs::remove_dir_all(&proj);

        assert!(err.message().contains("FixtureSetup"));
        assert!(err.message().contains("FixtureCleanup"));
    }

    #[test]
    fn verify_configured_build_target_checks_makefile_and_ninja_and_rejects_helpers() {
        let proj = scratch_dir("gen-target");
        let make_build = proj.join("make_build");
        fs::create_dir_all(make_build.join("CMakeFiles/math_test.dir")).unwrap();
        fs::write(
            make_build.join("CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Unix Makefiles\n",
        )
        .unwrap();
        fs::write(
            make_build.join("CMakeFiles/Makefile2"),
            concat!(
                "CMakeFiles/math_test.dir/all:\n",
                "\t$(MAKE) -f CMakeFiles/math_test.dir/build.make CMakeFiles/math_test.dir/depend\n",
                "\t$(MAKE) -f CMakeFiles/math_test.dir/build.make CMakeFiles/math_test.dir/build\n",
                "CMakeFiles/math_test.dir/rule:\n",
                "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/math_test.dir/all\n",
                "math_test: CMakeFiles/math_test.dir/rule\n",
            ),
        )
        .unwrap();
        fs::write(
            make_build.join("CMakeFiles/math_test.dir/build.make"),
            concat!(
                "math_test: CMakeFiles/math_test.dir/a.cpp.o\n",
                "\t$(CMAKE_COMMAND) -E cmake_link_script CMakeFiles/math_test.dir/link.txt\n",
                "CMakeFiles/math_test.dir/build: math_test\n",
            ),
        )
        .unwrap();
        let ninja_build = proj.join("ninja_build");
        fs::create_dir_all(&ninja_build).unwrap();
        fs::write(
            ninja_build.join("CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Ninja\n",
        )
        .unwrap();
        fs::write(
            ninja_build.join("build.ninja"),
            concat!(
                "build bin/math_test: CXX_EXECUTABLE_LINKER__math_test_ math.o\n",
                "build math_test: phony bin/math_test\n",
                "build stale_alias: phony bin/stale_only\n",
            ),
        )
        .unwrap();

        assert!(
            verify_configured_build_target(&proj, &make_build, "math_test", None, None).is_ok()
        );
        assert!(
            verify_configured_build_target(
                &proj,
                &make_build,
                "cmake_check_build_system",
                None,
                None
            )
            .is_err()
        );
        assert!(verify_configured_build_target(&proj, &make_build, "a.o", None, None).is_err());
        assert!(verify_configured_build_target(&proj, &make_build, "missing", None, None).is_err());
        assert!(
            verify_configured_build_target(
                &proj,
                &ninja_build,
                "math_test",
                Some(Path::new("ninja_build/bin/math_test")),
                None
            )
            .is_ok()
        );
        assert!(
            verify_configured_build_target(
                &proj,
                &ninja_build,
                "math_test",
                Some(Path::new("ninja_build/bin/other_exe")),
                None
            )
            .is_err()
        );
        assert!(
            verify_configured_build_target(
                &proj,
                &ninja_build,
                "stale_alias",
                Some(Path::new("ninja_build/bin/stale_only")),
                None
            )
            .is_err()
        );
        assert!(
            verify_configured_build_target(&proj, &ninja_build, "missing", None, None).is_err()
        );
        let _ = fs::remove_dir_all(&proj);
    }

    #[test]
    fn allocate_junit_path_fails_cleanly_when_cache_dir_is_unavailable() {
        let err = allocate_junit_path_in(Err(PortError::new("no cache dir"))).unwrap_err();

        assert!(err.message().contains("project cache"));
    }

    #[test]
    fn command_builders_include_filtered_regex_and_optional_configuration_flags() {
        let root = Path::new("/proj");
        let build = Path::new("build");
        let junit = Path::new("/cache/j.xml");

        let inspect = inspect_command("ctest", root, build, Some("Rel"), "^(A)$")
            .command
            .expand_args(&[]);
        let run = run_command("ctest", root, build, Some("Rel"), "^(A)$", junit)
            .command
            .expand_args(&[]);

        assert_eq!(
            inspect,
            vec![
                "--test-dir",
                "build",
                "-C",
                "Rel",
                "-R",
                "^(A)$",
                "--show-only=json-v1"
            ]
        );
        assert!(run.contains(&"-R".to_owned()));
        assert!(run.contains(&"^(A)$".to_owned()));
    }

    #[test]
    fn verify_configured_build_target_checks_ninja_direct_outputs_noop_and_escaped_spaces() {
        let proj = scratch_dir("ninja-spaces");
        let ninja_build = proj.join("build");
        fs::create_dir_all(ninja_build.join("CMakeFiles")).unwrap();
        fs::write(
            ninja_build.join("CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Ninja\n",
        )
        .unwrap();
        fs::write(
            ninja_build.join("CMakeFiles/TargetDirectories.txt"),
            format!(
                "{}\n{}\n{}\n",
                ninja_build.join("CMakeFiles/unit.dir").display(),
                ninja_build.join("CMakeFiles/other.dir").display(),
                ninja_build.join("CMakeFiles/noop.dir").display(),
            ),
        )
        .unwrap();
        fs::write(
            ninja_build.join("build.ninja"),
            concat!(
                "build my$ bin/unit: CXX_EXECUTABLE_LINKER__unit_ CMakeFiles/unit.dir/a.cpp.o\n",
                "build unit: phony my$ bin/unit\n",
                "build other: CXX_EXECUTABLE_LINKER__other_ CMakeFiles/other.dir/b.cpp.o\n",
                "build noop: phony\n",
            ),
        )
        .unwrap();

        assert!(
            verify_configured_build_target(
                &proj,
                &ninja_build,
                "unit",
                Some(Path::new("build/my bin/unit")),
                None
            )
            .is_ok()
        );
        assert!(
            verify_configured_build_target(
                &proj,
                &ninja_build,
                "other",
                Some(Path::new("build/my bin/unit")),
                None
            )
            .is_err()
        );
        assert!(
            verify_configured_build_target(
                &proj,
                &ninja_build,
                "noop",
                Some(Path::new("build/my bin/unit")),
                None
            )
            .is_err()
        );

        let make_build = proj.join("make_build");
        let unit_dir = make_build.join("CMakeFiles/unit.dir");
        let noop_dir = make_build.join("CMakeFiles/noop.dir");
        fs::create_dir_all(&unit_dir).unwrap();
        fs::create_dir_all(&noop_dir).unwrap();
        fs::write(
            make_build.join("CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Unix Makefiles\n",
        )
        .unwrap();
        fs::write(
            make_build.join("CMakeFiles/Makefile2"),
            concat!(
                "CMakeFiles/unit.dir/all:\n",
                "\t$(MAKE) -f CMakeFiles/unit.dir/build.make CMakeFiles/unit.dir/depend\n",
                "\t$(MAKE) -f CMakeFiles/unit.dir/build.make CMakeFiles/unit.dir/build\n",
                "CMakeFiles/unit.dir/rule:\n",
                "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/unit.dir/all\n",
                "unit: CMakeFiles/unit.dir/rule\n",
                "CMakeFiles/noop.dir/all:\n",
                "\t$(MAKE) -f CMakeFiles/noop.dir/build.make CMakeFiles/noop.dir/depend\n",
                "\t$(MAKE) -f CMakeFiles/noop.dir/build.make CMakeFiles/noop.dir/build\n",
                "CMakeFiles/noop.dir/rule:\n",
                "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/noop.dir/all\n",
                "noop: CMakeFiles/noop.dir/rule\n",
            ),
        )
        .unwrap();
        fs::write(
            unit_dir.join("build.make"),
            concat!(
                "my\\ bin/unit: CMakeFiles/unit.dir/a.cpp.o\n",
                "\t$(CMAKE_COMMAND) -E cmake_link_script CMakeFiles/unit.dir/link.txt\n",
                "CMakeFiles/unit.dir/build: my\\ bin/unit\n",
                ".PHONY : CMakeFiles/unit.dir/build\n",
            ),
        )
        .unwrap();
        fs::write(
            noop_dir.join("build.make"),
            concat!(
                "noop: CMakeFiles/noop\n",
                ".PHONY : noop\n",
                "CMakeFiles/noop.dir/build: noop\n",
                ".PHONY : CMakeFiles/noop.dir/build\n",
            ),
        )
        .unwrap();

        assert!(
            verify_configured_build_target(
                &proj,
                &make_build,
                "unit",
                Some(Path::new("make_build/my bin/unit")),
                None
            )
            .is_ok()
        );
        assert!(
            verify_configured_build_target(
                &proj,
                &make_build,
                "noop",
                Some(Path::new("make_build/noop")),
                None
            )
            .is_err()
        );
        assert!(
            verify_configured_build_target(
                &proj,
                &make_build,
                "noop",
                Some(Path::new("make_build/my bin/unit")),
                None
            )
            .is_err()
        );
        let _ = fs::remove_dir_all(&proj);
    }
}
