//! Make syntax classification, variable/assignment inspection, recipe tokenization, and
//! `flags.make` variable expansion helpers.

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use super::super::{is_make_ascii_whitespace, join_make_continuations};

pub(super) const MAKE_SPECIAL_TARGETS: &[&str] = &[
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

pub(super) const DISALLOWED_MAKE_SPECIAL_TARGETS: &[&str] = &[
    ".IGNORE",
    ".ONESHELL",
    ".DEFAULT",
    ".SECONDEXPANSION",
    ".EXPORT_ALL_VARIABLES",
    ".NOTPARALLEL",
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

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) enum AssignmentDisposition {
    UnsafeSensitive,
    SafeOrOther,
    NotAssignment,
}

/// Splits a non-recipe Make logical line into `(header, inline_recipe)` while stripping any
/// unescaped `#...` comment outside an inline recipe. When an unescaped rule colon (`:` or `::`,
/// not `:=`, `::=`, or a Windows drive letter) precedes any unescaped `=` and is followed by an
/// unescaped `;` before any `=`, everything from `;` onward is returned as `inline_recipe` and
/// excluded from `header` so inline recipe `=` tokens cannot be misclassified as assignments.
pub(super) fn split_make_header_and_recipe(line: &str) -> (&str, Option<&str>) {
    let bytes = line.as_bytes();
    let mut in_rule = false;
    for (i, byte) in top_level_bytes(line) {
        match byte {
            b'#' => return (&line[..i], None),
            b'=' => return (strip_make_comment(line), None),
            // For := and ::= the following '=' ends the scan before any recipe.
            b':' if !is_win_drive_colon(bytes, i) => in_rule = true,
            b';' if in_rule => return (&line[..i], Some(&line[i + 1..])),
            _ => {}
        }
    }
    (line, None)
}

fn rule_colon_rhs_start(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i + 1) == Some(&b'=') {
        return None;
    }
    if bytes.get(i + 1) == Some(&b':') {
        return (bytes.get(i + 2) != Some(&b'=')).then_some(i + 2);
    }
    Some(i + 1)
}

/// Strips an unescaped trailing `#...` comment from a non-recipe Make logical line while
/// preserving escaped `\#` (and `\\#` as a literal backslash followed by a comment).
pub(super) fn strip_make_comment(line: &str) -> &str {
    let mut bytes = line.bytes().enumerate().peekable();
    while let Some((i, byte)) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next_if(|&(_, next)| matches!(next, b'#' | b'\\'));
            }
            b'#' => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Strips repeated leading `./` (and extra `/` after `.`) from a slash-normalized Make target
/// token, matching GNU Make's target-name normalization (e.g. `./.IGNORE` -> `.IGNORE`).
pub(super) fn strip_leading_dot_slashes(mut token: &str) -> &str {
    while let Some(rest) = token.strip_prefix("./") {
        token = rest.trim_start_matches('/');
    }
    token
}

pub(super) fn make_target_lookup_key(token: &str) -> String {
    let slash = token.replace('\\', "/");
    let norm = strip_leading_dot_slashes(&slash);
    if cfg!(windows) {
        let lower = norm.to_ascii_lowercase();
        lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
    } else {
        norm.to_owned()
    }
}

/// Inspects a non-recipe `Makefile2` line for any `include` directive, computed Make function
/// expansion, assignment, `define`, qualifier-prefixed assignment (`override`, `export`,
/// `private`), target-specific assignment, or computed variable name affecting sensitive Make
/// execution variables.
pub(super) fn inspect_makefile2_assignment(trimmed: &str) -> AssignmentDisposition {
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

pub(super) fn is_make_conditional_directive(trimmed: &str) -> bool {
    starts_with_make_kw(trimmed, &["ifeq", "ifneq"], |ch| {
        is_make_ascii_whitespace(ch) || matches!(ch, '(' | '\'' | '"')
    }) || starts_with_make_kw(trimmed, &["ifdef", "ifndef"], is_make_ascii_whitespace)
        || starts_with_make_kw_opt(trimmed, &["else", "endif"], |ch| {
            is_make_ascii_whitespace(ch) || ch == '#'
        })
}

fn starts_with_make_kw(trimmed: &str, kws: &[&str], pred: impl Fn(char) -> bool) -> bool {
    kws.iter().any(|kw| {
        trimmed
            .strip_prefix(kw)
            .and_then(|rest| rest.chars().next())
            .is_some_and(&pred)
    })
}

fn starts_with_make_kw_opt(trimmed: &str, kws: &[&str], pred: impl Fn(char) -> bool) -> bool {
    kws.iter().any(|kw| {
        trimmed
            .strip_prefix(kw)
            .is_some_and(|rest| rest.chars().next().is_none_or(&pred))
    })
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
        return non_sensitive_disposition(var_name, target_specific);
    }
    if target_specific || words.len() > 1 || is_shell_assign {
        return AssignmentDisposition::UnsafeSensitive;
    }
    if is_safe_sensitive_var_value(var_name, rhs, is_append_assign) {
        AssignmentDisposition::SafeOrOther
    } else {
        AssignmentDisposition::UnsafeSensitive
    }
}

fn non_sensitive_disposition(var_name: &str, target_specific: bool) -> AssignmentDisposition {
    if !is_plain_var_ident(var_name) && target_specific {
        AssignmentDisposition::NotAssignment
    } else {
        AssignmentDisposition::SafeOrOther
    }
}

fn is_safe_sensitive_var_value(var_name: &str, rhs: &str, is_append_assign: bool) -> bool {
    match var_name {
        "SHELL" => !is_append_assign && is_safe_make_shell(rhs),
        "MAKE" => {
            let tokens = split_recipe_tokens(rhs);
            tokens.len() == 1 && recipe_is_recursive_make(&tokens)
        }
        "MAKEFILES" => rhs.is_empty(),
        ".SHELLFLAGS" | ".RECIPEPREFIX" | ".ONESHELL" => false,
        _ => is_safe_makesilent_value(rhs),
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

/// Only unescaped bytes outside variable references can delimit Make rules and assignments.
fn top_level_bytes(line: &str) -> impl Iterator<Item = (usize, u8)> + '_ {
    let mut bytes = line.bytes().enumerate().peekable();
    let mut stack = Vec::new();
    std::iter::from_fn(move || {
        while let Some((i, byte)) = bytes.next() {
            if byte == b'\\' {
                bytes.next();
            } else if byte == b'$'
                && let Some((_, open)) = bytes.next_if(|&(_, b)| matches!(b, b'(' | b'{'))
            {
                stack.push(if open == b'(' { b')' } else { b'}' });
            } else if stack.last() == Some(&byte) {
                stack.pop();
            } else if stack.is_empty() {
                return Some((i, byte));
            }
        }
        None
    })
}

fn is_win_drive_colon(bytes: &[u8], i: usize) -> bool {
    i >= 1
        && bytes[i - 1].is_ascii_alphabetic()
        && (i == 1 || bytes[i - 2].is_ascii_whitespace())
        && bytes.get(i + 1).is_some_and(|b| matches!(b, b'/' | b'\\'))
}

fn find_assignment_equals(trimmed: &str) -> Option<usize> {
    top_level_bytes(trimmed).find_map(|(i, b)| (b == b'=').then_some(i))
}

fn split_target_specific_lhs(lhs: &str) -> Option<&str> {
    top_level_bytes(lhs)
        .filter(|&(i, b)| b == b':' && !is_win_drive_colon(lhs.as_bytes(), i))
        .last()
        .map(|(pos, _)| &lhs[pos + 1..])
}

fn is_safe_makesilent_value(val: &str) -> bool {
    split_recipe_tokens(val).iter().all(|tok| {
        matches!(
            tok.as_str(),
            "-s" | "--silent" | "--quiet" | "--no-print-directory"
        )
    })
}

fn unescaped_dollars(text: &str) -> impl Iterator<Item = usize> + '_ {
    let mut bytes = text.bytes().enumerate().peekable();
    std::iter::from_fn(move || {
        while let Some((i, byte)) = bytes.next() {
            if byte == b'$' && bytes.next_if(|&(_, b)| b == b'$').is_none() {
                return Some(i);
            }
        }
        None
    })
}

pub(super) fn has_make_function_call(text: &str) -> bool {
    unescaped_dollars(text).any(|i| {
        matches!(&text.as_bytes()[i..], [b'$', b'(' | b'{', rest @ ..] if is_make_func_open(rest))
    })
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

pub(super) fn contains_make_expansion(text: &str) -> bool {
    unescaped_dollars(text).next().is_some()
}

pub(super) fn recipe_is_recursive_make(tokens: &[String]) -> bool {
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

pub(super) fn recipe_mentions_make_anywhere(tokens: &[String]) -> bool {
    tokens
        .iter()
        .any(|tok| tok.contains("$(MAKE)") || tok.contains("${MAKE}"))
}

pub(super) fn split_make_rule_header_raw(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let (i, marker) = top_level_bytes(line)
        .find(|&(i, b)| b == b'=' || (b == b':' && !is_win_drive_colon(bytes, i)))?;
    if marker == b'=' {
        return None;
    }
    let rhs_start = rule_colon_rhs_start(bytes, i)?;
    let lhs = line[..i].trim_matches(is_make_ascii_whitespace);
    (!lhs.is_empty()).then_some((lhs, &line[rhs_start..]))
}

pub(super) fn split_make_rule_header(line: &str) -> Option<(&str, &str)> {
    let (lhs, rhs) = split_make_rule_header_raw(line)?;
    (!MAKE_SPECIAL_TARGETS.contains(&lhs)).then_some((lhs, rhs))
}

pub(super) fn split_make_words(rhs: &str) -> Vec<String> {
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

pub(super) fn split_recipe_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            consume_quoted_char(ch, q, &mut chars, &mut quote, &mut cur);
        } else {
            consume_unquoted_char(ch, &mut chars, &mut quote, &mut cur, &mut out);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn consume_quoted_char(
    ch: char,
    q: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    quote: &mut Option<char>,
    cur: &mut String,
) {
    if ch == '\\' && q == '"' {
        if let Some(esc) = chars.next() {
            cur.push(esc);
        }
    } else if ch == q {
        *quote = None;
    } else {
        cur.push(ch);
    }
}

fn consume_unquoted_char(
    ch: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    quote: &mut Option<char>,
    cur: &mut String,
    out: &mut Vec<String>,
) {
    if ch == '\\' {
        if let Some(esc) = chars.next() {
            cur.push(esc);
        }
    } else if matches!(ch, '"' | '\'') {
        *quote = Some(ch);
    } else if is_make_ascii_whitespace(ch) {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    } else {
        cur.push(ch);
    }
}

pub(super) struct MakeFlagsTable {
    pub(super) global: HashMap<String, String>,
    pub(super) per_target: HashMap<String, HashMap<String, String>>,
}

pub(super) fn load_make_flags(target_dir: &Path) -> MakeFlagsTable {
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

pub(super) fn parse_make_vars_into(text: &str, table: &mut MakeFlagsTable) {
    for line in join_make_continuations(text) {
        if line.starts_with('\t') {
            continue;
        }
        let trimmed = strip_make_comment(&line).trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() {
            continue;
        }
        let Some(eq_pos) = find_assignment_equals(trimmed) else {
            continue;
        };
        let lhs_no_op = trimmed[..eq_pos]
            .trim_end_matches([':', '?', '+', '!'])
            .trim_matches(is_make_ascii_whitespace);
        let rhs = trimmed[eq_pos + 1..].trim_matches(is_make_ascii_whitespace);
        record_make_var_assignment(lhs_no_op, rhs, table);
    }
}

fn record_make_var_assignment(lhs_no_op: &str, rhs: &str, table: &mut MakeFlagsTable) {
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

fn is_plain_var_ident(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(super) fn extract_make_compile_command(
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
    (!current.contains("$(") && !current.contains("${")).then_some(current)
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
            let end = bytes[start..].iter().position(|&b| b == close)? + start;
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
