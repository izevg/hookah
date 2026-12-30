//! Cheap alias pre-filtering for direct-hit compiled objects.
//!
//! Avoids running compiler `-M` probes on clean multi-object targets where no collapsed symlink
//! or parent-directory `#include` alias is possible, while still triggering probes whenever a
//! direct-hit object shares a basename with another recorded dependency, traverses a project-local
//! symlink, or contains a spliced/commented/digraph/`..`/macro/symlink include directive.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::output::normalize;

pub(super) fn direct_hit_needs_alias_probe(
    include_scan: &mut HashMap<PathBuf, bool>,
    project_root: &Path,
    historical_deps: &BTreeMap<PathBuf, Vec<PathBuf>>,
    input_key: &Path,
) -> bool {
    let target_name = input_key.file_name();
    let norm_root = normalize(project_root);
    let canon_root = canonical_key(project_root);
    for (dep_key, raw_paths) in historical_deps {
        if dep_key != input_key && same_file_name(dep_key.file_name(), target_name) {
            return true;
        }
        if raw_paths
            .iter()
            .any(|p| has_project_symlink(p, &norm_root, &canon_root))
        {
            return true;
        }
        if dep_key.starts_with(&canon_root)
            && file_has_alias_include(include_scan, dep_key, &norm_root, &canon_root)
        {
            return true;
        }
    }
    false
}

fn file_has_alias_include(
    include_scan: &mut HashMap<PathBuf, bool>,
    path: &Path,
    norm_root: &Path,
    canon_root: &Path,
) -> bool {
    if let Some(&cached) = include_scan.get(path) {
        return cached;
    }
    let file_dir = path.parent().unwrap_or(canon_root);
    let result = fs::read_to_string(path)
        .map(|text| source_has_alias_include(&text, file_dir, norm_root, canon_root))
        .unwrap_or(true);
    include_scan.insert(path.to_path_buf(), result);
    result
}

fn source_has_alias_include(
    text: &str,
    file_dir: &Path,
    norm_root: &Path,
    canon_root: &Path,
) -> bool {
    if text.contains("??/") || text.contains("??=") {
        return true;
    }
    let spliced = splice_line_continuations(text);
    let Some(logical) = strip_comments_preserving_literals(&spliced) else {
        return true;
    };
    logical
        .lines()
        .any(|line| line_has_alias_include(line, file_dir, norm_root, canon_root))
}

fn splice_line_continuations(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut seg = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && let Some(after) = continuation_end(bytes, i + 1)
        {
            out.push_str(&text[seg..i]);
            i = after;
            seg = after;
            continue;
        }
        i += 1;
    }
    out.push_str(&text[seg..]);
    out
}

fn continuation_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
        j += 1;
    }
    if bytes.get(j) == Some(&b'\n') {
        Some(j + 1)
    } else if bytes.get(j) == Some(&b'\r') && bytes.get(j + 1) == Some(&b'\n') {
        Some(j + 2)
    } else {
        None
    }
}

fn strip_comments_preserving_literals(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < bytes.len() {
        i = step_comment_stripper(text, bytes, i, &mut out)?;
    }
    Some(out)
}

fn step_comment_stripper(text: &str, bytes: &[u8], i: usize, out: &mut String) -> Option<usize> {
    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
        let rel_end = text[i + 2..].find("*/")?;
        out.push(' ');
        return Some(i + 2 + rel_end + 2);
    }
    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
        let nl = text[i + 2..].find('\n').map_or(bytes.len(), |p| i + 2 + p);
        return Some(nl);
    }
    if let Some(after) = try_skip_raw_string(text, bytes, i) {
        out.push_str("\"\"");
        return Some(after);
    }
    if matches!(bytes[i], b'"' | b'\'') {
        return copy_quoted_literal(text, bytes, i, out);
    }
    if bytes[i].is_ascii_digit() && (i == 0 || !is_ident_byte(bytes[i - 1])) {
        return Some(copy_numeric_literal(text, bytes, i, out));
    }
    let ch = text[i..].chars().next()?;
    out.push(ch);
    Some(i + ch.len_utf8())
}

fn try_skip_raw_string(text: &str, bytes: &[u8], i: usize) -> Option<usize> {
    let paren = raw_string_opener(bytes, i)?;
    let delim = &text[i + 2..paren];
    let closing = format!("){delim}\"");
    let rel_end = text[paren + 1..].find(&closing)?;
    Some(paren + 1 + rel_end + closing.len())
}

fn raw_string_opener(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes[i] != b'R' || bytes.get(i + 1) != Some(&b'"') {
        return None;
    }
    if i > 0 && is_ident_byte(bytes[i - 1]) && !is_raw_string_prefix(bytes, i) {
        return None;
    }
    let delim_start = i + 2;
    let max_end = (delim_start + 17).min(bytes.len());
    let mut paren = delim_start;
    while paren < max_end && bytes[paren] != b'(' {
        if matches!(bytes[paren], b' ' | b'\t' | b'\r' | b'\n' | b')' | b'\\') {
            return None;
        }
        paren += 1;
    }
    (paren < max_end && bytes[paren] == b'(').then_some(paren)
}

fn is_raw_string_prefix(bytes: &[u8], r_pos: usize) -> bool {
    let prefix_start = r_pos.saturating_sub(2);
    let one = r_pos >= 1
        && matches!(bytes[r_pos - 1], b'L' | b'u' | b'U')
        && (r_pos == 1 || !is_ident_byte(bytes[r_pos - 2]));
    let two = r_pos >= 2
        && &bytes[r_pos - 2..r_pos] == b"u8"
        && (prefix_start == 0 || !is_ident_byte(bytes[prefix_start - 1]));
    one || two
}

fn copy_quoted_literal(text: &str, bytes: &[u8], start: usize, out: &mut String) -> Option<usize> {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'\n' {
            return None;
        }
        if bytes[i] == quote {
            out.push_str(&text[start..=i]);
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn copy_numeric_literal(text: &str, bytes: &[u8], start: usize, out: &mut String) -> usize {
    let mut i = start;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'\'' | b'.'))
    {
        i += 1;
    }
    out.push_str(&text[start..i]);
    i
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn same_file_name(a: Option<&OsStr>, b: Option<&OsStr>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) if cfg!(windows) => x.eq_ignore_ascii_case(y),
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

fn has_project_symlink(raw: &Path, norm_root: &Path, canon_root: &Path) -> bool {
    let Some((base, rel)) = raw
        .strip_prefix(norm_root)
        .ok()
        .map(|r| (norm_root, r))
        .or_else(|| raw.strip_prefix(canon_root).ok().map(|r| (canon_root, r)))
    else {
        return false;
    };
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if matches!(comp, Component::Normal(_))
            && fs::symlink_metadata(&cur)
                .ok()
                .is_some_and(|m| m.file_type().is_symlink())
        {
            return true;
        }
    }
    false
}

fn trim_horizontal_ws(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', '\x0b', '\x0c'])
}

fn line_has_alias_include(raw: &str, file_dir: &Path, norm_root: &Path, canon_root: &Path) -> bool {
    let s = trim_horizontal_ws(raw);
    let Some(after_intro) = s
        .strip_prefix('#')
        .or_else(|| s.strip_prefix("%:").filter(|r| !r.starts_with("%:")))
    else {
        return false;
    };
    let rest = trim_horizontal_ws(after_intro);
    if rest.is_empty() {
        return false;
    }
    let kw_len = rest.bytes().take_while(|&b| is_ident_byte(b)).count();
    let kw = &rest[..kw_len];
    let tail = trim_horizontal_ws(&rest[kw_len..]);
    if matches!(kw, "include" | "include_next" | "import") {
        return include_arg_has_alias(tail, file_dir, norm_root, canon_root);
    }
    !is_safe_non_include_directive(kw)
}

fn is_safe_non_include_directive(kw: &str) -> bool {
    matches!(
        kw,
        "define"
            | "undef"
            | "if"
            | "ifdef"
            | "ifndef"
            | "elif"
            | "elifdef"
            | "elifndef"
            | "else"
            | "endif"
            | "line"
            | "error"
            | "warning"
            | "pragma"
    )
}

fn include_arg_has_alias(arg: &str, file_dir: &Path, norm_root: &Path, canon_root: &Path) -> bool {
    let close = match arg.as_bytes().first() {
        Some(b'"') => '"',
        Some(b'<') => '>',
        _ => return true,
    };
    let Some((inner, trailing)) = arg[1..].split_once(close) else {
        return true;
    };
    if !trailing.trim().is_empty()
        || inner.is_empty()
        || inner.contains("..")
        || inner.contains('\\')
    {
        return true;
    }
    include_path_has_symlink(Path::new(inner), file_dir, norm_root, canon_root)
}

fn include_path_has_symlink(
    inner: &Path,
    file_dir: &Path,
    norm_root: &Path,
    canon_root: &Path,
) -> bool {
    if inner.is_absolute() {
        return has_project_symlink(inner, norm_root, canon_root);
    }
    has_project_symlink(&file_dir.join(inner), norm_root, canon_root)
        || has_project_symlink(&canon_root.join(inner), norm_root, canon_root)
        || has_project_symlink(&norm_root.join(inner), norm_root, canon_root)
}
