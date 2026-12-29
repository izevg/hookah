//! CMake build directory ownership checks, generator target validation, command builders, regex
//! escaping, and filtered CTest registration verification for the ordered barrier.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hookah_application::error::PortError;
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool};

use crate::config::cpp::{CppConfig, is_safe_build_target, is_safe_relative_path};
use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::cpp::compilation::headers::escape_regex;
use crate::ecosystems::cpp::output::ctest::{JUNIT_FLAG, RegisteredTest};
use crate::ecosystems::output::normalize;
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
    let target_dirs_path = abs_build.join("CMakeFiles").join("TargetDirectories.txt");
    let target_dir = if target_dirs_path.is_file() {
        find_target_dir_in_list(abs_build, &target_dirs_path, target)?
    } else {
        let makefile = abs_build.join("Makefile");
        if !makefile.is_file() {
            return Err(PortError::new(format!(
                "active Unix Makefiles build at {} is missing TargetDirectories.txt and Makefile",
                abs_build.display()
            )));
        }
        verify_makefile_declares_target(abs_build, &makefile, target)?
    };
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

fn find_target_dir_in_list(
    abs_build: &Path,
    target_dirs_path: &Path,
    target: &str,
) -> Result<PathBuf, PortError> {
    let text = fs::read_to_string(target_dirs_path)
        .map_err(|err| PortError::new(format!("cannot read TargetDirectories.txt: {err}")))?;
    let wanted_dir_name = format!("{target}.dir");
    let matched_dir = text.lines().map(str::trim).find(|line| {
        Path::new(line)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| {
                if cfg!(windows) {
                    name.eq_ignore_ascii_case(&wanted_dir_name)
                } else {
                    name == wanted_dir_name
                }
            })
    });
    let Some(target_dir_line) = matched_dir else {
        return Err(PortError::new(format!(
            "CMake target {target:?} is not a concrete project target in {}",
            abs_build.display()
        )));
    };
    Ok(resolve_build_artifact(abs_build, target_dir_line))
}

fn verify_makefile_declares_target(
    abs_build: &Path,
    makefile: &Path,
    target: &str,
) -> Result<PathBuf, PortError> {
    let target_dir = abs_build.join("CMakeFiles").join(format!("{target}.dir"));
    let exists = if target_dir.is_dir() {
        true
    } else {
        let text = fs::read_to_string(makefile)
            .map_err(|err| PortError::new(format!("cannot read Makefile: {err}")))?;
        let rule_prefix = format!("{target}:");
        let lines: Vec<&str> = text.lines().collect();
        lines.iter().enumerate().any(|(idx, line)| {
            line.starts_with(&rule_prefix)
                && lines[idx + 1..]
                    .iter()
                    .take_while(|recipe| recipe.starts_with('\t'))
                    .any(|recipe| recipe.contains("CMakeFiles/Makefile2"))
        })
    };
    if !exists {
        return Err(PortError::new(format!(
            "CMake target {target:?} is not a verifiable project target in {}",
            abs_build.display()
        )));
    }
    Ok(target_dir)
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
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(after_phony) = trimmed.strip_prefix(".PHONY")
            && let Some(rhs) = after_phony.trim_start().strip_prefix(':')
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
            let lhs = line[..i].trim();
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

fn split_make_words(rhs: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = rhs.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && chars
                .peek()
                .is_some_and(|next| next.is_whitespace() || *next == '#')
        {
            if let Some(escaped) = chars.next() {
                cur.push(escaped);
            }
        } else if ch.is_whitespace() {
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
    rule: String,
    inputs: Vec<String>,
}

fn load_ninja_build_edges(
    abs_build: &Path,
    ninja_path: &Path,
) -> Result<Vec<NinjaBuildEdge>, PortError> {
    const MAX_NINJA_FILES: usize = 64;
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
            if visited.len() >= MAX_NINJA_FILES {
                break;
            }
            let resolved = resolve_build_artifact(abs_build, &inc);
            let key = canonical_key(&resolved);
            if key.starts_with(&build_key) && resolved.is_file() && visited.insert(key) {
                queue.push_back(resolved);
            }
        }
    }
    Ok(edges)
}

fn parse_ninja_manifest_into(ninja_text: &str, edges: &mut Vec<NinjaBuildEdge>) -> Vec<String> {
    let mut includes = Vec::new();
    let mut lines = ninja_text.lines().peekable();
    while let Some(raw_line) = lines.next() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let is_build = line.starts_with("build ");
        let is_include = line.starts_with("include ") || line.starts_with("subninja ");
        if !is_build && !is_include {
            continue;
        }
        let mut stmt = line.to_owned();
        while ends_with_unescaped_dollar(&stmt) {
            stmt.pop();
            let Some(next) = lines.next() else {
                break;
            };
            let next_clean = next.strip_suffix('\r').unwrap_or(next).trim_start();
            stmt.push_str(next_clean);
        }
        if is_build {
            if let Some(edge) = parse_one_ninja_edge(&stmt) {
                edges.push(edge);
            }
        } else if let Some(rest) = stmt
            .strip_prefix("include ")
            .or_else(|| stmt.strip_prefix("subninja "))
            && let Some(path) = split_ninja_words(rest).into_iter().next()
        {
            includes.push(path);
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
    let (explicit_lhs, _) = split_first_unescaped(lhs, '|').unwrap_or((lhs, ""));
    let outputs = split_ninja_words(explicit_lhs);
    if outputs.is_empty() {
        return None;
    }
    let (explicit_rhs, _) = split_first_unescaped(rhs, '|').unwrap_or((rhs, ""));
    let mut rhs_words = split_ninja_words(explicit_rhs).into_iter();
    let rule = rhs_words.next()?;
    let inputs = rhs_words.collect();
    Some(NinjaBuildEdge {
        outputs,
        rule,
        inputs,
    })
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
        } else if ch.is_whitespace() {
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

/// Verifies every selected test is present in the filtered CTest plan with a non-empty command,
/// proves the mapped build target produces the registered executable (both when `executable` is
/// explicitly configured and when omitted), verifies the built executable is not older than any
/// matched changed input file at full filesystem timestamp precision (catching GNU Make's
/// 1-second timestamp resolution skips), and ensures CTest's filtered plan adds no unmapped extra
/// tests (such as `FIXTURES_REQUIRED` setup or cleanup tests not covered by `[[cpp.test]]`).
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
            verify_configured_build_target_abs(
                abs_build,
                &mapping.target,
                Some(&candidate_abs),
                configuration,
            )?;
            candidate_abs
        };
        if let Some(inputs) = matched_inputs.get(name) {
            verify_executable_freshness(name, &verified_exe, inputs)?;
        }
    }
    Ok(unique)
}

fn verify_executable_freshness(
    name: &str,
    exe_path: &Path,
    matched_inputs: &[PathBuf],
) -> Result<(), PortError> {
    if matched_inputs.is_empty() {
        return Ok(());
    }
    let resolved_exe = resolve_existing_executable(exe_path).ok_or_else(|| {
        PortError::new(format!(
            "built executable {} for ctest {name:?} does not exist after build",
            exe_path.display()
        ))
    })?;
    let exe_mtime = fs::metadata(&resolved_exe)
        .and_then(|meta| meta.modified())
        .map_err(|err| {
            PortError::new(format!(
                "cannot read timestamp of built executable {} for ctest {name:?}: {err}",
                resolved_exe.display()
            ))
        })?;
    for input in matched_inputs {
        let Ok(input_mtime) = fs::metadata(input).and_then(|meta| meta.modified()) else {
            continue;
        };
        if input_mtime > exe_mtime {
            return Err(PortError::new(format!(
                "built executable {} for ctest {name:?} predates changed input {}; rebuild did not refresh the binary",
                resolved_exe.display(),
                input.display()
            )));
        }
    }
    Ok(())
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
        fs::create_dir_all(&make_build).unwrap();
        fs::write(
            make_build.join("CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Unix Makefiles\n",
        )
        .unwrap();
        fs::write(
            make_build.join("Makefile"),
            concat!(
                "math_test: cmake_check_build_system\n",
                "\t$(MAKE) -f CMakeFiles/Makefile2 math_test\n",
                "a.o: a.cpp.o\n",
                "cmake_check_build_system:\n",
                "\t@true\n",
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
            make_build.join("CMakeFiles/TargetDirectories.txt"),
            format!("{}\n{}\n", unit_dir.display(), noop_dir.display()),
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
