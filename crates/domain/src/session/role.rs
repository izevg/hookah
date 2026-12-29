//! `FileRole`: whether a changed file is production code or a test.
//!
//! The ecosystem adapter classifies files (it knows naming conventions and, for Rust, trailing
//! `#[cfg(test)]` modules). The domain rule built on it: mutation testing runs in the stop phase
//! only if at least one changed file of the project is a test.

use std::path::Path;

use crate::project::Ecosystem;

/// What a changed file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileRole {
    /// Production code.
    Source,
    /// Test code, or an edit inside a test module.
    Test,
}

/// Authoritative path-based test-role classification shared across edit, stop, baseline, and
/// native sloppiness analysis.
pub fn classify_path(rel: &Path, ecosystem: Ecosystem) -> FileRole {
    if is_test_path(rel, ecosystem) {
        FileRole::Test
    } else {
        FileRole::Source
    }
}

/// Whether a project-relative path belongs to test code for `ecosystem`.
pub fn is_test_path(rel: &Path, ecosystem: Ecosystem) -> bool {
    let dirs = rel.parent().unwrap_or_else(|| Path::new(""));
    if has_dir(dirs, &["tests", "__tests__"]) {
        return true;
    }
    let name = rel
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let stem = rel
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    match ecosystem {
        Ecosystem::Node => is_node_test(dirs, name),
        Ecosystem::Python => is_python_test(dirs, name, stem),
        Ecosystem::Php => is_php_test(dirs, name),
        Ecosystem::Java => is_java_test(dirs, stem),
        Ecosystem::Rust => is_rust_test(rel, stem),
    }
}

fn is_node_test(dirs: &Path, name: &str) -> bool {
    has_dir(dirs, &["test"]) || has_dotted_segment(name, &["test", "spec"])
}

fn is_python_test(dirs: &Path, name: &str, stem: &str) -> bool {
    has_dir(dirs, &["test"])
        || name == "conftest.py"
        || (name != "test_.py" && (name.starts_with("test_") || stem.ends_with("_test")))
}

fn is_php_test(dirs: &Path, name: &str) -> bool {
    has_dir(dirs, &["test"]) || name == "Pest.php" || name.ends_with("Test.php")
}

fn is_java_test(dirs: &Path, stem: &str) -> bool {
    stem.ends_with("Test")
        || stem.ends_with("Tests")
        || stem.ends_with("IT")
        || has_java_test_set(dirs)
}

fn is_rust_test(rel: &Path, stem: &str) -> bool {
    stem.ends_with("_test")
        || rel
            .components()
            .next()
            .and_then(|part| part.as_os_str().to_str())
            .is_some_and(|first| matches!(first, "benches" | "examples"))
}

fn has_dir(dirs: &Path, names: &[&str]) -> bool {
    dirs.components().any(|part| {
        part.as_os_str()
            .to_str()
            .is_some_and(|s| names.contains(&s))
    })
}

/// Matches a segment between the leading stem and the final extension, e.g. `foo.test.ts` or
/// `foo.test.util.js`.
fn has_dotted_segment(name: &str, markers: &[&str]) -> bool {
    let mut parts: Vec<_> = name.split('.').skip(1).collect();
    parts.pop();
    parts.iter().any(|part| markers.contains(part))
}

fn has_java_test_set(dirs: &Path) -> bool {
    dirs.ancestors().any(|dir| {
        dir.ends_with(Path::new("src/test"))
            || dir.ends_with(Path::new("src/it"))
            || dir.ends_with(Path::new("src/integrationTest"))
    })
}

/// Whether mutation testing applies, given the roles of all changed files of one project.
pub fn mutation_applies(roles: impl IntoIterator<Item = FileRole>) -> bool {
    roles.into_iter().any(|r| r == FileRole::Test)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutation_needs_a_changed_test() {
        assert!(!mutation_applies([]));
        assert!(!mutation_applies([FileRole::Source, FileRole::Source]));
        assert!(mutation_applies([FileRole::Source, FileRole::Test]));
    }

    #[test]
    fn classifies_node_test_directories_and_middle_segments() {
        for path in [
            "test/helper.js",
            "src/a/test/b.mjs",
            "tests/unit/foo.js",
            "src/__tests__/foo.ts",
            "src/foo.test.ts",
            "src/foo.spec.tsx",
            "src/foo.test.util.js",
            "src/foo.component.test.js",
        ] {
            assert_eq!(
                classify_path(Path::new(path), Ecosystem::Node),
                FileRole::Test,
                "{path}"
            );
        }
        for path in [
            "src/foo.ts",
            "src/test.ts",
            "src/spec.ts",
            "src/testing/foo.ts",
            "src/Button.stories.tsx",
        ] {
            assert_eq!(
                classify_path(Path::new(path), Ecosystem::Node),
                FileRole::Source,
                "{path}"
            );
        }
    }
}
