//! `ProjectLocator` over the real filesystem.
//!
//! Walks parent directories from the changed file and collects every recognized manifest. The
//! walk ends after the directory holding `.git` (inclusive), before `$HOME` (exclusive), or at
//! the filesystem root. A file that no longer exists is handled by starting at its nearest
//! existing ancestor directory.
//!
//! Post-MVP: cache results by manifest mtime so repeated hook calls skip the walk.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::ProjectLocator;
use hookah_domain::project::Manifest;

use crate::config::env::{self, Host, LOCAL_FILE, PROJECT_FILE};
use crate::ecosystems::cpp::compilation::database::canonical_key;

use super::manifest::manifests_in;

/// Locates manifests by walking up the real filesystem.
#[derive(Debug, Clone)]
pub struct FsLocator {
    home: Option<PathBuf>,
}

impl Default for FsLocator {
    fn default() -> Self {
        Self::new()
    }
}

impl FsLocator {
    /// A locator that stops at the home directory: `$HOME`, or `%USERPROFILE%` on Windows.
    pub fn new() -> Self {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        Self {
            home: std::env::var_os(var)
                .filter(|h| !h.is_empty())
                .map(PathBuf::from),
        }
    }

    /// A locator with an explicit home boundary (or none).
    pub fn with_home(home: Option<PathBuf>) -> Self {
        Self { home }
    }
}

impl ProjectLocator for FsLocator {
    fn manifests_above(&self, file: &Path) -> Result<Vec<Manifest>, PortError> {
        let file = std::path::absolute(file)
            .map_err(|e| PortError::new(format!("cannot resolve {}: {e}", file.display())))?;
        let mut found = Vec::new();
        let Some(start) = file.parent() else {
            return Ok(found);
        };
        for dir in start.ancestors() {
            // A deleted file may sit in a deleted directory: skip until one exists.
            if !dir.is_dir() {
                continue;
            }
            if self.home.as_deref() == Some(dir) {
                break;
            }
            found.extend(manifests_in(dir));
            if dir.join(".git").exists() {
                break;
            }
        }
        Ok(found)
    }

    fn nested_roots(&self, dir: &Path, max_depth: usize) -> Result<Vec<PathBuf>, PortError> {
        let dir = std::path::absolute(dir)
            .map_err(|e| PortError::new(format!("cannot resolve {}: {e}", dir.display())))?;
        let host = Host::from_process();
        let mut excluded = BTreeSet::new();
        record_configured_build_dir(&dir, &host, &mut excluded);
        let mut found = Vec::new();
        let mut level = vec![dir];
        for _ in 0..max_depth {
            let mut next = Vec::new();
            for parent in &level {
                for child in subdirectories(parent) {
                    if excluded.contains(&canonical_key(&child)) {
                        continue;
                    }
                    if child.join(PROJECT_FILE).is_file() || child.join(LOCAL_FILE).is_file() {
                        record_configured_build_dir(&child, &host, &mut excluded);
                    }
                    if !manifests_in(&child).is_empty() {
                        found.push(child.clone());
                    }
                    next.push(child);
                }
            }
            level = next;
        }
        Ok(found)
    }
}

fn record_configured_build_dir(root: &Path, host: &Host, excluded: &mut BTreeSet<PathBuf>) {
    let resolved = env::resolve(root, host);
    if let Some(build_dir) = resolved.cpp.config.build_dir {
        excluded.insert(canonical_key(&resolved.root.join(build_dir)));
    }
}

/// Directory names never searched for nested projects: dependencies, build output, caches.
const SKIPPED: [&str; 9] = [
    "node_modules",
    "target",
    "venv",
    "dist",
    "build",
    "__pycache__",
    "vendor",
    "CMakeFiles",
    "_deps",
];

/// The subdirectories of `dir` worth searching, sorted by name; hidden ones, `SKIPPED`, and
/// generated C++ build directories (`cmake-build-*`) are left out, and so are symlinks.
fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.')
                && !name.starts_with("cmake-build-")
                && !SKIPPED.contains(&name.as_ref())
        })
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use hookah_domain::project::{Ecosystem, Project, locate_project};
    use std::fs;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "hookah-locator-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn nested_roots_skip_build_dirs_configured_by_either_file() {
        let root = Fixture::new();
        let shared = root.0.join("shared");
        let local = root.0.join("local");
        let shared_output = shared.join("generated");
        let local_output = local.join("generated");
        fs::create_dir_all(&shared_output).unwrap();
        fs::create_dir_all(&local_output).unwrap();
        let config = "[cpp]\nbuild_dir = 'generated'\n";
        fs::write(shared.join(PROJECT_FILE), config).unwrap();
        fs::write(local.join(LOCAL_FILE), config).unwrap();
        fs::write(
            shared_output.join("CMakeLists.txt"),
            "project(shared_output)",
        )
        .unwrap();
        fs::write(local_output.join("CMakeLists.txt"), "project(local_output)").unwrap();

        let found = FsLocator::with_home(None).nested_roots(&root.0, 2).unwrap();

        assert_eq!(found, [shared]);
    }

    #[test]
    fn csproj_is_located_inside_solution_context() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let app = root.join("App");
        fs::create_dir_all(app.join("src")).unwrap();
        fs::create_dir(app.join("Decoy.csproj")).unwrap();
        fs::write(root.join("Acme.sln"), "").unwrap();
        fs::write(root.join("Acme.slnx"), "").unwrap();
        fs::write(root.join("Directory.Build.props"), "<Project />").unwrap();
        let manifest = app.join("Acme.App.csproj");
        fs::write(&manifest, "<Project />").unwrap();
        let file = app.join("src/Billing.cs");
        let locator = FsLocator::with_home(root.parent().map(Path::to_path_buf));

        let candidates = locator.manifests_above(&file).unwrap();
        let project = locate_project(&file, &candidates);

        assert_eq!(
            candidates,
            [Manifest {
                path: manifest,
                ecosystem: Ecosystem::CSharp
            }]
        );
        assert_eq!(
            project,
            Some(Project {
                root: app,
                ecosystem: Ecosystem::CSharp,
                manifests: candidates,
            })
        );
    }

    #[test]
    fn nearest_manifest_wins_in_nested_csharp_and_node_projects() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let app = root.join("App");
        let tests = app.join("App.Tests");
        let frontend = tests.join("frontend");
        fs::create_dir_all(&frontend).unwrap();
        fs::write(root.join("package.json"), "{}").unwrap();
        fs::write(app.join("App.csproj"), "<Project />").unwrap();
        fs::write(tests.join("App.Tests.csproj"), "<Project />").unwrap();
        fs::write(frontend.join("package.json"), "{}").unwrap();
        let files = [
            app.join("App.cs"),
            tests.join("AppTests.cs"),
            frontend.join("index.js"),
        ];
        let locator = FsLocator::with_home(root.parent().map(Path::to_path_buf));

        let projects = files.map(|file| {
            let candidates = locator.manifests_above(&file).unwrap();
            let project = locate_project(&file, &candidates).unwrap();
            (project.root, project.ecosystem)
        });
        let nested_roots = locator.nested_roots(root, 3).unwrap();

        assert_eq!(
            projects,
            [
                (app.clone(), Ecosystem::CSharp),
                (tests.clone(), Ecosystem::CSharp),
                (frontend.clone(), Ecosystem::Node)
            ]
        );
        assert_eq!(nested_roots, [app, tests, frontend]);
    }

    #[test]
    fn swift_uses_the_nearest_package_manifest() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let package = root.join("Packages/Billing");
        let sources = package.join("Sources");
        fs::create_dir_all(&sources).unwrap();
        fs::write(root.join("Package.swift"), "").unwrap();
        let manifest = package.join("Package.swift");
        fs::write(&manifest, "").unwrap();
        fs::create_dir(sources.join("Package.swift")).unwrap();
        let file = sources.join("Billing.swift");
        let locator = FsLocator::with_home(root.parent().map(Path::to_path_buf));

        let candidates = locator.manifests_above(&file).unwrap();
        let project = locate_project(&file, &candidates);

        assert_eq!(
            project,
            Some(Project {
                root: package,
                ecosystem: Ecosystem::Swift,
                manifests: vec![Manifest {
                    path: manifest,
                    ecosystem: Ecosystem::Swift,
                }],
            })
        );
    }

    macro_rules! swift_mixed_root_cases {
        ($(($name:ident, $manifest:literal, $contents:literal, $ecosystem:ident)),+ $(,)?) => {$(
            #[test]
            fn $name() {
                let fixture = Fixture::new();
                let root = &fixture.0;
                fs::write(root.join("Package.swift"), "").unwrap();
                fs::write(root.join($manifest), $contents).unwrap();
                let probe = root.join("_");
                let locator = FsLocator::with_home(root.parent().map(Path::to_path_buf));

                let candidates = locator.manifests_above(&probe).unwrap();
                let ecosystem = locate_project(&probe, &candidates).map(|p| p.ecosystem);

                assert_eq!(ecosystem, Some(Ecosystem::$ecosystem));
            }
        )+};
    }

    swift_mixed_root_cases!(
        (
            extensionless_probe_prefers_cargo_before_swift,
            "Cargo.toml",
            "",
            Rust
        ),
        (
            extensionless_probe_prefers_node_after_swift,
            "package.json",
            "{}",
            Node
        ),
    );

    macro_rules! swift_nested_discovery_cases {
        ($(($name:ident, $directory:literal)),+ $(,)?) => {$(
            #[test]
            fn $name() {
                let fixture = Fixture::new();
                let app = fixture.0.join("Packages/Billing");
                let dependency = fixture.0.join($directory).join("Library");
                fs::create_dir_all(&app).unwrap();
                fs::create_dir_all(&dependency).unwrap();
                fs::write(app.join("Package.swift"), "").unwrap();
                fs::write(dependency.join("Package.swift"), "").unwrap();
                let locator = FsLocator::with_home(None);

                let found = locator.nested_roots(&fixture.0, 2).unwrap();

                assert_eq!(found, [app]);
            }
        )+};
    }

    swift_nested_discovery_cases!(
        (nested_roots_skip_swift_packages_in_pods, "Pods"),
        (nested_roots_skip_swift_packages_in_carthage, "Carthage"),
        (
            nested_roots_skip_swift_packages_in_derived_data,
            "DerivedData"
        ),
    );

    #[test]
    fn nested_roots_find_node_manifests_under_a_swift_dependency_directory() {
        let fixture = Fixture::new();
        let root = fixture.0.join("Pods/Tooling");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("package.json"), "{}").unwrap();
        let locator = FsLocator::with_home(None);

        let found = locator.nested_roots(&fixture.0, 2).unwrap();

        assert_eq!(found, [root]);
    }
}
