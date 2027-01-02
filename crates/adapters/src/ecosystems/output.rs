//! Shared JSON and text parsing helpers for tool output.

use std::path::{Component, Path, PathBuf};

use hookah_domain::path::is_driveless_root;
use serde_json::Value;

/// Removes ANSI escape sequences (colors and cursor movement).
pub(crate) fn strip_ansi(text: &str) -> String {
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
pub(crate) fn relative(root: &Path, file: &str) -> PathBuf {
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
pub(super) fn diff(from: &Path, to: &Path) -> PathBuf {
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
pub(crate) fn cap(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let mut cut: String = one_line.chars().take(max.saturating_sub(3)).collect();
    cut.push_str("...");
    cut
}

/// The last few non-empty lines of `text`, joined for a one-line error message.
pub fn tail(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(3);
    let joined = lines[start..].join(" | ");
    if joined.is_empty() {
        "no output".into()
    } else {
        joined.chars().take(300).collect()
    }
}

pub(super) fn exit_status(code: Option<i32>) -> String {
    code.map_or_else(|| "was killed".to_string(), |c| format!("exited with {c}"))
}

// Java and Python expose separate root types with the same path resolution rules.
macro_rules! report_root {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone)]
        pub struct $name {
            path: std::path::PathBuf,
            canonical: std::path::PathBuf,
        }

        impl $name {
            /// Wraps the working directory of the tool.
            pub fn new(path: &std::path::Path) -> Self {
                Self {
                    path: path.to_path_buf(),
                    canonical: dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
                }
            }

            /// The directory as given.
            pub fn path(&self) -> &std::path::Path {
                &self.path
            }

            /// Makes a tool-reported path relative, leaving paths outside the root absolute.
            pub fn relative(&self, file: &str) -> std::path::PathBuf {
                $crate::ecosystems::output::report_relative(&self.path, &self.canonical, file)
            }
        }
    };
}

pub(super) use report_root;

/// Resolves a tool-reported path against both spellings of the working directory.
pub(super) fn report_relative(root: &Path, canonical_root: &Path, file: &str) -> PathBuf {
    let path = Path::new(file);
    if is_driveless_root(path) {
        return path.to_path_buf();
    }
    if !path.is_absolute() {
        return path.strip_prefix(".").unwrap_or(path).to_path_buf();
    }
    let canon = dunce::canonicalize(path).ok();
    for candidate in [Some(path.to_path_buf()), canon].into_iter().flatten() {
        for root in [root, canonical_root] {
            if let Ok(rel) = candidate.strip_prefix(root) {
                return rel.to_path_buf();
            }
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecosystems::testing::abs;

    #[test]
    fn report_root_preserves_outside_paths_and_strips_the_tool_root() {
        let root = abs("/ws/app");
        let inside = abs("/ws/app").join("src").join("Example.java");
        let outside = abs("/ws/other").join("src").join("example.py");
        let relative = Path::new(".").join("src").join("local.py");

        let paths = [&inside, &outside, &relative]
            .map(|path| report_relative(&root, &root, &path.to_string_lossy()));

        assert_eq!(
            paths,
            [
                Path::new("src").join("Example.java"),
                outside,
                Path::new("src").join("local.py")
            ]
        );
    }

    #[test]
    fn error_tail_keeps_the_last_three_nonblank_lines_and_caps_unicode_by_character() {
        let unicode = "é".repeat(400);
        let texts = ["ignored\na\n\n b \nc ", unicode.as_str(), "  \n  "];

        let tails = texts.map(tail);

        assert_eq!(
            tails,
            [
                "a | b | c".to_owned(),
                "é".repeat(300),
                "no output".to_owned()
            ]
        );
    }
}
