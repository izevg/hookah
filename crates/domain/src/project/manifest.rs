//! `Manifest` value object.
//!
//! A recognized package manifest (`package.json`, `pyproject.toml`, `Cargo.toml`, `pom.xml`,
//! `build.gradle`, `composer.json`, `mago.toml`, `CMakeLists.txt`, `meson.build`,
//! `compile_commands.json`): its path and the ecosystem it implies. It does not parse file
//! contents; adapters do that.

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
    /// Recognizes a manifest by its file name. Returns `None` for any other file.
    pub fn from_path(path: &Path) -> Option<Self> {
        let ecosystem = match path.file_name()?.to_str()? {
            "CMakeLists.txt" | "meson.build" | "compile_commands.json" => Ecosystem::Cpp,
            "package.json" => Ecosystem::Node,
            "composer.json" | "mago.toml" => Ecosystem::Php,
            "pyproject.toml" => Ecosystem::Python,
            "Cargo.toml" => Ecosystem::Rust,
            "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "settings.gradle"
            | "settings.gradle.kts" => Ecosystem::Java,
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
    fn rejects_generic_build_and_hookah_files_as_name_only_manifests() {
        let results = (
            Manifest::from_path(Path::new("/p/Makefile")),
            Manifest::from_path(Path::new("/p/.hookah.toml")),
            Manifest::from_path(Path::new("/p/cmakelists.txt")),
        );

        assert_eq!(results, (None, None, None));
    }
}
