//! Python typechecker output parsers: [`mypy`] and [`ty`].

pub mod mypy;
pub mod ty;

use hookah_domain::finding::Location;

use super::Root;

fn location(root: &Root, path: &str, line: Option<u32>, column: Option<u32>) -> Location {
    let file = root.relative(path);
    match (line, column) {
        (Some(l), Some(c)) => Location::at(file, l, c),
        (Some(l), None) => Location::line(file, l),
        _ => Location::file(file),
    }
}
