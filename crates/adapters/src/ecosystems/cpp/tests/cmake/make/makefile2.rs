//! `CMakeFiles/Makefile2` parsing, special-target validation, dispatch verification, and
//! target-dependency closure collection for Unix Makefiles builds.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;

use crate::ecosystems::output::normalize;

use super::super::{
    is_make_ascii_whitespace, join_make_continuations, resolve_build_artifact, same_target_token,
};
use super::vars::{
    AssignmentDisposition, DISALLOWED_MAKE_SPECIAL_TARGETS, MAKE_SPECIAL_TARGETS,
    contains_make_expansion, has_make_function_call, inspect_makefile2_assignment,
    is_make_conditional_directive, make_target_lookup_key, recipe_is_recursive_make,
    recipe_mentions_make_anywhere, split_make_header_and_recipe, split_make_rule_header_raw,
    split_make_words, split_recipe_tokens, strip_leading_dot_slashes,
};

pub(in crate::ecosystems::cpp::tests::cmake) struct Makefile2 {
    deps: HashMap<String, Vec<String>>,
    recipes: HashMap<String, Vec<String>>,
    makesilent_safe: bool,
}

struct Makefile2Builder {
    deps: HashMap<String, Vec<String>>,
    recipes: HashMap<String, Vec<String>>,
    recipe_owner: HashMap<String, usize>,
    makesilent_safe: bool,
    current_targets: Vec<String>,
    current_rule_id: usize,
}

impl Makefile2Builder {
    fn new() -> Self {
        Self {
            deps: HashMap::new(),
            recipes: HashMap::new(),
            recipe_owner: HashMap::new(),
            makesilent_safe: true,
            current_targets: Vec::new(),
            current_rule_id: 0,
        }
    }

    fn process_line(&mut self, line: &str) {
        if line.starts_with('\t') && !self.current_targets.is_empty() {
            self.record_recipe_line(line);
            return;
        }
        let (header_raw, inline_recipe) = split_make_header_and_recipe(line);
        let trimmed = header_raw.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() {
            return;
        }
        if inline_recipe.is_none() && matches!(trimmed, "$(VERBOSE).SILENT:" | "${VERBOSE}.SILENT:")
        {
            self.current_targets.clear();
            return;
        }
        self.process_directive_or_rule(trimmed, inline_recipe);
    }

    fn record_recipe_line(&mut self, line: &str) {
        let rule_id = self.current_rule_id;
        let mut conflict = false;
        for rule_target in &self.current_targets {
            let owner = *self
                .recipe_owner
                .entry(rule_target.clone())
                .or_insert(rule_id);
            if owner != rule_id {
                conflict = true;
            }
            self.recipes
                .entry(rule_target.clone())
                .or_default()
                .push(line.to_owned());
        }
        if conflict {
            self.mark_unsafe();
        }
    }

    fn process_directive_or_rule(&mut self, trimmed: &str, inline_recipe: Option<&str>) {
        if is_make_conditional_directive(trimmed) {
            self.mark_unsafe();
            return;
        }
        match inspect_makefile2_assignment(trimmed) {
            AssignmentDisposition::UnsafeSensitive => self.mark_unsafe(),
            AssignmentDisposition::SafeOrOther => self.current_targets.clear(),
            AssignmentDisposition::NotAssignment => {
                self.process_rule_or_other(trimmed, inline_recipe);
            }
        }
    }

    fn process_rule_or_other(&mut self, trimmed: &str, inline_recipe: Option<&str>) {
        let Some((lhs, rhs)) = split_make_rule_header_raw(trimmed) else {
            if trimmed.contains('$') {
                self.makesilent_safe = false;
            }
            self.current_targets.clear();
            return;
        };
        if contains_make_expansion(lhs) || contains_make_expansion(rhs) {
            self.mark_unsafe();
            return;
        }
        let lhs_words = split_make_words(lhs);
        if has_disallowed_special_target(&lhs_words) {
            self.mark_unsafe();
            return;
        }
        let any_special = lhs_words.iter().any(|tok| is_allowed_special_target(tok));
        if any_special {
            if lhs_words.iter().all(|tok| is_allowed_special_target(tok)) {
                self.finish_allowed_special_target(inline_recipe);
            } else {
                self.mark_unsafe();
            }
            return;
        }
        self.record_rule_targets(lhs_words, rhs, inline_recipe);
    }

    fn finish_allowed_special_target(&mut self, inline_recipe: Option<&str>) {
        if inline_recipe.is_some_and(has_make_function_call) {
            self.mark_unsafe();
        } else {
            self.current_targets.clear();
        }
    }

    fn record_rule_targets(
        &mut self,
        lhs_words: Vec<String>,
        rhs: &str,
        inline_recipe: Option<&str>,
    ) {
        let lhs_keys: Vec<String> = lhs_words
            .into_iter()
            .map(|tok| make_target_lookup_key(&tok))
            .collect();
        let rhs_words = split_make_words(rhs);
        for rule_target in &lhs_keys {
            self.deps
                .entry(rule_target.clone())
                .or_default()
                .extend(rhs_words.iter().cloned());
        }
        self.current_rule_id += 1;
        self.current_targets = lhs_keys;
        if let Some(recipe) = inline_recipe {
            if has_make_function_call(recipe) {
                self.mark_unsafe();
            } else {
                self.record_recipe_line(recipe);
            }
        }
    }

    fn mark_unsafe(&mut self) {
        self.makesilent_safe = false;
        self.current_targets.clear();
    }

    fn finish(self) -> Makefile2 {
        Makefile2 {
            deps: self.deps,
            recipes: self.recipes,
            makesilent_safe: self.makesilent_safe,
        }
    }
}

fn is_special_target_token(tok: &str, list: &[&str]) -> bool {
    let slash = tok.replace('\\', "/");
    let stripped = strip_leading_dot_slashes(&slash);
    if list.contains(&stripped) {
        return true;
    }
    let lex = normalize(Path::new(&slash))
        .to_string_lossy()
        .replace('\\', "/");
    list.contains(&lex.as_str())
}

fn is_allowed_special_target(tok: &str) -> bool {
    is_special_target_token(tok, MAKE_SPECIAL_TARGETS)
}

fn has_disallowed_special_target(lhs_words: &[String]) -> bool {
    lhs_words
        .iter()
        .any(|tok| is_special_target_token(tok, DISALLOWED_MAKE_SPECIAL_TARGETS))
}

pub(in crate::ecosystems::cpp::tests::cmake) fn parse_makefile2(
    abs_build: &Path,
) -> Result<Makefile2, PortError> {
    let mf2_path = abs_build.join("CMakeFiles").join("Makefile2");
    if !mf2_path.is_file() {
        return Err(PortError::new(format!(
            "active Unix Makefiles build at {} is missing CMakeFiles/Makefile2; cannot verify target dispatch",
            abs_build.display()
        )));
    }
    let text = fs::read_to_string(&mf2_path)
        .map_err(|err| PortError::new(format!("cannot read {}: {err}", mf2_path.display())))?;
    let mut builder = Makefile2Builder::new();
    for line in join_make_continuations(&text) {
        builder.process_line(&line);
    }
    Ok(builder.finish())
}

pub(super) fn resolve_makefile2_target_dir(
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
    let rule_dirs = collect_unique_rule_dirs(rule_prereqs);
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

fn collect_unique_rule_dirs(prereqs: &[String]) -> Vec<String> {
    let mut rule_dirs = Vec::new();
    for prereq in prereqs {
        let norm_prereq = prereq.replace('\\', "/");
        let Some(dir_token) = norm_prereq.strip_suffix("/rule") else {
            continue;
        };
        if !rule_dirs.iter().any(|existing| existing == dir_token) {
            rule_dirs.push(dir_token.to_owned());
        }
    }
    rule_dirs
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
        match verify_rule_recipe_line(recipe, mf2.makesilent_safe, &expected_all) {
            RecipeCheck::Matched => saw_expected = true,
            RecipeCheck::Benign => {}
            RecipeCheck::Invalid => return false,
        }
    }
    saw_expected
}

enum RecipeCheck {
    Matched,
    Benign,
    Invalid,
}

fn verify_rule_recipe_line(recipe: &str, makesilent_safe: bool, expected_all: &str) -> RecipeCheck {
    if has_make_function_call(recipe) {
        return RecipeCheck::Invalid;
    }
    let tokens = split_recipe_tokens(recipe);
    if !recipe_is_recursive_make(&tokens) {
        return if recipe_mentions_make_anywhere(&tokens) {
            RecipeCheck::Invalid
        } else {
            RecipeCheck::Benign
        };
    }
    let Some((manifest, goals)) = parse_recursive_make_invocation(&tokens, makesilent_safe) else {
        return RecipeCheck::Invalid;
    };
    if !same_target_token(&manifest.replace('\\', "/"), "CMakeFiles/Makefile2") {
        return RecipeCheck::Invalid;
    }
    if goals.len() != 1 || !same_target_token(&goals[0].replace('\\', "/"), expected_all) {
        return RecipeCheck::Invalid;
    }
    RecipeCheck::Matched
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
        match verify_all_recipe_line(
            recipe,
            mf2.makesilent_safe,
            &expected_build_make,
            &expected_build_goal,
            &expected_goal_prefix,
        ) {
            RecipeCheck::Matched => saw_build_goal = true,
            RecipeCheck::Benign => {}
            RecipeCheck::Invalid => return false,
        }
    }
    saw_build_goal && resolve_build_artifact(abs_build, &expected_build_make).is_file()
}

fn verify_all_recipe_line(
    recipe: &str,
    makesilent_safe: bool,
    expected_build_make: &str,
    expected_build_goal: &str,
    expected_goal_prefix: &str,
) -> RecipeCheck {
    if has_make_function_call(recipe) {
        return RecipeCheck::Invalid;
    }
    let tokens = split_recipe_tokens(recipe);
    if !recipe_is_recursive_make(&tokens) {
        return if recipe_mentions_make_anywhere(&tokens) {
            RecipeCheck::Invalid
        } else {
            RecipeCheck::Benign
        };
    }
    let Some((manifest, goals)) = parse_recursive_make_invocation(&tokens, makesilent_safe) else {
        return RecipeCheck::Invalid;
    };
    if !same_target_token(&manifest.replace('\\', "/"), expected_build_make) || goals.len() != 1 {
        return RecipeCheck::Invalid;
    }
    let goal_norm = goals[0].replace('\\', "/");
    if same_target_token(&goal_norm, expected_build_goal) {
        RecipeCheck::Matched
    } else if goal_norm.starts_with(expected_goal_prefix) {
        RecipeCheck::Benign
    } else {
        RecipeCheck::Invalid
    }
}

fn contains_make_recipe_shell_op(tok: &str) -> bool {
    matches!(tok, ";" | "&&" | "||" | "|" | "&" | ">" | ">>" | "<")
        || tok.contains([';', '|', '&', '>', '<', '`'])
}

enum MakeArgStep {
    Manifest(String, usize),
    Ignore(usize),
    Goal(String),
    Reject,
}

fn parse_recursive_make_arg(tokens: &[String], idx: usize, makesilent_safe: bool) -> MakeArgStep {
    let tok = tokens[idx].as_str();
    if contains_make_recipe_shell_op(tok) {
        return MakeArgStep::Reject;
    }
    if let Some(step) = parse_manifest_flag_arg(tokens, idx) {
        return step;
    }
    if matches!(tok, "-s" | "--silent" | "--quiet" | "--no-print-directory") {
        return MakeArgStep::Ignore(1);
    }
    if matches!(tok, "$(MAKESILENT)" | "${MAKESILENT}") {
        return if makesilent_safe {
            MakeArgStep::Ignore(1)
        } else {
            MakeArgStep::Reject
        };
    }
    if is_disallowed_make_arg(tok) {
        return MakeArgStep::Reject;
    }
    MakeArgStep::Goal(tok.to_owned())
}

fn parse_manifest_flag_arg(tokens: &[String], idx: usize) -> Option<MakeArgStep> {
    let tok = tokens[idx].as_str();
    if matches!(tok, "-f" | "--file" | "--makefile") {
        let next = tokens
            .get(idx + 1)
            .filter(|n| !contains_make_recipe_shell_op(n));
        return Some(next.map_or(MakeArgStep::Reject, |n| MakeArgStep::Manifest(n.clone(), 2)));
    }
    tok.strip_prefix("-f")
        .or_else(|| tok.strip_prefix("--file="))
        .or_else(|| tok.strip_prefix("--makefile="))
        .filter(|rest| !rest.is_empty())
        .map(|rest| MakeArgStep::Manifest(rest.to_owned(), 1))
}

fn is_disallowed_make_arg(tok: &str) -> bool {
    tok.starts_with('-') || tok.starts_with("$(") || tok.starts_with("${") || tok.contains('=')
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
        match parse_recursive_make_arg(tokens, idx, makesilent_safe) {
            MakeArgStep::Manifest(path, step) => {
                if manifest.is_some() {
                    return None;
                }
                manifest = Some(path);
                idx += step;
            }
            MakeArgStep::Ignore(step) => idx += step,
            MakeArgStep::Goal(goal) => {
                goals.push(goal);
                idx += 1;
            }
            MakeArgStep::Reject => return None,
        }
    }
    (!goals.is_empty()).then_some((manifest?, goals))
}

pub(super) fn collect_makefile2_closure(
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
        enqueue_makefile2_prereqs(
            abs_build,
            mf2,
            prereqs,
            MAX_MAKE_TARGETS,
            &mut visited,
            &mut queue,
        )?;
    }
    Ok(out)
}

fn enqueue_makefile2_prereqs(
    abs_build: &Path,
    mf2: &Makefile2,
    prereqs: &[String],
    max_targets: usize,
    visited: &mut BTreeSet<String>,
    queue: &mut VecDeque<(String, bool)>,
) -> Result<(), PortError> {
    for prereq in prereqs {
        let norm = prereq.replace('\\', "/");
        let Some(dep_dir_token) = norm.strip_suffix("/all") else {
            continue;
        };
        let dep_key = make_target_lookup_key(dep_dir_token);
        if visited.contains(&dep_key) {
            continue;
        }
        if visited.len() >= max_targets {
            return Err(PortError::new(format!(
                "CMakeFiles/Makefile2 dependency graph exceeds {max_targets} targets; cannot prove freshness"
            )));
        }
        let has_build_make = if verify_makefile2_all_dispatch(abs_build, mf2, dep_dir_token) {
            true
        } else if is_makefile2_directory_aggregator(mf2, dep_dir_token) {
            false
        } else {
            return Err(PortError::new(format!(
                "reachable target {dep_dir_token}/all in CMakeFiles/Makefile2 has an unverifiable dispatch; cannot prove freshness"
            )));
        };
        visited.insert(dep_key);
        queue.push_back((dep_dir_token.to_owned(), has_build_make));
    }
    Ok(())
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
