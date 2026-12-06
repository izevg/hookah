//! Shared JSON and text parsing helpers for tool output.

use std::path::{Component, Path, PathBuf};

use hookah_domain::path::is_driveless_root;
use serde_json::Value;

/// Removes ANSI escape sequences (colors and cursor movement).
pub(super) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    out
}

/// The first JSON document in `text` that starts a line. Tools print notices, progress, and log
/// lines around their JSON, so the whole text is rarely valid JSON by itself.
pub(super) fn json_in(text: &str) -> Option<Value> {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if matches!(line.trim_start().chars().next(), Some('{' | '['))
            && let Some(Ok(value)) = serde_json::Deserializer::from_str(&text[start..])
                .into_iter::<Value>()
                .next()
        {
            return Some(value);
        }
        start += line.len();
    }
    None
}

/// `file` as a path relative to the project root. Relative input is relative to the root already
/// (every tool runs with the root as working directory). Absolute input is stripped of the root,
/// also in its symlink-resolved form (Node reports real paths); a file elsewhere keeps `..`.
pub(super) fn relative(root: &Path, file: &str) -> PathBuf {
    let path = Path::new(file);
    if is_driveless_root(path) {
        return path.to_path_buf();
    }
    if !path.is_absolute() {
        return normalize(path);
    }
    if let Ok(rel) = path.strip_prefix(root) {
        return normalize(rel);
    }
    let real_root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let real = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    match real.strip_prefix(&real_root) {
        Ok(rel) => normalize(rel),
        Err(_) => diff(&real_root, &normalize(&real)),
    }
}

/// Collapses `.` and `..` components lexically.
pub(super) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// `to` relative to `from`, using `..` where needed. Both are absolute and normalized.
fn diff(from: &Path, to: &Path) -> PathBuf {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for c in &to[common..] {
        out.push(c);
    }
    out
}

/// The first non-empty line of `text`, trimmed and capped so one finding stays one short line.
pub(super) fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty());
    cap(line.unwrap_or(""), 200)
}

/// `text` with whitespace runs collapsed to single spaces, cut to `max` characters.
pub(super) fn cap(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let mut cut: String = one_line.chars().take(max.saturating_sub(3)).collect();
    cut.push_str("...");
    cut
}
