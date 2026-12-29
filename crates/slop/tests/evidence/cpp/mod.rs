//! C/C++-specific native Slop v2 structural, directive, lexer, and suppression evidence tests.

use std::path::Path;

use hookah_domain::slop::{FileSlop, ProjectSlop};

mod directives;
mod structure;
mod suppressions;

pub(super) fn cpp_decisions(var: &str, count: usize) -> String {
    (0..count)
        .map(|i| format!("  if ({var} == {i}) return {i};\n"))
        .collect()
}

pub(super) fn file_slop<'a>(project: &'a ProjectSlop, path: &str) -> &'a FileSlop {
    project
        .files
        .iter()
        .find(|f| f.path == Path::new(path))
        .unwrap_or_else(|| panic!("missing analyzed file {path}"))
}
