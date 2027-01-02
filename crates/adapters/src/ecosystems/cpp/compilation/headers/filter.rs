use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::ecosystems::output::normalize;

use super::{CompileEntry, escape_header_filter};

/// Builds a `clang-tidy --header-filter=...` regex that matches canonical absolute, normalized
/// absolute, unnormalized absolute (`<tu_dir>/../include/a.hpp` and `<entry_dir>/../include/a.hpp`),
/// `entry.directory`-relative spellings, and any raw unescaped header spellings captured from
/// verified `-dI` enter markers and Clang `-H` trace lines (preserving transitive
/// `../mid/../include/a.hpp`, `$`/`#` characters, dot-segment `./`, non-ASCII UTF-8, and symlink
/// alias chains without Make unescaping).
pub(crate) fn build_header_filter(
    abs_header: &Path,
    entry: &CompileEntry,
    raw_spellings: &[String],
) -> String {
    let canon_header = dunce::canonicalize(abs_header).unwrap_or_else(|_| normalize(abs_header));
    let norm_header = normalize(abs_header);
    let canon_dir =
        dunce::canonicalize(&entry.directory).unwrap_or_else(|_| normalize(&entry.directory));
    let norm_dir = normalize(&entry.directory);
    let canon_tu = dunce::canonicalize(&entry.file).unwrap_or_else(|_| normalize(&entry.file));
    let norm_tu = normalize(&entry.file);
    let mut patterns = BTreeSet::new();

    for raw in raw_spellings {
        let raw_path = Path::new(raw);
        push_exact_path_pattern(&mut patterns, raw_path);
        if raw_path.is_relative() {
            push_relative_path_pattern(&mut patterns, raw_path);
            push_exact_path_pattern(&mut patterns, &canon_dir.join(raw_path));
            push_exact_path_pattern(&mut patterns, &norm_dir.join(raw_path));
        } else if let Ok(rel) = raw_path
            .strip_prefix(&canon_dir)
            .or_else(|_| raw_path.strip_prefix(&norm_dir))
        {
            push_relative_path_pattern(&mut patterns, rel);
        }
    }
    push_exact_path_pattern(&mut patterns, &canon_header);
    push_exact_path_pattern(&mut patterns, &norm_header);
    push_dir_and_tu_patterns(&mut patterns, &canon_dir, &canon_tu, &canon_header, true);
    push_dir_and_tu_patterns(&mut patterns, &norm_dir, &norm_tu, &norm_header, false);

    let items: Vec<String> = patterns.into_iter().collect();
    match items.as_slice() {
        [] => escape_header_filter(abs_header),
        [single] => single.clone(),
        many => format!("({})", many.join("|")),
    }
}

fn push_dir_and_tu_patterns(
    patterns: &mut BTreeSet<String>,
    dir: &Path,
    tu: &Path,
    header: &Path,
    include_relative: bool,
) {
    if let Some(rel) = diff_paths(dir, header) {
        push_exact_path_pattern(patterns, &dir.join(&rel));
        if include_relative {
            push_relative_path_pattern(patterns, &rel);
        }
    }
    if let Some(tu_dir) = tu.parent()
        && let Some(hdr_from_tu) = diff_paths(tu_dir, header)
    {
        push_exact_path_pattern(patterns, &tu_dir.join(&hdr_from_tu));
        if include_relative && let Some(tu_rel_dir) = diff_paths(dir, tu_dir) {
            let combined = tu_rel_dir.join(hdr_from_tu);
            push_relative_path_pattern(patterns, &combined);
        }
    }
}

pub(super) fn push_exact_path_pattern(out: &mut BTreeSet<String>, path: &Path) {
    let raw = path.to_string_lossy();
    if !raw.is_empty() {
        out.insert(format!("^{}$", escape_path_regex_for(&raw, cfg!(windows))));
    }
}

fn push_relative_path_pattern(out: &mut BTreeSet<String>, rel: &Path) {
    if let Some(pattern) = format_relative_path_pattern(rel, cfg!(windows)) {
        out.insert(pattern);
    }
}

pub(super) fn format_relative_path_pattern(rel: &Path, windows: bool) -> Option<String> {
    let text = rel.to_string_lossy().replace('\\', "/");
    let trimmed = text.trim_start_matches("./");
    if trimmed.is_empty() {
        return None;
    }
    let sep = if windows { r"[/\\]" } else { "/" };
    let body = escape_path_regex_for(trimmed, windows);
    Some(format!(r"^(\.{sep})?{body}$"))
}

fn escape_path_regex_for(raw: &str, windows: bool) -> String {
    if windows {
        let mut out = String::with_capacity(raw.len().saturating_add(16));
        for ch in raw.chars() {
            if matches!(ch, '/' | '\\') {
                out.push_str(r"[/\\]");
            } else {
                push_escaped_char(&mut out, ch);
            }
        }
        out
    } else {
        escape_regex(raw)
    }
}

fn diff_paths(from: &Path, to: &Path) -> Option<PathBuf> {
    let from_parts: Vec<Component<'_>> = from.components().collect();
    let to_parts: Vec<Component<'_>> = to.components().collect();
    if from_parts.first() != to_parts.first() {
        return None;
    }
    let common = from_parts
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = PathBuf::new();
    for _ in common..from_parts.len() {
        out.push("..");
    }
    for comp in &to_parts[common..] {
        out.push(comp.as_os_str());
    }
    Some(out)
}

/// Escapes every regex metacharacter in `raw`.
pub(crate) fn escape_regex(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len().saturating_add(8));
    for ch in raw.chars() {
        push_escaped_char(&mut escaped, ch);
    }
    escaped
}

fn push_escaped_char(out: &mut String, ch: char) {
    if matches!(
        ch,
        '.' | '^' | '$' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '*' | '+' | '?' | '\\'
    ) {
        out.push('\\');
    }
    out.push(ch);
}
