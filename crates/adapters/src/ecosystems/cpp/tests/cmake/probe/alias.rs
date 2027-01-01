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
    let mut out = String::with_capacity(text.len());
    let mut remaining = text;
    while let Some(ch) = remaining.chars().next() {
        let start = text.len() - remaining.len();
        remaining = &remaining[ch.len_utf8()..];
        if ch == '/'
            && let Some(body) = remaining.strip_prefix('*')
        {
            let (_, rest) = body.split_once("*/")?;
            out.push(' ');
            remaining = rest;
        } else if ch == '/' && remaining.starts_with('/') {
            remaining = remaining.trim_start_matches(|c| c != '\n');
        } else if let Some(closing) = raw_string_closer(text, start)
            && let Some((_, rest)) = remaining.split_once(&closing)
        {
            out.push_str("\"\"");
            remaining = rest;
        } else if matches!(ch, '"' | '\'') {
            remaining = copy_quoted_literal(remaining, ch, &mut out)?;
        } else {
            out.push(ch);
            if starts_numeric_literal(text.as_bytes(), start) {
                let len = remaining
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'\'' | b'.'))
                    .count();
                let (digits, rest) = remaining.split_at(len);
                out.push_str(digits);
                remaining = rest;
            }
        }
    }
    Some(out)
}

fn starts_numeric_literal(bytes: &[u8], start: usize) -> bool {
    bytes[start].is_ascii_digit() && (start == 0 || !is_ident_byte(bytes[start - 1]))
}

fn raw_string_closer(text: &str, i: usize) -> Option<String> {
    let paren = raw_string_opener(text.as_bytes(), i)?;
    let delim = &text[i + 2..paren];
    Some(format!("){delim}\""))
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

fn copy_quoted_literal<'a>(body: &'a str, quote: char, out: &mut String) -> Option<&'a str> {
    let mut chars = body.chars();
    out.push(quote);
    while let Some(ch) = chars.next() {
        out.push(ch);
        if ch == '\\' {
            out.push(chars.next()?);
        } else if ch == '\n' {
            return None;
        } else if ch == quote {
            return Some(chars.as_str());
        }
    }
    None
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
