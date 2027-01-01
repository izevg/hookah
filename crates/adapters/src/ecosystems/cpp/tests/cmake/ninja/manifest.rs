//! Ninja build manifest parsing, include/subninja graph loading, and Ninja lexical node keys.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;

use crate::ecosystems::cpp::compilation::database::canonical_key;

use super::super::cache::{has_drive_prefix, is_make_ascii_whitespace};
use super::super::freshness::resolve_build_artifact;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "unit/manifest.rs"]
mod unit;

pub(in crate::ecosystems::cpp::tests::cmake) struct NinjaBuildEdge {
    pub(super) outputs: Vec<String>,
    pub(super) implicit_outputs: Vec<String>,
    pub(super) rule: String,
    pub(super) inputs: Vec<String>,
    pub(super) implicit_inputs: Vec<String>,
    pub(super) order_only_inputs: Vec<String>,
    pub(super) has_depfile: bool,
}

/// Loads all Ninja build edges from `ninja_path` and its `include`/`subninja` closure inside
/// `abs_build`, returning `(edges, loaded_manifest_paths)`.
pub(super) fn load_ninja_build_edges(
    abs_build: &Path,
    ninja_path: &Path,
) -> Result<(Vec<NinjaBuildEdge>, Vec<PathBuf>), PortError> {
    const MAX_NINJA_FILES: usize = 4_096;
    let build_key = canonical_key(abs_build);
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(canonical_key(ninja_path));
    queue.push_back(ninja_path.to_path_buf());
    let mut edges = Vec::new();
    let mut loaded_files = Vec::new();
    while let Some(path) = queue.pop_front() {
        let text = fs::read_to_string(&path)
            .map_err(|err| PortError::new(format!("cannot read {}: {err}", path.display())))?;
        loaded_files.push(path);
        let includes = parse_ninja_manifest_into(&text, &mut edges);
        enqueue_ninja_includes(
            abs_build,
            &build_key,
            includes,
            MAX_NINJA_FILES,
            &mut visited,
            &mut queue,
        )?;
    }
    Ok((edges, loaded_files))
}

fn enqueue_ninja_includes(
    abs_build: &Path,
    build_key: &Path,
    includes: Vec<String>,
    max_files: usize,
    visited: &mut BTreeSet<PathBuf>,
    queue: &mut VecDeque<PathBuf>,
) -> Result<(), PortError> {
    for inc in includes {
        let resolved = resolve_build_artifact(abs_build, &inc);
        let key = canonical_key(&resolved);
        if key.starts_with(build_key) && resolved.is_file() && visited.insert(key) {
            if visited.len() > max_files {
                return Err(PortError::new(format!(
                    "Ninja build manifest include graph exceeds {max_files} files; cannot verify build graph"
                )));
            }
            queue.push_back(resolved);
        }
    }
    Ok(())
}

fn parse_ninja_manifest_into(ninja_text: &str, edges: &mut Vec<NinjaBuildEdge>) -> Vec<String> {
    let mut includes = Vec::new();
    let mut lines = ninja_text.lines().peekable();
    let mut in_build_edge = false;
    while let Some(raw_line) = lines.next() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if in_build_edge && (line.starts_with(' ') || line.starts_with('\t')) {
            mark_edge_depfile_if_present(line, edges);
            continue;
        }
        in_build_edge = parse_top_level_ninja_stmt(line, &mut lines, edges, &mut includes);
    }
    includes
}

fn mark_edge_depfile_if_present(line: &str, edges: &mut [NinjaBuildEdge]) {
    let trimmed = line.trim_start_matches([' ', '\t']);
    if let Some(rest) = trimmed.strip_prefix("DEP_FILE")
        && rest.trim_start_matches([' ', '\t']).starts_with('=')
        && let Some(last) = edges.last_mut()
    {
        last.has_depfile = true;
    }
}

fn parse_top_level_ninja_stmt<'a>(
    line: &str,
    lines: &mut std::iter::Peekable<std::str::Lines<'a>>,
    edges: &mut Vec<NinjaBuildEdge>,
    includes: &mut Vec<String>,
) -> bool {
    let is_build = line.starts_with("build ");
    let is_include = line.starts_with("include ") || line.starts_with("subninja ");
    if !is_build && !is_include {
        return false;
    }
    let stmt = read_continued_ninja_stmt(line, lines);
    if is_build {
        if let Some(edge) = parse_one_ninja_edge(&stmt) {
            edges.push(edge);
            return true;
        }
        return false;
    }
    if let Some(rest) = stmt
        .strip_prefix("include ")
        .or_else(|| stmt.strip_prefix("subninja "))
        && let Some(path) = split_ninja_words(rest).into_iter().next()
    {
        includes.push(path);
    }
    false
}

fn read_continued_ninja_stmt<'a>(
    first_line: &str,
    lines: &mut std::iter::Peekable<std::str::Lines<'a>>,
) -> String {
    let mut stmt = first_line.to_owned();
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
    stmt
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

/// Computes Ninja's own lexical node identity, keeping relative nodes (`rel:...`), absolute
/// nodes (`abs:...`), and config-qualified targets (`cfg:...`) strictly disjoint.
pub(super) fn ninja_node_key(raw: &str) -> String {
    let norm = if cfg!(windows) {
        raw.replace('\\', "/")
    } else {
        raw.to_owned()
    };
    if is_config_qualified_node(&norm) {
        let body = normalize_win_case(norm);
        return format!("cfg:{body}");
    }
    let is_abs = norm.starts_with('/') || (cfg!(windows) && has_drive_prefix(&norm));
    let collapsed = if is_abs {
        canonicalize_abs_ninja_path(&norm)
    } else {
        canonicalize_rel_ninja_path(&norm)
    };
    let body = normalize_win_case(collapsed);
    if is_abs {
        format!("abs:{body}")
    } else {
        format!("rel:{body}")
    }
}

fn normalize_win_case(text: String) -> String {
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

fn canonicalize_abs_ninja_path(norm: &str) -> String {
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
    format!("{prefix}/{}", parts.join("/"))
}

fn canonicalize_rel_ninja_path(norm: &str) -> String {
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
