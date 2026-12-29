//! Unix Makefiles build-graph validation, `Makefile2` dispatch verification, and post-build
//! freshness checking with compiler dependency verification for older compiled objects.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use hookah_application::error::PortError;

use crate::ecosystems::cpp::compilation::database::{canonical_key, canonical_key_from_canonical};
use crate::ecosystems::cpp::compilation::parse_command_string;
use crate::ecosystems::output::normalize;

use super::probe::{ObjectDepProbeCache, ObjectProbeRequest, ProbeCommand};
use super::{
    artifact_matches_abs, effective_recorded_dep_time, has_drive_prefix, input_modified_time,
    is_make_ascii_whitespace, join_make_continuations, paths_match_executable,
    resolve_build_artifact, resolve_existing_executable, same_target_token, split_make_dep_words,
};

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

const SENSITIVE_MAKE_VARS: &[&str] = &[
    "MAKESILENT",
    "MAKE",
    "MAKEFLAGS",
    "GNUMAKEFLAGS",
    "MAKEFILES",
    "SHELL",
    ".SHELLFLAGS",
    ".RECIPEPREFIX",
    ".ONESHELL",
];

pub(super) struct Makefile2 {
    deps: HashMap<String, Vec<String>>,
    recipes: HashMap<String, Vec<String>>,
    makesilent_safe: bool,
}

pub(super) fn verify_unix_makefiles_target(
    abs_build: &Path,
    target: &str,
    expected_abs: Option<&Path>,
) -> Result<(), PortError> {
    let mf2 = parse_makefile2(abs_build)?;
    verify_unix_makefiles_target_with_mf2(abs_build, &mf2, target, expected_abs)
}

pub(super) fn verify_unix_makefiles_target_with_mf2(
    abs_build: &Path,
    mf2: &Makefile2,
    target: &str,
    expected_abs: Option<&Path>,
) -> Result<(), PortError> {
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
        verify_build_make_artifact(abs_build, &target_dir, &make_text, target, expected_exe)?;
    }
    Ok(())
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

pub(super) fn parse_makefile2(abs_build: &Path) -> Result<Makefile2, PortError> {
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
        if line.starts_with('\t') && !current_targets.is_empty() {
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
        if matches!(trimmed, "$(VERBOSE).SILENT:" | "${VERBOSE}.SILENT:") {
            current_targets.clear();
            continue;
        }
        if is_make_conditional_directive(trimmed) || is_unsafe_make_special_target(trimmed) {
            makesilent_safe = false;
            current_targets.clear();
            continue;
        }
        match inspect_makefile2_assignment(trimmed) {
            AssignmentDisposition::UnsafeSensitive => {
                makesilent_safe = false;
                current_targets.clear();
                continue;
            }
            AssignmentDisposition::SafeOrOther => {
                current_targets.clear();
                continue;
            }
            AssignmentDisposition::NotAssignment => {}
        }
        if let Some((lhs, rhs)) = split_make_rule_header(trimmed) {
            if contains_make_expansion(lhs) || contains_make_expansion(rhs) {
                makesilent_safe = false;
                current_targets.clear();
                continue;
            }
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
            if trimmed.contains('$') {
                makesilent_safe = false;
            }
            current_targets.clear();
        }
    }
    Ok(Makefile2 {
        deps,
        recipes,
        makesilent_safe,
    })
}

enum AssignmentDisposition {
    UnsafeSensitive,
    SafeOrOther,
    NotAssignment,
}

/// Inspects a non-recipe `Makefile2` line for any `include` directive, computed Make function
/// expansion, assignment, `define`, qualifier-prefixed assignment (`override`, `export`,
/// `private`), target-specific assignment, or computed variable name affecting `MAKESILENT`,
/// `MAKE`, `MAKEFLAGS`, `GNUMAKEFLAGS`, or `MAKEFILES`.
fn inspect_makefile2_assignment(trimmed: &str) -> AssignmentDisposition {
    if is_make_include_directive(trimmed) || has_make_function_call(trimmed) {
        return AssignmentDisposition::UnsafeSensitive;
    }
    if let Some(defined_var) = parse_define_directive_var(trimmed) {
        return if defined_var.contains('$') || SENSITIVE_MAKE_VARS.contains(&defined_var) {
            AssignmentDisposition::UnsafeSensitive
        } else {
            AssignmentDisposition::SafeOrOther
        };
    }
    let Some(eq_pos) = find_assignment_equals(trimmed) else {
        return AssignmentDisposition::NotAssignment;
    };
    let lhs_raw = &trimmed[..eq_pos];
    let rhs = trimmed[eq_pos + 1..].trim_matches(is_make_ascii_whitespace);
    let is_shell_assign = lhs_raw.ends_with('!');
    let is_append_assign = lhs_raw.ends_with('+');
    let lhs_no_op = lhs_raw
        .trim_end_matches([':', '?', '+', '!'])
        .trim_matches(is_make_ascii_whitespace);
    let (target_specific, var_part) = match split_target_specific_lhs(lhs_no_op) {
        Some(rest) => (true, rest.trim_matches(is_make_ascii_whitespace)),
        None => (false, lhs_no_op),
    };
    if lhs_no_op.contains('$') {
        return classify_computed_makefile2_var(lhs_no_op, rhs, target_specific, is_shell_assign);
    }
    classify_plain_makefile2_var(
        var_part,
        rhs,
        target_specific,
        is_shell_assign,
        is_append_assign,
    )
}

fn is_make_conditional_directive(trimmed: &str) -> bool {
    for kw in ["ifeq", "ifneq"] {
        if let Some(rest) = trimmed.strip_prefix(kw)
            && rest
                .chars()
                .next()
                .is_some_and(|ch| is_make_ascii_whitespace(ch) || matches!(ch, '(' | '\'' | '"'))
        {
            return true;
        }
    }
    for kw in ["ifdef", "ifndef"] {
        if let Some(rest) = trimmed.strip_prefix(kw)
            && rest.chars().next().is_some_and(is_make_ascii_whitespace)
        {
            return true;
        }
    }
    for kw in ["else", "endif"] {
        if let Some(rest) = trimmed.strip_prefix(kw)
            && rest
                .chars()
                .next()
                .is_none_or(|ch| is_make_ascii_whitespace(ch) || ch == '#')
        {
            return true;
        }
    }
    false
}

fn is_unsafe_make_special_target(trimmed: &str) -> bool {
    for target in [".ONESHELL", ".IGNORE", ".DEFAULT", ".SECONDEXPANSION"] {
        if let Some(rest) = trimmed.strip_prefix(target)
            && rest
                .trim_start_matches(is_make_ascii_whitespace)
                .starts_with(':')
        {
            return true;
        }
    }
    false
}

fn is_make_include_directive(trimmed: &str) -> bool {
    let Some(first) = trimmed
        .split(is_make_ascii_whitespace)
        .find(|w| !w.is_empty())
    else {
        return false;
    };
    if !matches!(first, "include" | "-include" | "sinclude") {
        return false;
    }
    let rest = trimmed[first.len()..].trim_start_matches(is_make_ascii_whitespace);
    !rest.is_empty() && !rest.starts_with([':', '='])
}

fn classify_computed_makefile2_var(
    var_part: &str,
    rhs: &str,
    target_specific: bool,
    is_shell_assign: bool,
) -> AssignmentDisposition {
    let is_cmake_verbose_makesilent = !target_specific
        && !is_shell_assign
        && matches!(var_part, "$(VERBOSE)MAKESILENT" | "${VERBOSE}MAKESILENT")
        && is_safe_makesilent_value(rhs);
    if is_cmake_verbose_makesilent {
        AssignmentDisposition::SafeOrOther
    } else {
        AssignmentDisposition::UnsafeSensitive
    }
}

fn classify_plain_makefile2_var(
    var_part: &str,
    rhs: &str,
    target_specific: bool,
    is_shell_assign: bool,
    is_append_assign: bool,
) -> AssignmentDisposition {
    let words: Vec<&str> = var_part
        .split(is_make_ascii_whitespace)
        .filter(|w| !w.is_empty())
        .collect();
    let Some(&var_name) = words.last() else {
        return AssignmentDisposition::NotAssignment;
    };
    if !SENSITIVE_MAKE_VARS.contains(&var_name) {
        if !is_plain_var_ident(var_name) && target_specific {
            return AssignmentDisposition::NotAssignment;
        }
        return AssignmentDisposition::SafeOrOther;
    }
    let has_qualifiers = words.len() > 1;
    if target_specific || has_qualifiers || is_shell_assign {
        return AssignmentDisposition::UnsafeSensitive;
    }
    let safe = if var_name == "MAKESILENT" {
        is_safe_makesilent_value(rhs)
    } else if var_name == "SHELL" {
        !is_append_assign && is_safe_make_shell(rhs)
    } else {
        is_safe_make_override(var_name, rhs)
    };
    if safe {
        AssignmentDisposition::SafeOrOther
    } else {
        AssignmentDisposition::UnsafeSensitive
    }
}

fn is_safe_make_shell(val: &str) -> bool {
    val == "/bin/sh" || (cfg!(windows) && val.eq_ignore_ascii_case("cmd.exe"))
}

fn parse_define_directive_var(trimmed: &str) -> Option<&str> {
    let mut words = trimmed
        .split(is_make_ascii_whitespace)
        .filter(|w| !w.is_empty());
    while let Some(word) = words.next() {
        if matches!(word, "override" | "export" | "private") {
            continue;
        }
        if word == "define" {
            let next = words.next()?;
            return Some(next.trim_end_matches([':', '?', '+', '!', '=']));
        }
        return None;
    }
    None
}

fn advance_make_var_ref(bytes: &[u8], i: usize, stack: &mut Vec<u8>) -> Option<usize> {
    if bytes[i] == b'\\' {
        return Some(i + 2);
    }
    if bytes[i] == b'$' && matches!(bytes.get(i + 1), Some(b'(' | b'{')) {
        stack.push(if bytes[i + 1] == b'(' { b')' } else { b'}' });
        return Some(i + 2);
    }
    if stack.last() == Some(&bytes[i]) {
        stack.pop();
        return Some(i + 1);
    }
    None
}

fn is_win_drive_colon(bytes: &[u8], i: usize) -> bool {
    i >= 1
        && bytes[i - 1].is_ascii_alphabetic()
        && (i == 1 || bytes[i - 2].is_ascii_whitespace())
        && bytes.get(i + 1).is_some_and(|b| matches!(b, b'/' | b'\\'))
}

fn find_assignment_equals(trimmed: &str) -> Option<usize> {
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut stack = Vec::new();
    while i < bytes.len() {
        if let Some(next) = advance_make_var_ref(bytes, i, &mut stack) {
            i = next;
            continue;
        }
        if stack.is_empty() && bytes[i] == b'=' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn split_target_specific_lhs(lhs: &str) -> Option<&str> {
    let bytes = lhs.as_bytes();
    let mut i = 0usize;
    let mut stack = Vec::new();
    let mut last_colon = None;
    while i < bytes.len() {
        if let Some(next) = advance_make_var_ref(bytes, i, &mut stack) {
            i = next;
            continue;
        }
        if stack.is_empty() && bytes[i] == b':' && !is_win_drive_colon(bytes, i) {
            last_colon = Some(i);
        }
        i += 1;
    }
    last_colon.map(|pos| &lhs[pos + 1..])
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

fn is_safe_makesilent_value(val: &str) -> bool {
    split_recipe_tokens(val).iter().all(|tok| {
        matches!(
            tok.as_str(),
            "-s" | "--silent" | "--quiet" | "--no-print-directory"
        )
    })
}

fn has_make_function_call(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'$' {
            if bytes[i + 1] == b'$' {
                i += 2;
                continue;
            }
            if matches!(bytes[i + 1], b'(' | b'{') && is_make_func_open(&bytes[i + 2..]) {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_make_func_open(rest: &[u8]) -> bool {
    let name_len = rest
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        .count();
    if name_len == 0 {
        return false;
    }
    let name = &rest[..name_len];
    let after = rest.get(name_len).copied();
    matches!(after, Some(b' ' | b'\t'))
        || (name == b"eval" && matches!(after, Some(b',' | b')' | b'}')))
}

fn contains_make_expansion(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                i += 2;
                continue;
            }
            return true;
        }
        i += 1;
    }
    false
}

fn is_safe_make_override(var_name: &str, val: &str) -> bool {
    match var_name {
        "MAKE" => {
            let tokens = split_recipe_tokens(val);
            tokens.len() == 1 && recipe_is_recursive_make(&tokens)
        }
        "MAKEFILES" => val.is_empty(),
        ".SHELLFLAGS" | ".RECIPEPREFIX" | ".ONESHELL" => false,
        _ => is_safe_makesilent_value(val),
    }
}

fn verify_makefile2_rule_dispatch(mf2: &Makefile2, dir_token: &str) -> bool {
    if !mf2.makesilent_safe {
        return false;
    }
    let rule_key = make_target_lookup_key(&format!("{dir_token}/rule"));
    let Some(lines) = mf2.recipes.get(&rule_key) else {
        return false;
    };
    let expected_all = format!("{dir_token}/all");
    let mut saw_expected = false;
    for recipe in lines {
        if has_make_function_call(recipe) {
            return false;
        }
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
    if !mf2.makesilent_safe {
        return false;
    }
    let all_key = make_target_lookup_key(&format!("{dir_token}/all"));
    let expected_build_make = format!("{dir_token}/build.make");
    let expected_build_goal = format!("{dir_token}/build");
    let expected_goal_prefix = format!("{dir_token}/");
    let Some(lines) = mf2.recipes.get(&all_key) else {
        return false;
    };
    let mut saw_build_goal = false;
    for recipe in lines {
        if has_make_function_call(recipe) {
            return false;
        }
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
    let mut stack = Vec::new();
    while i < bytes.len() {
        if let Some(next) = advance_make_var_ref(bytes, i, &mut stack) {
            i = next;
            continue;
        }
        if !stack.is_empty() {
            i += 1;
            continue;
        }
        if bytes[i] == b'=' {
            return None;
        }
        if bytes[i] == b':' && !is_win_drive_colon(bytes, i) {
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

struct MakeObjectNode {
    path: PathBuf,
    deps: BTreeMap<PathBuf, Vec<PathBuf>>,
    compile_command: Option<String>,
}

struct MakeTargetGraph {
    is_root: bool,
    concrete_outputs: Vec<PathBuf>,
    objects: Vec<MakeObjectNode>,
    link_deps: BTreeSet<PathBuf>,
}

struct MakeFreshnessCtx<'a> {
    project_root: &'a Path,
    abs_build: &'a Path,
    graphs: &'a [MakeTargetGraph],
    resolved_exe: &'a Path,
    exe_mtime: SystemTime,
    name: &'a str,
}

pub(super) fn verify_unix_makefiles_freshness(
    req: &super::FreshnessCheck<'_>,
    mf2: &Makefile2,
    resolved_exe: &Path,
    probe_cache: &mut ObjectDepProbeCache,
) -> Result<(), PortError> {
    let exe_mtime = fs::metadata(resolved_exe)
        .and_then(|meta| meta.modified())
        .map_err(|err| {
            PortError::new(format!(
                "cannot read timestamp of built executable {} for ctest {:?}: {err}",
                resolved_exe.display(),
                req.name
            ))
        })?;
    let (root_dir_token, _) = resolve_makefile2_target_dir(req.abs_build, mf2, req.target)?;
    let closure = collect_makefile2_closure(req.abs_build, mf2, &root_dir_token)?;
    let mut graphs = Vec::with_capacity(closure.len());
    for dir_token in closure {
        let is_root = dir_token == root_dir_token;
        graphs.push(parse_make_target_graph(
            req.abs_build,
            &dir_token,
            is_root,
            resolved_exe,
        )?);
    }
    let ctx = MakeFreshnessCtx {
        project_root: req.project_root,
        abs_build: req.abs_build,
        graphs: &graphs,
        resolved_exe,
        exe_mtime,
        name: req.name,
    };

    for input in req.matched_inputs {
        verify_make_input_freshness(&ctx, input, probe_cache)?;
    }
    Ok(())
}

fn verify_make_input_freshness(
    ctx: &MakeFreshnessCtx<'_>,
    input: &Path,
    probe_cache: &mut ObjectDepProbeCache,
) -> Result<(), PortError> {
    let Some(input_mtime) = input_modified_time(input) else {
        return Ok(());
    };
    let input_key = canonical_key(input);
    let (mut matched_any_object, refreshed_deps) = verify_make_direct_objects(
        ctx.project_root,
        ctx.graphs,
        input,
        &input_key,
        input_mtime,
        ctx.name,
    )?;
    verify_make_consumer_link_freshness(
        ctx.graphs,
        refreshed_deps,
        ctx.resolved_exe,
        ctx.exe_mtime,
        input,
        ctx.name,
    )?;
    matched_any_object |=
        verify_unmatched_make_objects(ctx, input, &input_key, input_mtime, probe_cache)?;
    if !matched_any_object {
        verify_unmatched_make_artifacts(
            ctx.graphs,
            ctx.resolved_exe,
            ctx.exe_mtime,
            input,
            input_mtime,
            ctx.name,
        )?;
    }
    Ok(())
}

fn verify_make_direct_objects(
    project_root: &Path,
    graphs: &[MakeTargetGraph],
    input: &Path,
    input_key: &Path,
    input_mtime: SystemTime,
    name: &str,
) -> Result<(bool, VecDeque<(PathBuf, SystemTime)>), PortError> {
    let mut matched_any = false;
    let mut refreshed_deps = VecDeque::new();
    for graph in graphs {
        for obj in &graph.objects {
            let Some(raw_paths) = obj.deps.get(input_key) else {
                continue;
            };
            matched_any = true;
            let obj_mtime = read_object_mtime(&obj.path, input, name)?;
            let effective_time =
                effective_recorded_dep_time(project_root, input, input_mtime, raw_paths);
            if effective_time > obj_mtime {
                return Err(PortError::new(format!(
                    "built object {} for ctest {name:?} predates changed input {}; rebuild did not refresh the object",
                    obj.path.display(),
                    input.display()
                )));
            }
            refreshed_deps.push_back((canonical_key(&obj.path), obj_mtime));
            verify_graph_outputs_after_object(graph, obj_mtime, input, name, &mut refreshed_deps)?;
        }
    }
    Ok((matched_any, refreshed_deps))
}

fn verify_graph_outputs_after_object(
    graph: &MakeTargetGraph,
    obj_mtime: SystemTime,
    input: &Path,
    name: &str,
    refreshed_deps: &mut VecDeque<(PathBuf, SystemTime)>,
) -> Result<(), PortError> {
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
    Ok(())
}

fn verify_unmatched_make_objects(
    ctx: &MakeFreshnessCtx<'_>,
    input: &Path,
    input_key: &Path,
    input_mtime: SystemTime,
    probe_cache: &mut ObjectDepProbeCache,
) -> Result<bool, PortError> {
    let mut matched_alias = false;
    for graph in ctx.graphs {
        for obj in &graph.objects {
            if obj.deps.contains_key(input_key) {
                continue;
            }
            let obj_mtime = read_object_mtime(&obj.path, input, ctx.name)?;
            let probe_req = ObjectProbeRequest {
                obj_path: &obj.path,
                obj_mtime,
                input,
                input_key,
                input_mtime,
                historical_deps: Some(&obj.deps),
                test_name: ctx.name,
            };
            if probe_cache.verify_object_excludes_input(&probe_req, || {
                let raw = obj.compile_command.as_deref().ok_or_else(|| {
                    PortError::new(format!(
                        "cannot locate compile command in build.make for {}",
                        obj.path.display()
                    ))
                })?;
                parse_make_probe_command(ctx.abs_build, raw)
            })? {
                matched_alias = true;
                let mut refreshed = VecDeque::new();
                refreshed.push_back((canonical_key(&obj.path), obj_mtime));
                verify_graph_outputs_after_object(
                    graph,
                    obj_mtime,
                    input,
                    ctx.name,
                    &mut refreshed,
                )?;
                verify_make_consumer_link_freshness(
                    ctx.graphs,
                    refreshed,
                    ctx.resolved_exe,
                    ctx.exe_mtime,
                    input,
                    ctx.name,
                )?;
            }
        }
    }
    Ok(matched_alias)
}

/// Parses a `build.make` compile recipe into an explicit `(cwd, argv)` without invoking a shell.
/// Recognizes ONLY the exact CMake subdirectory prefix `cd <dir> && <rest>` where `<dir>` stays
/// inside `abs_build`; all other compound or shell-operator forms remain rejected downstream.
fn parse_make_probe_command(abs_build: &Path, expanded: &str) -> Result<ProbeCommand, PortError> {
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

fn verify_unmatched_make_artifacts(
    graphs: &[MakeTargetGraph],
    resolved_exe: &Path,
    exe_mtime: SystemTime,
    input: &Path,
    input_mtime: SystemTime,
    name: &str,
) -> Result<(), PortError> {
    if input_mtime > exe_mtime {
        return Err(PortError::new(format!(
            "built executable {} for ctest {name:?} predates changed input {}; rebuild did not refresh the binary",
            resolved_exe.display(),
            input.display()
        )));
    }
    for graph in graphs {
        for obj in &graph.objects {
            let obj_mtime = read_object_mtime(&obj.path, input, name)?;
            if input_mtime > obj_mtime {
                return Err(PortError::new(format!(
                    "built object {} for ctest {name:?} predates changed input {}; cannot prove freshness",
                    obj.path.display(),
                    input.display()
                )));
            }
        }
    }
    Ok(())
}

fn read_object_mtime(obj_path: &Path, input: &Path, name: &str) -> Result<SystemTime, PortError> {
    fs::metadata(obj_path)
        .and_then(|meta| meta.modified())
        .map_err(|_| {
            PortError::new(format!(
                "built object {} for ctest {name:?} is missing after build; cannot prove freshness for {}",
                obj_path.display(),
                input.display()
            ))
        })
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

struct MakeFlagsTable {
    global: HashMap<String, String>,
    per_target: HashMap<String, HashMap<String, String>>,
}

fn load_make_flags(target_dir: &Path) -> MakeFlagsTable {
    let mut table = MakeFlagsTable {
        global: HashMap::new(),
        per_target: HashMap::new(),
    };
    let Ok(text) = fs::read_to_string(target_dir.join("flags.make")) else {
        return table;
    };
    parse_make_vars_into(&text, &mut table);
    table
}

fn parse_make_vars_into(text: &str, table: &mut MakeFlagsTable) {
    for line in join_make_continuations(text) {
        if line.starts_with('\t') {
            continue;
        }
        let trimmed = line.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(eq_pos) = find_assignment_equals(trimmed) else {
            continue;
        };
        let lhs_no_op = trimmed[..eq_pos]
            .trim_end_matches([':', '?', '+', '!'])
            .trim_matches(is_make_ascii_whitespace);
        let rhs = trimmed[eq_pos + 1..].trim_matches(is_make_ascii_whitespace);
        if let Some(after_colon) = split_target_specific_lhs(lhs_no_op) {
            let target_part = &lhs_no_op[..lhs_no_op.len() - after_colon.len() - 1];
            let var_name = after_colon.trim_matches(is_make_ascii_whitespace);
            if is_plain_var_ident(var_name) {
                for target in split_make_words(target_part) {
                    table
                        .per_target
                        .entry(make_target_lookup_key(&target))
                        .or_default()
                        .insert(var_name.to_owned(), rhs.to_owned());
                }
            }
        } else if is_plain_var_ident(lhs_no_op) {
            table.global.insert(lhs_no_op.to_owned(), rhs.to_owned());
        }
    }
}

fn is_plain_var_ident(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn extract_make_compile_command(
    rule_target: &str,
    recipes: &[String],
    flags: &MakeFlagsTable,
) -> Option<String> {
    let target_key = make_target_lookup_key(rule_target);
    let target_vars = flags.per_target.get(&target_key);
    for recipe in recipes {
        let trimmed = recipe.trim_matches(is_make_ascii_whitespace);
        let cleaned = trimmed.trim_start_matches(['@', '+', '-']);
        if cleaned.is_empty()
            || cleaned.starts_with("$(CMAKE_COMMAND)")
            || cleaned.starts_with("${CMAKE_COMMAND}")
            || cleaned.starts_with("echo ")
        {
            continue;
        }
        let expanded = expand_make_vars(cleaned, target_vars, &flags.global)?;
        if split_recipe_tokens(&expanded).iter().any(|t| t == "-c") {
            return Some(expanded);
        }
    }
    None
}

fn expand_make_vars(
    input: &str,
    target_vars: Option<&HashMap<String, String>>,
    global_vars: &HashMap<String, String>,
) -> Option<String> {
    let mut current = input.to_owned();
    for _ in 0..4 {
        let (next, changed) = expand_make_vars_once(&current, target_vars, global_vars)?;
        current = next;
        if !changed {
            break;
        }
    }
    if current.contains("$(") || current.contains("${") {
        return None;
    }
    Some(current)
}

fn expand_make_vars_once(
    input: &str,
    target_vars: Option<&HashMap<String, String>>,
    global_vars: &HashMap<String, String>,
) -> Option<(String, bool)> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut changed = false;
    while i < bytes.len() {
        if bytes[i] == b'$' && matches!(bytes.get(i + 1), Some(b'(' | b'{')) {
            let close = if bytes[i + 1] == b'(' { b')' } else { b'}' };
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end] != close {
                end += 1;
            }
            if end >= bytes.len() {
                return None;
            }
            let name = &input[start..end];
            let val = target_vars
                .and_then(|map| map.get(name))
                .or_else(|| global_vars.get(name))?;
            out.push_str(val);
            changed = true;
            i = end + 1;
        } else {
            let ch = input[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Some((out, changed))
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

    let mut extra_obj_deps: BTreeMap<PathBuf, BTreeMap<PathBuf, Vec<PathBuf>>> = BTreeMap::new();
    for dep_file in [
        target_dir.join("compiler_depend.make"),
        target_dir.join("depend.make"),
    ] {
        if let Ok(text) = fs::read_to_string(&dep_file) {
            collect_make_depfile_edges(abs_build, subdir_base, &text, &mut extra_obj_deps)?;
        }
    }

    let objects = build_make_object_nodes(
        abs_build,
        subdir_base,
        &parsed,
        &extra_obj_deps,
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
    let mut phony_targets: Vec<String> = Vec::new();
    let mut recipe_targets: Vec<String> = Vec::new();
    let mut rule_recipes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut candidate_outputs: Vec<String> = Vec::new();
    let mut rule_deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current_rule_targets: Vec<String> = Vec::new();

    for line in join_make_continuations(make_text) {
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
                .any(|word| same_target_token(&word.replace('\\', "/"), build_marker))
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
    ParsedBuildMake {
        phony_targets,
        recipe_targets,
        rule_recipes,
        candidate_outputs,
        rule_deps,
    }
}

fn build_make_object_nodes(
    abs_build: &Path,
    subdir_base: &Path,
    parsed: &ParsedBuildMake,
    extra_obj_deps: &BTreeMap<PathBuf, BTreeMap<PathBuf, Vec<PathBuf>>>,
    flags_table: &MakeFlagsTable,
) -> Result<Vec<MakeObjectNode>, PortError> {
    let mut objects = Vec::new();
    for (rule_target, prereqs) in &parsed.rule_deps {
        if !is_object_target(rule_target) || !parsed.recipe_targets.contains(rule_target) {
            continue;
        }
        let obj_path = resolve_build_artifact(abs_build, rule_target);
        let obj_key = canonical_key(&obj_path);
        let mut deps: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        for prereq in prereqs {
            let (key, raw) = resolve_make_dep_entry(abs_build, subdir_base, prereq)?;
            deps.entry(key).or_default().push(raw);
        }
        if let Some(from_depend_make) = extra_obj_deps.get(&obj_key) {
            merge_dep_map(&mut deps, from_depend_make);
        }
        let recipes = parsed
            .rule_recipes
            .get(rule_target)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let dot_d = PathBuf::from(format!("{}.d", obj_path.to_string_lossy()));
        if let Ok(text) = fs::read_to_string(&dot_d) {
            let mut per_obj = BTreeMap::new();
            collect_make_depfile_edges(abs_build, subdir_base, &text, &mut per_obj)?;
            for dep_map in per_obj.values() {
                merge_dep_map(&mut deps, dep_map);
            }
        }
        let compile_command = extract_make_compile_command(rule_target, recipes, flags_table);
        objects.push(MakeObjectNode {
            path: obj_path,
            deps,
            compile_command,
        });
    }
    Ok(objects)
}

fn merge_dep_map(dst: &mut BTreeMap<PathBuf, Vec<PathBuf>>, src: &BTreeMap<PathBuf, Vec<PathBuf>>) {
    for (key, raws) in src {
        dst.entry(key.clone())
            .or_default()
            .extend(raws.iter().cloned());
    }
}

fn collect_make_link_deps(
    abs_build: &Path,
    subdir_base: &Path,
    is_root: bool,
    resolved_exe: &Path,
    concrete_outputs: &[PathBuf],
    rule_deps: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeSet<PathBuf>, PortError> {
    let mut link_deps = BTreeSet::new();
    for (rule_target, prereqs) in rule_deps {
        let matches_consumer = (is_root
            && artifact_matches_abs(abs_build, rule_target, resolved_exe))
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

/// Resolves a Make dependency path against its actual working directory (`abs_build`, then
/// `subdir_base`) using filesystem canonicalization BEFORE any lexical `..` collapse so
/// symlinked parent traversals such as `link/../a.hpp` resolve to their real physical target,
/// while retaining the uncanonicalized candidate path for symlink and ancestor freshness checks.
fn resolve_make_dep_entry(
    abs_build: &Path,
    subdir_base: &Path,
    raw: &str,
) -> Result<(PathBuf, PathBuf), PortError> {
    let path = Path::new(raw);
    if path.is_absolute() || has_drive_prefix(raw) {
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
        return Ok((
            canonical_key_from_canonical(normalize(path)),
            path.to_path_buf(),
        ));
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

fn collect_make_depfile_edges(
    abs_build: &Path,
    subdir_base: &Path,
    text: &str,
    out: &mut BTreeMap<PathBuf, BTreeMap<PathBuf, Vec<PathBuf>>>,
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
