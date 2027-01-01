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
    let mut out = String::with_capacity(text.len());
    let mut seg = 0;
    for (i, _) in text.match_indices('\\') {
        let tail = text[i + 1..].trim_start_matches([' ', '\t']);
        if let Some(rest) = tail
            .strip_prefix('\n')
            .or_else(|| tail.strip_prefix("\r\n"))
        {
            out.push_str(&text[seg..i]);
            seg = text.len() - rest.len();
        }
    }
    out.push_str(&text[seg..]);
    out
}

fn strip_comments_preserving_literals(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let next = step_comment_stripper(text, bytes, i, &mut out)?;
        if next <= i {
            return None;
        }
        i = next;
    }
    Some(out)
}

fn step_comment_stripper(text: &str, bytes: &[u8], i: usize, out: &mut String) -> Option<usize> {
    let tail = &text[i..];
    if let Some(body) = tail.strip_prefix("/*") {
        let (_, rest) = body.split_once("*/")?;
        out.push(' ');
        return Some(text.len() - rest.len());
    }
    if tail.starts_with("//") {
        let rest = tail.trim_start_matches(|ch| ch != '\n');
        return Some(text.len() - rest.len());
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
    for (offset, byte) in bytes[delim_start..].iter().take(17).enumerate() {
        match byte {
            b'(' => return Some(delim_start + offset),
            b' ' | b'\t' | b'\r' | b'\n' | b')' | b'\\' => return None,
            _ => {}
        }
    }
    None
}

fn is_raw_string_prefix(bytes: &[u8], r_pos: usize) -> bool {
    let before = match &bytes[..r_pos] {
        [before @ .., b'L' | b'u' | b'U'] | [before @ .., b'u', b'8'] => before,
        _ => return false,
    };
    before.last().is_none_or(|&b| !is_ident_byte(b))
}

fn copy_quoted_literal(text: &str, bytes: &[u8], start: usize, out: &mut String) -> Option<usize> {
    let quote = bytes[start];
    let mut chars = bytes.iter().enumerate().skip(start + 1);
    while let Some((i, &byte)) = chars.next() {
        if byte == b'\\' {
            chars.next();
        } else if byte == b'\n' {
            return None;
        } else if byte == quote {
            out.push_str(&text[start..=i]);
            return Some(i + 1);
        }
    }
    None
}

fn copy_numeric_literal(text: &str, bytes: &[u8], start: usize, out: &mut String) -> usize {
    let end = (start..bytes.len())
        .find(|&i| !bytes[i].is_ascii_alphanumeric() && !matches!(bytes[i], b'_' | b'\'' | b'.'))
        .unwrap_or(bytes.len());
    out.push_str(&text[start..end]);
    end
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn same_file_name(a: Option<&OsStr>, b: Option<&OsStr>) -> bool {
    let (Some(x), Some(y)) = (a, b) else {
        return false;
    };
    #[cfg(windows)]
    {
        x.eq_ignore_ascii_case(y)
    }
    #[cfg(not(windows))]
    {
        x == y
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

#[cfg(test)]
mod tests;
