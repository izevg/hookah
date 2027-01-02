//! Manifest recognition.
//!
//! Lists a directory and keeps the entries the domain's `Manifest::from_path` recognizes by
//! file name or extension, filtering `CMakeLists.txt` and `meson.build` fragments that lack a
//! `project(...)` declaration and recognizing standalone `.hookah.toml` files that define a
//! `[cpp]` section.

use std::path::Path;

use hookah_domain::project::{Ecosystem, Manifest};

use crate::config::cpp::has_cpp_section;
use crate::config::env::PROJECT_FILE;

/// The recognized manifests directly inside `dir`, sorted by path. An unreadable or missing
/// directory yields none. Directories named like a manifest are ignored.
pub fn manifests_in(dir: &Path) -> Vec<Manifest> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<Manifest> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| !t.is_dir()))
        .filter_map(|e| Manifest::from_path(&e.path()))
        .filter(is_valid_manifest)
        .collect();
    if !found.iter().any(|m| m.ecosystem == Ecosystem::Cpp) {
        let hookah_toml = dir.join(PROJECT_FILE);
        if hookah_toml.is_file() && has_cpp_section(&hookah_toml) {
            found.push(Manifest {
                path: hookah_toml,
                ecosystem: Ecosystem::Cpp,
            });
        }
    }
    found.sort();
    found
}

fn is_valid_manifest(manifest: &Manifest) -> bool {
    let Some(name) = manifest.path.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    match name {
        "CMakeLists.txt" => {
            std::fs::read_to_string(&manifest.path).is_ok_and(|text| cmake_has_project(&text))
        }
        "meson.build" => {
            std::fs::read_to_string(&manifest.path).is_ok_and(|text| meson_has_project(&text))
        }
        _ => true,
    }
}

/// Returns `true` when CMake source text contains a top-level `project(...)` command call
/// outside `#` line comments, `#[[...]]` / `#[=[...]=]` bracket comments, bracket arguments,
/// double-quoted strings, and `function(...)...endfunction()` / `macro(...)...endmacro()` bodies.
pub(crate) fn cmake_has_project(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut i = 0;
    let mut paren_depth = 0_usize;
    let mut def_depth = 0_usize;
    while i < bytes.len() {
        let step = skip_cmake_non_code(bytes, i)
            .map(TopLevelStep::Advance)
            .unwrap_or_else(|| step_cmake_code(bytes, i, &mut paren_depth, &mut def_depth));
        let next = match step {
            TopLevelStep::FoundProject => return true,
            TopLevelStep::Advance(end) => end,
        };
        if next <= i {
            return false;
        }
        i = next;
    }
    false
}

enum TopLevelStep {
    FoundProject,
    Advance(usize),
}

fn step_cmake_code(
    bytes: &[u8],
    i: usize,
    paren_depth: &mut usize,
    def_depth: &mut usize,
) -> TopLevelStep {
    match bytes[i] {
        b'\\' if *paren_depth > 0 => return TopLevelStep::Advance((i + 2).min(bytes.len())),
        b'(' => *paren_depth += 1,
        b')' => *paren_depth = paren_depth.saturating_sub(1),
        _ if *paren_depth == 0 => return step_cmake_top_level(bytes, i, def_depth),
        _ => {}
    }
    TopLevelStep::Advance(i + 1)
}

fn step_cmake_top_level(bytes: &[u8], i: usize, def_depth: &mut usize) -> TopLevelStep {
    if let Some(next) = match_cmake_command(bytes, i, b"function")
        .or_else(|| match_cmake_command(bytes, i, b"macro"))
    {
        *def_depth += 1;
        return TopLevelStep::Advance(next);
    }
    if let Some(next) = match_cmake_command(bytes, i, b"endfunction")
        .or_else(|| match_cmake_command(bytes, i, b"endmacro"))
    {
        *def_depth = def_depth.saturating_sub(1);
        return TopLevelStep::Advance(next);
    }
    if *def_depth == 0 && matches_project_call(bytes, i, true) {
        return TopLevelStep::FoundProject;
    }
    TopLevelStep::Advance(i + 1)
}

fn match_cmake_command(bytes: &[u8], at: usize, keyword: &[u8]) -> Option<usize> {
    if at > 0 && is_ident_byte(bytes[at - 1]) {
        return None;
    }
    let slice = bytes.get(at..at + keyword.len())?;
    if !slice.eq_ignore_ascii_case(keyword) {
        return None;
    }
    let word_end = at + keyword.len();
    starts_with_call(&bytes[word_end..]).then_some(word_end)
}

fn skip_cmake_non_code(bytes: &[u8], i: usize) -> Option<usize> {
    match bytes[i] {
        b'#' => Some(skip_cmake_comment(bytes, i)),
        b'"' => Some(skip_double_quoted(bytes, i)),
        b'[' => cmake_bracket_open_len(bytes, i).map(|eq| skip_cmake_bracket(bytes, i, eq)),
        _ => None,
    }
}

/// Returns `true` when Meson build source text contains a `project(...)` call outside `#` line
/// comments and single-quoted / triple-single-quoted strings.
pub(crate) fn meson_has_project(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let next = match bytes[i] {
            b'#' => skip_line_comment(bytes, i),
            b'\'' => skip_meson_string(bytes, i),
            _ if matches_project_call(bytes, i, false) => return true,
            _ => i + 1,
        };
        if next <= i {
            return false;
        }
        i = next;
    }
    false
}

fn matches_project_call(bytes: &[u8], at: usize, case_insensitive: bool) -> bool {
    const KEYWORD: &[u8] = b"project";
    if at > 0 && is_ident_byte(bytes[at - 1]) {
        return false;
    }
    let Some(slice) = bytes.get(at..at + KEYWORD.len()) else {
        return false;
    };
    let word_matches = if case_insensitive {
        slice.eq_ignore_ascii_case(KEYWORD)
    } else {
        slice == KEYWORD
    };
    if !word_matches {
        return false;
    }
    starts_with_call(&bytes[at + KEYWORD.len()..])
}

fn starts_with_call(bytes: &[u8]) -> bool {
    bytes.iter().find(|b| !matches!(b, b' ' | b'\t')) == Some(&b'(')
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn skip_line_comment(bytes: &[u8], start: usize) -> usize {
    bytes[start..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |offset| start + offset)
}

fn skip_cmake_comment(bytes: &[u8], start: usize) -> usize {
    let bracket_start = start + 1;
    match cmake_bracket_open_len(bytes, bracket_start) {
        Some(eq) => skip_cmake_bracket(bytes, bracket_start, eq),
        None => skip_line_comment(bytes, start),
    }
}

fn cmake_bracket_open_len(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let rest = &bytes[start + 1..];
    let eq_count = rest.iter().take_while(|&&b| b == b'=').count();
    (rest.get(eq_count) == Some(&b'[')).then_some(eq_count)
}

fn skip_cmake_bracket(bytes: &[u8], start: usize, eq_count: usize) -> usize {
    let delimiter_len = eq_count + 2;
    let body = start + delimiter_len;
    (body..bytes.len())
        .find(|&i| bytes[i] == b']' && matches_cmake_bracket_close(bytes, i, eq_count))
        .map_or(bytes.len(), |i| i + delimiter_len)
}

fn matches_cmake_bracket_close(bytes: &[u8], at: usize, eq_count: usize) -> bool {
    let Some(rest) = bytes.get(at + 1..at + 1 + eq_count + 1) else {
        return false;
    };
    rest[..eq_count].iter().all(|&b| b == b'=') && rest[eq_count] == b']'
}

fn skip_double_quoted(bytes: &[u8], start: usize) -> usize {
    skip_quoted(bytes, start, b'"')
}

fn skip_meson_string(bytes: &[u8], start: usize) -> usize {
    if bytes[start..].starts_with(b"'''") {
        let body_start = start + 3;
        return bytes[body_start..]
            .windows(3)
            .position(|window| window == b"'''")
            .map_or(bytes.len(), |offset| body_start + offset + 3);
    }
    skip_quoted(bytes, start, b'\'')
}

fn skip_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut body = bytes.iter().enumerate().skip(start + 1);
    while let Some((i, &byte)) = body.next() {
        match byte {
            b'\\' => {
                body.next();
            }
            b if b == quote => return i + 1,
            _ => {}
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_prefix_does_not_make_a_manifest() {
        let cmake_has_call = cmake_has_project("project_version()");
        let meson_has_call = meson_has_project("project_version = '1.0.0'");

        assert!(!cmake_has_call);
        assert!(!meson_has_call);
    }

    #[test]
    fn cmake_detects_top_level_project_and_ignores_comments_strings_and_fragments() {
        let valid = (
            cmake_has_project("cmake_minimum_required(VERSION 3.20)\nproject(demo)\n"),
            cmake_has_project("PROJECT (Demo LANGUAGES CXX)"),
            cmake_has_project("#[[ comment ]] project(demo)"),
        );
        let invalid = (
            cmake_has_project("add_library(foo foo.cpp)\n"),
            cmake_has_project("# project(commented)\nadd_library(foo foo.cpp)\n"),
            cmake_has_project("#[[ project(bracketed) ]]\nadd_library(foo foo.cpp)\n"),
            cmake_has_project("#[=[ project(eq_bracket) ]=]\nadd_library(foo foo.cpp)\n"),
            cmake_has_project("message(\"project(in_string)\")\n"),
            cmake_has_project("message([[project(in_bracket_arg)]])\n"),
            cmake_has_project("my_project(demo)\n"),
        );

        assert_eq!(valid, (true, true, true));
        assert_eq!(invalid, (false, false, false, false, false, false, false));
    }

    #[test]
    fn meson_detects_project_call_and_ignores_comments_strings_and_subdirs() {
        let valid = (
            meson_has_project("project('demo', 'cpp')\n"),
            meson_has_project("project ('demo', 'c')"),
        );
        let invalid = (
            meson_has_project("executable('app', 'main.cpp')\n"),
            meson_has_project("# project('commented', 'cpp')\n"),
            meson_has_project("msg = 'project(in_string)'\n"),
            meson_has_project("msg = '''\nproject('in_multiline')\n'''\n"),
            meson_has_project("sub_project('demo')\n"),
            meson_has_project("PROJECT('demo')\n"),
        );

        assert_eq!(valid, (true, true));
        assert_eq!(invalid, (false, false, false, false, false, false));
    }

    #[test]
    fn cmake_ignores_nested_parens_and_top_level_quoted_or_bracketed_text() {
        let nested = cmake_has_project("set(X project(fake))\n");
        let top_quoted = cmake_has_project("      \"project(fake)\"\n");
        let escaped_quote = cmake_has_project("\"\\\"project(fake)\"");
        let unclosed_quote = cmake_has_project("      \"unclosed");
        let paren_in_quote = cmake_has_project("set(A \") project(fake)\")");
        let top_bracket_zero = cmake_has_project("[[project(fake)]]");
        let top_bracket_eq = cmake_has_project("[=[project(fake)]=]");
        let mismatched_close = cmake_has_project("[==[ ]=] project(fake) ]==]");
        let partial_close_eq = cmake_has_project("[=[ ]=x project(fake) ]=]");
        let partial_close_end = cmake_has_project("[=[ ]x] project(fake) ]=]");
        let unclosed_bracket = cmake_has_project("      [=[unclosed");
        let line_comment_eof = cmake_has_project("      # trailing");

        assert_eq!(
            (
                nested,
                top_quoted,
                escaped_quote,
                unclosed_quote,
                paren_in_quote,
                top_bracket_zero,
                top_bracket_eq,
                mismatched_close,
                partial_close_eq,
                partial_close_end,
                unclosed_bracket,
                line_comment_eof,
            ),
            (
                false, false, false, false, false, false, false, false, false, false, false, false
            )
        );
    }

    #[test]
    fn cmake_finds_project_after_quotes_brackets_single_bracket_and_comments() {
        let after_escaped_quote = cmake_has_project("set(a \"x\\\"y\")\nproject(demo)");
        let after_offset_bracket = cmake_has_project("set(a 1) [==[x]==] project(demo)");
        let after_empty_eq3_bracket = cmake_has_project("[===[]===]project(demo)");
        let after_paren_eq3_bracket = cmake_has_project("[===[(]===]project(demo)");
        let after_paren_eq0_bracket = cmake_has_project("[[(]]project(demo)");
        let after_single_bracket = cmake_has_project("set(a [b]) project(demo)");
        let after_line_comment = cmake_has_project("set(a 1) # note\nproject(demo)");
        let after_not_bracket_comment = cmake_has_project("set(a 1) #[=not_bracket\nproject(demo)");
        let after_eq_comment = cmake_has_project("set(a 1) #[==[x]=]y]==] project(demo)");
        let multi_space_call = cmake_has_project("project  \t (demo)");

        assert_eq!(
            (
                after_escaped_quote,
                after_offset_bracket,
                after_empty_eq3_bracket,
                after_paren_eq3_bracket,
                after_paren_eq0_bracket,
                after_single_bracket,
                after_line_comment,
                after_not_bracket_comment,
                after_eq_comment,
                multi_space_call,
            ),
            (true, true, true, true, true, true, true, true, true, true)
        );
    }

    #[test]
    fn meson_handles_escaped_single_quotes_triple_quotes_and_eof_comments() {
        let escaped_hide = meson_has_project("msg = 'ab\\'project(\"fake\")'");
        let unclosed_single = meson_has_project("msg = 'unclosed");
        let trailing_backslash = meson_has_project("msg = 'ab\\");
        let unclosed_triple = meson_has_project("msg = '''unclosed\nproject('fake')");
        let single_quote_in_triple = meson_has_project("'''a' project('fake') '''");
        let inner_double_quote_triple = meson_has_project("msg = '''a''project('fake')'''");
        let comment_at_eof = meson_has_project("x = 1 # trailing");
        let after_escaped_single = meson_has_project("msg = 'ab\\'c'\nproject('demo')");
        let after_empty_single = meson_has_project("msg = ''\nproject('demo')");
        let after_triple_start = meson_has_project("'''a'''project('demo')");
        let after_triple_tight = meson_has_project("msg = '''xy'''project('demo')");
        let after_comment = meson_has_project("x = 1 # note\nproject('demo')");

        assert_eq!(
            (
                escaped_hide,
                unclosed_single,
                trailing_backslash,
                unclosed_triple,
                single_quote_in_triple,
                inner_double_quote_triple,
                comment_at_eof,
            ),
            (false, false, false, false, false, false, false)
        );
        assert_eq!(
            (
                after_escaped_single,
                after_empty_single,
                after_triple_start,
                after_triple_tight,
                after_comment,
            ),
            (true, true, true, true, true)
        );
    }

    #[test]
    fn cmake_handles_escaped_unquoted_parens_and_skips_function_and_macro_bodies() {
        let escaped_paren = cmake_has_project("set(VAR foo\\()\nproject(real LANGUAGES NONE)\n");
        let in_function = cmake_has_project(
            "function(make_sub)\n  project(Other)\nendfunction()\nadd_library(a a.cpp)\n",
        );
        let in_macro = cmake_has_project(
            "MACRO(make_sub)\n  project(Other)\nENDMACRO()\nadd_library(a a.cpp)\n",
        );
        let after_function = cmake_has_project(
            "function(helper)\n  project(Ignored)\nendfunction()\nproject(real)\n",
        );

        assert!(escaped_paren);
        assert!(!in_function);
        assert!(!in_macro);
        assert!(after_function);
    }
    #[test]
    fn cmake_requires_a_whole_definition_command_at_top_level() {
        let sources = [
            ("my_function(helper) project(real)", true),
            ("function \t (helper) project(fake)", false),
            ("macro \t (helper) endmacro \t () project(real)", true),
            (r"\(project(fake))", false),
        ];

        let found = sources.map(|(source, _)| cmake_has_project(source));

        assert_eq!(found, sources.map(|(_, expected)| expected));
    }
}
