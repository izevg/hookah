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
    let name = rel
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let stem = rel
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    has_shared_test_dir(dirs, ecosystem)
        || match ecosystem {
            Ecosystem::CSharp => is_csharp_test(dirs, stem),
            Ecosystem::Swift => is_swift_test(dirs, stem),
            Ecosystem::Cpp => is_cpp_test(dirs, name, stem),
            Ecosystem::Node => is_node_test(dirs, name),
            Ecosystem::Python => is_python_test(dirs, name, stem),
            Ecosystem::Php => is_php_test(dirs, name),
            Ecosystem::Java => is_java_test(dirs, stem),
            Ecosystem::Rust => is_rust_test(rel, stem),
        }
}

fn has_shared_test_dir(dirs: &Path, ecosystem: Ecosystem) -> bool {
    !matches!(ecosystem, Ecosystem::CSharp | Ecosystem::Swift)
        && has_dir(dirs, &["tests", "__tests__"])
}

fn is_csharp_test(dirs: &Path, stem: &str) -> bool {
    stem.ends_with("Tests")
        || stem.ends_with("Test")
        || has_dir(dirs, &["tests", "test"])
        || dirs.components().any(|part| {
            part.as_os_str()
                .to_str()
                .is_some_and(|name| name.ends_with(".Tests") || name.ends_with(".Test"))
        })
}

fn is_swift_test(dirs: &Path, stem: &str) -> bool {
    has_dir(dirs, &["Tests", "tests"])
        || stem.ends_with("Tests")
        || stem.ends_with("Test")
        || stem.ends_with("Spec")
}

fn is_cpp_test(dirs: &Path, name: &str, stem: &str) -> bool {
    has_dir(dirs, &["test"])
        || name.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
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

    macro_rules! role_cases {
        ($ecosystem:ident; $(($name:ident, $path:expr, $expected:expr)),* $(,)?) => {$(
            #[test]
            fn $name() {
                let path = Path::new($path);

                let role = classify_path(path, Ecosystem::$ecosystem);

                assert_eq!(role, $expected);
            }
        )*};
    }

    role_cases!(Cpp;
        (classifies_cpp_test_directory, "src/test/helper.cpp", FileRole::Test),
        (classifies_cpp_test_prefix, "src/test_math.cpp", FileRole::Test),
        (classifies_cpp_singular_test_suffix, "src/math_test.c", FileRole::Test),
        (classifies_cpp_plural_test_suffix, "src/math_tests.cxx", FileRole::Test),
        (classifies_cpp_title_case_test_suffix, "src/MathTest.cpp", FileRole::Test),
        (classifies_cpp_title_case_tests_suffix, "src/MathTests.cpp", FileRole::Test),
        (classifies_cpp_production_source, "src/math.cpp", FileRole::Source),
    );

    role_cases!(CSharp;
        (csharp_plural_test_suffix, "src/BillingTests.cs", FileRole::Test),
        (csharp_singular_test_suffix, "src/BillingTest.cs", FileRole::Test),
        (csharp_plural_test_directory, "tests/unit/Billing.cs", FileRole::Test),
        (csharp_singular_test_directory, "src/test/Billing.cs", FileRole::Test),
        (csharp_plural_test_project, "Acme.Core.Tests/unit/Billing.cs", FileRole::Test),
        (csharp_singular_test_project, "Acme.Core.Test/Billing.cs", FileRole::Test),
        (csharp_source, "Acme.Core/Billing.cs", FileRole::Source),
        (csharp_test_substring, "Acme.Core.Tests.Support/BillingTestData.cs", FileRole::Source),
        (csharp_test_names_are_case_sensitive, "src/Tests/Billingtests.cs", FileRole::Source),
        (csharp_dunder_test_directory_is_not_a_test_project, "__tests__/Billing.cs", FileRole::Source),
    );

    role_cases!(Swift;
        (swift_plural_test_suffix, "Sources/BillingTests.swift", FileRole::Test),
        (swift_singular_test_suffix, "Sources/BillingTest.swift", FileRole::Test),
        (swift_spec_suffix, "Sources/BillingSpec.swift", FileRole::Test),
        (swift_title_case_test_directory, "Tests/BillingHelpers.swift", FileRole::Test),
        (swift_lowercase_test_directory, "Packages/Billing/tests/unit/BillingHelpers.swift", FileRole::Test),
        (swift_regular_source, "Sources/Billing.swift", FileRole::Source),
        (swift_test_substring, "TestsSupport/BillingTestData.swift", FileRole::Source),
        (swift_test_suffix_is_case_sensitive, "Sources/Billingtests.swift", FileRole::Source),
        (swift_dunder_test_directory, "__tests__/Billing.swift", FileRole::Source),
    );

    role_cases!(Node;
        (
            classifies_node_root_test_dir,
            "test/helper.js",
            FileRole::Test
        ),
        (
            classifies_node_nested_test_dir,
            "src/a/test/b.mjs",
            FileRole::Test
        ),
        (
            classifies_node_tests_dir,
            "tests/unit/foo.js",
            FileRole::Test
        ),
        (
            classifies_node_dunder_tests_dir,
            "src/__tests__/foo.ts",
            FileRole::Test
        ),
        (
            classifies_node_dot_test_ts,
            "src/foo.test.ts",
            FileRole::Test
        ),
        (
            classifies_node_dot_spec_tsx,
            "src/foo.spec.tsx",
            FileRole::Test
        ),
        (
            classifies_node_middle_test_segment,
            "src/foo.test.util.js",
            FileRole::Test
        ),
        (
            classifies_node_component_test_segment,
            "src/foo.component.test.js",
            FileRole::Test
        ),
        (
            classifies_node_regular_source,
            "src/foo.ts",
            FileRole::Source
        ),
        (
            classifies_node_named_test_file_as_source,
            "src/test.ts",
            FileRole::Source
        ),
        (
            classifies_node_named_spec_file_as_source,
            "src/spec.ts",
            FileRole::Source
        ),
        (
            classifies_node_testing_dir_as_source,
            "src/testing/foo.ts",
            FileRole::Source
        ),
        (
            classifies_node_story_file_as_source,
            "src/Button.stories.tsx",
            FileRole::Source
        ),
    );

    role_cases!(Python;
        (python_directory, "src/test/helpers.py", FileRole::Test),
        (python_fixture, "src/conftest.py", FileRole::Test),
        (python_prefix, "src/test_parser.py", FileRole::Test),
        (python_suffix, "src/parser_test.py", FileRole::Test),
        (python_bare_prefix, "src/test_.py", FileRole::Source),
        (python_source, "src/parser.py", FileRole::Source),
    );

    role_cases!(Php;
        (php_directory, "test/bootstrap.php", FileRole::Test),
        (php_pest, "Pest.php", FileRole::Test),
        (php_suffix, "src/ParserTest.php", FileRole::Test),
        (php_source, "src/Parser.php", FileRole::Source),
    );

    role_cases!(Java;
        (java_singular, "main/ParserTest.java", FileRole::Test),
        (java_plural, "main/ParserTests.java", FileRole::Test),
        (java_suffix_it, "main/ParserIT.java", FileRole::Test),
        (java_test_set, "module/src/test/java/Parser.java", FileRole::Test),
        (java_it_set, "module/src/it/java/Parser.java", FileRole::Test),
        (java_integration_test_set, "module/src/integrationTest/java/Parser.java", FileRole::Test),
        (java_source, "module/src/main/java/Parser.java", FileRole::Source),
    );

    role_cases!(Rust;
        (rust_suffix, "src/parser_test.rs", FileRole::Test),
        (rust_bench, "benches/parser.rs", FileRole::Test),
        (rust_example, "examples/parser.rs", FileRole::Test),
        (rust_nested_bench_directory, "src/benches/parser.rs", FileRole::Source),
    );
}
