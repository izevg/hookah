//! `Ecosystem`: the language family of a project.
//!
//! Decides which toolchain detector applies. Also maps a file extension to the ecosystems that
//! can check it, so files the project cannot check are skipped early.

use std::path::Path;

/// The language family of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ecosystem {
    /// C and C++.
    Cpp,
    /// C# and .NET.
    CSharp,
    /// Java, built with Maven or Gradle.
    Java,
    /// TypeScript and JavaScript.
    Node,
    /// PHP.
    Php,
    /// Python.
    Python,
    /// Rust.
    Rust,
}

impl Ecosystem {
    /// All supported ecosystems in deterministic order.
    pub const ALL: &'static [Ecosystem] = &[
        Ecosystem::Cpp,
        Ecosystem::CSharp,
        Ecosystem::Java,
        Ecosystem::Node,
        Ecosystem::Php,
        Ecosystem::Python,
        Ecosystem::Rust,
    ];

    /// Lowercase name, stable for use in output and configuration.
    pub fn name(self) -> &'static str {
        match self {
            Self::Cpp => "cpp",
            Self::CSharp => "csharp",
            Self::Java => "java",
            Self::Node => "node",
            Self::Python => "python",
            Self::Php => "php",
            Self::Rust => "rust",
        }
    }

    /// Whether the file is eligible for source checks in this ecosystem.
    pub fn can_check(self, file: &Path) -> bool {
        let Some(ext) = file.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        let exts: &[&str] = match self {
            Self::Cpp => &[
                "c", "h", "cc", "cpp", "cxx", "hh", "hpp", "hxx", "ipp", "tpp", "inl",
            ],
            Self::CSharp => return ext == "cs" && !is_csharp_generated(file),
            Self::Java => &["java"],
            Self::Node => &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"],
            Self::Python => &["py", "pyi"],
            Self::Php => &["php", "phtml"],
            Self::Rust => &["rs"],
        };
        exts.contains(&ext)
    }
}

fn is_csharp_generated(file: &Path) -> bool {
    file.file_name().is_some_and(|name| {
        let name = name.as_encoded_bytes();
        name.ends_with(b".g.cs") || name.ends_with(b".Designer.cs")
    }) || file.parent().is_some_and(|dir| {
        dir.components()
            .any(|part| part.as_os_str() == "obj" || part.as_os_str() == "bin")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_stable() {
        let ecosystems = [
            Ecosystem::Cpp,
            Ecosystem::CSharp,
            Ecosystem::Java,
            Ecosystem::Node,
            Ecosystem::Php,
            Ecosystem::Python,
            Ecosystem::Rust,
        ];

        let names = ecosystems.map(Ecosystem::name);

        assert_eq!(
            names,
            ["cpp", "csharp", "java", "node", "php", "python", "rust"]
        );
    }

    #[test]
    fn all_lists_every_ecosystem_in_stable_order() {
        let all = Ecosystem::ALL;

        assert_eq!(
            all,
            &[
                Ecosystem::Cpp,
                Ecosystem::CSharp,
                Ecosystem::Java,
                Ecosystem::Node,
                Ecosystem::Php,
                Ecosystem::Python,
                Ecosystem::Rust,
            ]
        );
    }

    #[test]
    fn maps_extensions() {
        assert!(Ecosystem::Rust.can_check(Path::new("/a/b.rs")));
        assert!(Ecosystem::Java.can_check(Path::new("/a/Foo.java")));
        assert!(!Ecosystem::Java.can_check(Path::new("Foo.kt")));
        assert!(Ecosystem::Node.can_check(Path::new("x.tsx")));
        assert!(Ecosystem::Php.can_check(Path::new("src/Invoice.php")));
        assert!(Ecosystem::Php.can_check(Path::new("views/invoice.phtml")));
        assert!(!Ecosystem::Php.can_check(Path::new("src/invoice.js")));
        assert!(Ecosystem::Python.can_check(Path::new("x.py")));
        assert!(!Ecosystem::Python.can_check(Path::new("x.rs")));
        assert!(!Ecosystem::Rust.can_check(Path::new("Makefile")));
    }

    #[test]
    fn csharp_checks_lowercase_cs_files_outside_generated_locations() {
        let paths = [
            "Billing.cs",
            "src/bin.cs",
            "src/obj.cs",
            "src/objects/Billing.cs",
            "src/Binary/Billing.cs",
            "src/Obj/Billing.G.cs",
            "src/Bin/Billing.designer.cs",
        ];

        let checkable = paths.map(|path| Ecosystem::CSharp.can_check(Path::new(path)));

        assert_eq!(checkable, [true; 7]);
    }

    #[test]
    fn csharp_skips_generated_and_non_cs_files() {
        let paths = [
            "src/obj/Debug/Billing.cs",
            "bin/Debug/Billing.cs",
            "src/Billing.g.cs",
            "src/Billing.Designer.cs",
            "src/Billing.CS",
            "src/Billing.csproj",
            "src/Billing",
        ];

        let checkable = paths.map(|path| Ecosystem::CSharp.can_check(Path::new(path)));

        assert_eq!(checkable, [false; 7]);
    }

    #[test]
    fn cpp_matches_lowercase_c_and_cpp_extensions_case_sensitively() {
        let results = (
            Ecosystem::Cpp.can_check(Path::new("src/a.c")),
            Ecosystem::Cpp.can_check(Path::new("include/a.h")),
            Ecosystem::Cpp.can_check(Path::new("src/a.cc")),
            Ecosystem::Cpp.can_check(Path::new("src/a.cpp")),
            Ecosystem::Cpp.can_check(Path::new("src/a.cxx")),
            Ecosystem::Cpp.can_check(Path::new("include/a.hh")),
            Ecosystem::Cpp.can_check(Path::new("include/a.hpp")),
            Ecosystem::Cpp.can_check(Path::new("include/a.hxx")),
            Ecosystem::Cpp.can_check(Path::new("include/a.ipp")),
            Ecosystem::Cpp.can_check(Path::new("include/a.tpp")),
            Ecosystem::Cpp.can_check(Path::new("include/a.inl")),
        );

        assert_eq!(
            results,
            (
                true, true, true, true, true, true, true, true, true, true, true
            )
        );
    }

    #[test]
    fn cpp_rejects_uppercase_and_non_cpp_extensions() {
        let results = (
            Ecosystem::Cpp.can_check(Path::new("src/a.C")),
            Ecosystem::Cpp.can_check(Path::new("src/a.CPP")),
            Ecosystem::Cpp.can_check(Path::new("include/a.H")),
            Ecosystem::Cpp.can_check(Path::new("src/a.rs")),
            Ecosystem::Cpp.can_check(Path::new("CMakeLists.txt")),
            Ecosystem::Cpp.can_check(Path::new("Makefile")),
        );

        assert_eq!(results, (false, false, false, false, false, false));
    }
}
