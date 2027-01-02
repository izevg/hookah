//! `Manifest` value object.
//!
//! A recognized package manifest (`package.json`, `pyproject.toml`, `Cargo.toml`, `pom.xml`,
//! `build.gradle`, `composer.json`, `mago.toml`, `CMakeLists.txt`, `meson.build`,
//! `compile_commands.json`, `Package.swift`, or a `*.csproj` file): its path and the ecosystem it
//! implies. Adapters parse file contents.

use std::path::{Path, PathBuf};

use super::ecosystem::Ecosystem;

/// A package manifest file and the ecosystem it implies.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Manifest {
    /// Absolute path of the manifest file.
    pub path: PathBuf,
    /// The ecosystem the manifest belongs to.
    pub ecosystem: Ecosystem,
}

impl Manifest {
    /// Recognizes a manifest by its name or, for C#, its `.csproj` extension.
    ///
    /// Enclosing `.sln`, `.slnx`, and `Directory.Build.props` files provide build context.
    /// Each `.csproj` defines its own project root.
    /// SwiftPM manifests in Swift build and dependency directories are ignored.
    pub fn from_path(path: &Path) -> Option<Self> {
        let ecosystem = match path.file_name().and_then(|name| name.to_str()) {
            Some("CMakeLists.txt" | "meson.build" | "compile_commands.json") => Ecosystem::Cpp,
            Some("package.json") => Ecosystem::Node,
            Some("composer.json" | "mago.toml") => Ecosystem::Php,
            Some("pyproject.toml") => Ecosystem::Python,
            Some("Cargo.toml") => Ecosystem::Rust,
            Some("Package.swift") => Ecosystem::Swift
                .can_check(path)
                .then_some(Ecosystem::Swift)?,
            Some(
                "pom.xml"
                | "build.gradle"
                | "build.gradle.kts"
                | "settings.gradle"
                | "settings.gradle.kts",
            ) => Ecosystem::Java,
            _ if path.extension().is_some_and(|ext| ext == "csproj") => Ecosystem::CSharp,
            _ => return None,
        };
        Some(Self {
            path: path.to_path_buf(),
            ecosystem,
        })
    }

    /// The directory holding the manifest.
    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new(""))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_manifests() {
        let m = Manifest::from_path(Path::new("/p/Cargo.toml")).unwrap();
        assert_eq!(m.ecosystem, Ecosystem::Rust);
        assert_eq!(m.dir(), Path::new("/p"));
        assert!(Manifest::from_path(Path::new("/p/README.md")).is_none());
        let node = Manifest::from_path(Path::new("/p/package.json")).unwrap();
        assert_eq!(node.ecosystem, Ecosystem::Node);
        let py = Manifest::from_path(Path::new("/p/pyproject.toml")).unwrap();
        assert_eq!(py.ecosystem, Ecosystem::Python);
        for name in ["composer.json", "mago.toml"] {
            let php = Manifest::from_path(&Path::new("/p").join(name)).unwrap();
            assert_eq!(php.ecosystem, Ecosystem::Php, "{name}");
        }
        for name in [
            "pom.xml",
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ] {
            let java = Manifest::from_path(&Path::new("/p").join(name)).unwrap();
            assert_eq!(java.ecosystem, Ecosystem::Java, "{name}");
        }
    }

    #[test]
    fn recognizes_cpp_manifests_by_exact_filename() {
        let cmake = Manifest::from_path(Path::new("/p/CMakeLists.txt"));
        let meson = Manifest::from_path(Path::new("/p/meson.build"));
        let compdb = Manifest::from_path(Path::new("/p/compile_commands.json"));

        assert_eq!(cmake.map(|m| m.ecosystem), Some(Ecosystem::Cpp));
        assert_eq!(meson.map(|m| m.ecosystem), Some(Ecosystem::Cpp));
        assert_eq!(compdb.map(|m| m.ecosystem), Some(Ecosystem::Cpp));
    }

    #[test]
    fn recognizes_csproj_by_extension_with_any_project_name() {
        let first = Path::new("/p/Acme.Core.csproj");
        let second = Path::new("/p/Acme Services.csproj");

        let manifests = [first, second].map(Manifest::from_path);

        assert_eq!(
            manifests,
            [
                Some(Manifest {
                    path: first.into(),
                    ecosystem: Ecosystem::CSharp
                }),
                Some(Manifest {
                    path: second.into(),
                    ecosystem: Ecosystem::CSharp
                }),
            ]
        );
    }

    #[test]
    fn recognizes_swiftpm_manifest_by_exact_filename() {
        let path = Path::new("/p/Package.swift");

        let manifest = Manifest::from_path(path);

        assert_eq!(
            manifest,
            Some(Manifest {
                path: path.into(),
                ecosystem: Ecosystem::Swift,
            })
        );
    }

    macro_rules! ignored_swift_manifests {
        ($(($name:ident, $path:literal)),+ $(,)?) => {$(
            #[test]
            fn $name() {
                let path = Path::new($path);

                let manifest = Manifest::from_path(path);

                assert_eq!(manifest, None);
            }
        )+};
    }

    ignored_swift_manifests!(
        (swift_source_is_not_a_manifest, "/p/Billing.swift"),
        (
            swift_manifest_requires_uppercase_package,
            "/p/package.swift"
        ),
        (
            swift_manifest_requires_lowercase_extension,
            "/p/Package.Swift"
        ),
        (
            swift_manifest_in_build_is_ignored,
            "/p/.build/Lib/Package.swift"
        ),
        (
            swift_manifest_in_swiftpm_is_ignored,
            "/p/.swiftpm/Lib/Package.swift"
        ),
    );

    #[test]
    fn csharp_context_and_similar_names_do_not_define_projects() {
        let names = [
            "/p/Acme.sln",
            "/p/Acme.slnx",
            "/p/Directory.Build.props",
            "/p/Acme.CSPROJ",
            "/p/Acme.csproj.user",
            "/p/Acme.fsproj",
            "/p/csproj",
            "/",
        ];

        let manifests = names.map(|name| Manifest::from_path(Path::new(name)));

        assert_eq!(manifests, [const { None }; 8]);
    }

    #[test]
    fn rejects_generic_build_and_hookah_files_as_name_only_manifests() {
        let results = (
            Manifest::from_path(Path::new("/p/Makefile")),
            Manifest::from_path(Path::new("/p/.hookah.toml")),
            Manifest::from_path(Path::new("/p/cmakelists.txt")),
        );

        assert_eq!(results, (None, None, None));
    }
}
