use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use hookah_domain::project::Project;
use hookah_domain::toolchain::{Arg, Specialization, SpecializedTool, Tool};

use super::{canonical_key, literal_tool};
use crate::ecosystems::output::normalize;

pub(super) fn specialize_format(
    project: &Project,
    tool: &Tool,
    targets: &[String],
) -> Specialization {
    let mut commands = Vec::new();
    let mut seen = BTreeSet::new();
    for target in targets {
        let rel = normalize(Path::new(target))
            .to_string_lossy()
            .replace('\\', "/");
        if rel.is_empty() || !seen.insert(rel.clone()) {
            continue;
        }
        if is_format_ignored(&project.root, &rel) {
            continue;
        }
        let abs = project.root.join(target);
        let args = vec![
            Arg::Literal("-i".into()),
            Arg::Literal("--style=file".into()),
            Arg::Literal("--fallback-style=none".into()),
            Arg::Literal(abs.to_string_lossy().into_owned()),
        ];
        commands.push(SpecializedTool {
            tool: literal_tool(tool, &project.root, args),
            covered: vec![target.clone()],
        });
    }
    Specialization {
        commands,
        skipped: Vec::new(),
    }
}

/// Mirrors native `clang-format` `.clang-format-ignore` semantics:
/// locates the nearest `.clang-format-ignore` walking up from the file's directory to `root`
/// (without inheriting exclusions across nested ignore files), and matches patterns directly
/// against the path relative to that ignore file's directory.
pub(super) fn is_format_ignored(root: &Path, rel: &str) -> bool {
    let rel_path = Path::new(rel);
    let mut dirs: Vec<PathBuf> = vec![PathBuf::new()];
    if let Some(parent) = rel_path.parent() {
        let mut accum = PathBuf::new();
        for comp in parent.components() {
            accum.push(comp);
            if !accum.as_os_str().is_empty() {
                dirs.push(accum.clone());
            }
        }
    }
    let Some((nearest_dir, text)) = dirs.into_iter().rev().find_map(|dir| {
        let ignore_file = root.join(&dir).join(".clang-format-ignore");
        fs::read_to_string(&ignore_file)
            .ok()
            .map(|content| (dir, content))
    }) else {
        return false;
    };
    let Ok(stripped) = rel_path.strip_prefix(&nearest_dir) else {
        return false;
    };
    let sub_rel = format_ignore_candidate_path(stripped, cfg!(windows));
    let abs_norm = format_ignore_candidate_path(&normalize(&root.join(rel_path)), cfg!(windows));
    let abs_canon =
        format_ignore_candidate_path(&canonical_key(&root.join(rel_path)), cfg!(windows));
    matches_ignore_file(&text, &sub_rel, &abs_norm, &abs_canon)
}

fn matches_ignore_file(text: &str, sub_rel: &str, abs_norm: &str, abs_canon: &str) -> bool {
    let mut ignored = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let (negated, raw_pattern) = match trimmed.strip_prefix('!') {
            Some(rest) if !rest.is_empty() => (true, rest),
            _ => (false, trimmed),
        };
        let (is_abs, normalized_pat) = normalize_ignore_pattern_for(raw_pattern, cfg!(windows));
        let matched = if normalized_pat.is_empty() {
            false
        } else if is_abs {
            glob_match_path(&normalized_pat, abs_norm)
                || (abs_canon != abs_norm && glob_match_path(&normalized_pat, abs_canon))
        } else {
            glob_match_path(&normalized_pat, sub_rel)
        };
        if matched {
            ignored = !negated;
        }
    }
    ignored
}

fn format_ignore_candidate_path(path: &Path, windows: bool) -> String {
    let raw = path.to_string_lossy();
    if windows {
        raw.replace('\\', "/")
    } else {
        raw.into_owned()
    }
}

pub(super) fn normalize_ignore_pattern_for(raw: &str, windows: bool) -> (bool, String) {
    let normalized = if windows {
        raw.replace('\\', "/")
    } else {
        raw.to_owned()
    };
    let is_win_drive = windows
        && matches!(
            normalized.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..]
        );
    if normalized.starts_with('/') || is_win_drive {
        return (true, normalized);
    }
    let segs: Vec<&str> = normalized
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    (false, segs.join("/"))
}

pub(super) fn glob_match_path(pattern: &str, path: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    let path_segs: Vec<&str> = path.split('/').collect();
    match_segments(&pat_segs, &path_segs)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            match_segments(&pat[1..], path) || (!path.is_empty() && match_segments(pat, &path[1..]))
        }
        (Some(&p), Some(&t)) => glob_match_segment(p, t) && match_segments(&pat[1..], &path[1..]),
        _ => false,
    }
}

enum GlobToken {
    Literal(char),
    AnyChar,
    Star,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

fn parse_glob_tokens(pattern: &str) -> Vec<GlobToken> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::with_capacity(chars.len());
    let mut remaining = chars.as_slice();
    while let Some((&ch, rest)) = remaining.split_first() {
        remaining = rest;
        match ch {
            '*' => tokens.push(GlobToken::Star),
            '?' => tokens.push(GlobToken::AnyChar),
            '[' => {
                if let Some((token, tail)) = parse_char_class(rest) {
                    tokens.push(token);
                    remaining = tail;
                } else {
                    tokens.push(GlobToken::Literal('['));
                }
            }
            ch => tokens.push(GlobToken::Literal(ch)),
        }
    }
    tokens
}

fn parse_char_class(chars: &[char]) -> Option<(GlobToken, &[char])> {
    let negated = chars.starts_with(&['!']);
    let mut remaining = chars.strip_prefix(&['!']).unwrap_or(chars);
    let mut ranges = Vec::new();
    while let Some((&lo, rest)) = remaining.split_first() {
        if lo == ']' && !ranges.is_empty() {
            return Some((GlobToken::Class { negated, ranges }, rest));
        }
        if let ['-', hi, tail @ ..] = rest
            && *hi != ']'
        {
            ranges.push((lo, *hi));
            remaining = tail;
        } else {
            ranges.push((lo, lo));
            remaining = rest;
        }
    }
    None
}

fn token_matches(token: &GlobToken, ch: char) -> bool {
    match token {
        GlobToken::Literal(expected) => *expected == ch,
        GlobToken::AnyChar => true,
        GlobToken::Star => false,
        GlobToken::Class { negated, ranges } => {
            let in_class = ranges.iter().any(|&(lo, hi)| lo <= ch && ch <= hi);
            if *negated { !in_class } else { in_class }
        }
    }
}

pub(super) fn glob_match_segment(pattern: &str, text: &str) -> bool {
    let tokens = parse_glob_tokens(pattern);
    let chars: Vec<char> = text.chars().collect();
    let m = chars.len();
    let mut dp = vec![false; m + 1];
    dp[0] = true;
    for token in &tokens {
        let mut next = vec![false; m + 1];
        if matches!(token, GlobToken::Star) {
            let mut matched = false;
            for j in 0..=m {
                matched |= dp[j];
                next[j] = matched;
            }
        } else {
            for j in 0..m {
                if dp[j] && token_matches(token, chars[j]) {
                    next[j + 1] = true;
                }
            }
        }
        dp = next;
    }
    dp[m]
}
