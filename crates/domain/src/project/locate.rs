//! Project location rules.
//!
//! "Nearest manifest wins": given the changed file and the manifests found on the way up from
//! it, pick the project. A pure function over candidate paths; the actual directory walk is the
//! `ProjectLocator` port's job.

use std::path::Path;

use super::{Ecosystem, Manifest, Project};

/// Picks the project for `file` from candidate manifests.
///
/// Only manifests whose directory is an ancestor of `file` count. The deepest directory wins.
/// If several manifests share that directory, prefer an ecosystem that can check `file`.
/// Otherwise, use path order with C# and Swift ranked after the other ecosystems, in that order.
/// Returns `None` when no candidate applies.
pub fn locate_project(file: &Path, candidates: &[Manifest]) -> Option<Project> {
    let depth = |m: &Manifest| m.dir().components().count();
    let applicable: Vec<&Manifest> = candidates
        .iter()
        .filter(|m| file.starts_with(m.dir()))
        .collect();
    let nearest = applicable.iter().map(|m| depth(m)).max()?;
    let mut manifests: Vec<Manifest> = applicable
        .into_iter()
        .filter(|m| depth(m) == nearest)
        .cloned()
        .collect();
    manifests.sort();
    let primary = manifests
        .iter()
        .find(|m| m.ecosystem.can_check(file))
        .or_else(|| {
            manifests.iter().min_by_key(|m| match m.ecosystem {
                Ecosystem::CSharp => 1,
                Ecosystem::Swift => 2,
                _ => 0,
            })
        })?;
    Some(Project {
        root: primary.dir().to_path_buf(),
        ecosystem: primary.ecosystem,
        manifests: manifests.clone(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn m(p: &str) -> Manifest {
        Manifest::from_path(Path::new(p)).unwrap()
    }

    #[test]
    fn nearest_wins() {
        let c = [m("/r/package.json"), m("/r/pkg/package.json")];
        let p = locate_project(Path::new("/r/pkg/src/a.ts"), &c).unwrap();
        assert_eq!(p.root, Path::new("/r/pkg"));
    }

    #[test]
    fn ignores_non_ancestors() {
        let c = [m("/r/other/Cargo.toml")];
        assert!(locate_project(Path::new("/r/pkg/a.rs"), &c).is_none());
        assert!(locate_project(Path::new("/r/pkg/a.rs"), &[]).is_none());
    }

    #[test]
    fn same_dir_prefers_ecosystem_that_checks_file() {
        let c = [m("/r/package.json"), m("/r/Cargo.toml")];
        let p = locate_project(Path::new("/r/src/a.rs"), &c).unwrap();
        assert_eq!(p.ecosystem, Ecosystem::Rust);
        assert_eq!(p.manifests.len(), 2);
        let p = locate_project(Path::new("/r/src/a.ts"), &c).unwrap();
        assert_eq!(p.ecosystem, Ecosystem::Node);
    }

    #[test]
    fn csharp_manifest_wins_for_cs_in_a_mixed_project() {
        let node = m("/r/package.json");
        let csharp = m("/r/zApp.csproj");
        let candidates = [node.clone(), csharp.clone()];
        let file = Path::new("/r/src/Billing.cs");

        let project = locate_project(file, &candidates).unwrap();

        assert_eq!(project.ecosystem, Ecosystem::CSharp);
        assert_eq!(project.manifests, [node, csharp]);
    }

    #[test]
    fn extensionless_probe_prefers_node_in_either_manifest_filename_order() {
        let probe = Path::new("/r/_");
        let node = m("/r/package.json");
        let candidates = [[m("/r/App.csproj"), node.clone()], [m("/r/z.csproj"), node]];

        let ecosystems = candidates.map(|pair| locate_project(probe, &pair).unwrap().ecosystem);

        assert_eq!(ecosystems, [Ecosystem::Node, Ecosystem::Node]);
    }

    #[test]
    fn extensionless_probe_selects_csharp_for_a_csharp_only_root() {
        let probe = Path::new("/r/_");
        let candidates = [m("/r/App.csproj")];

        let project = locate_project(probe, &candidates).unwrap();

        assert_eq!(project.ecosystem, Ecosystem::CSharp);
    }

    #[test]
    fn swift_manifest_wins_for_swift_files_in_a_mixed_project() {
        let swift = m("/r/Package.swift");
        let cargo = m("/r/Cargo.toml");
        let candidates = [swift.clone(), cargo.clone()];
        let file = Path::new("/r/Sources/Billing.swift");

        let project = locate_project(file, &candidates);

        assert_eq!(
            project,
            Some(Project {
                root: "/r".into(),
                ecosystem: Ecosystem::Swift,
                manifests: vec![cargo, swift],
            })
        );
    }

    macro_rules! swift_mixed_root_cases {
        ($(($name:ident, $manifest:literal, $ecosystem:ident)),+ $(,)?) => {$(
            #[test]
            fn $name() {
                let probe = Path::new("/r/_");
                let candidates = [m("/r/Package.swift"), m($manifest)];

                let ecosystem = locate_project(probe, &candidates).map(|p| p.ecosystem);

                assert_eq!(ecosystem, Some(Ecosystem::$ecosystem));
            }
        )+};
    }

    swift_mixed_root_cases!(
        (
            extensionless_probe_prefers_rust_to_swift,
            "/r/Cargo.toml",
            Rust
        ),
        (
            extensionless_probe_prefers_node_to_swift,
            "/r/package.json",
            Node
        ),
        (
            extensionless_probe_prefers_csharp_to_swift,
            "/r/zApp.csproj",
            CSharp
        ),
    );

    #[test]
    fn extensionless_probe_selects_swift_for_a_swift_only_root() {
        let probe = Path::new("/r/_");
        let candidates = [m("/r/Package.swift")];

        let ecosystem = locate_project(probe, &candidates).map(|project| project.ecosystem);

        assert_eq!(ecosystem, Some(Ecosystem::Swift));
    }
}
