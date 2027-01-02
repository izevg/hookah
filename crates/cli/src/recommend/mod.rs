//! `hookah recommend`: print curated stack-harness recommendations.
//!
//! Auto-detects the ecosystem(s) under `--root` (or the current directory) and highlights which
//! check kinds are already configured versus missing. Falls back to all ecosystems when no
//! project is detected or when `--all` is passed.

mod render;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use hookah_application::ports::ProjectLocator;
use hookah_domain::project::{Project, locate_project};
use hookah_domain::toolchain::{CheckKind, StackId, all_stacks, recommendation_for};

use crate::args::RecommendArgs;
use crate::wiring;

const NESTED_DEPTH: usize = 2;

/// Runs `hookah recommend` and returns the exit code.
pub fn run(args: &RecommendArgs) -> i32 {
    let explicit = match args.ecosystem.as_deref() {
        Some(raw) => match StackId::from_name(raw) {
            Some(id) => Some(id),
            None => {
                let _ = writeln!(
                    std::io::stderr(),
                    "hookah: recommend: unknown ecosystem {raw:?} (expected: node, python, rust, java, php, cpp, csharp, swift)"
                );
                return 2;
            }
        },
        None => None,
    };

    let root = resolve_root(args.root.as_deref());
    let detected = if explicit.is_some() || args.all {
        BTreeMap::new()
    } else {
        detect_stacks(&root)
    };

    let stacks = select_stacks(explicit, args.all, &detected);
    let output = if args.json {
        render::json(&stacks, &detected)
    } else {
        render::text(&stacks, &detected)
    };
    let _ = write!(std::io::stdout(), "{output}");
    0
}

fn resolve_root(root: Option<&Path>) -> PathBuf {
    let dir = root.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    std::path::absolute(&dir).unwrap_or(dir)
}

fn detect_stacks(root: &Path) -> BTreeMap<StackId, BTreeSet<CheckKind>> {
    let adapters = wiring::build();
    let ports = adapters.ports();
    let projects = discover_projects(ports.locator, root);
    let mut detected: BTreeMap<StackId, BTreeSet<CheckKind>> = BTreeMap::new();
    for project in &projects {
        let Ok(toolchain) = ports.detector.detect(project) else {
            continue;
        };
        let has_nested_child = projects
            .iter()
            .any(|other| other.root != project.root && other.root.starts_with(&project.root));
        if has_nested_child && toolchain.is_empty() {
            continue;
        }
        let kinds = detected
            .entry(StackId::from_ecosystem(project.ecosystem))
            .or_default();
        for tool in toolchain.tools() {
            kinds.insert(tool.kind);
        }
    }
    detected
}

fn discover_projects(locator: &dyn ProjectLocator, root: &Path) -> Vec<Project> {
    let mut dirs = vec![root.to_path_buf()];
    if let Ok(nested) = locator.nested_roots(root, NESTED_DEPTH) {
        dirs.extend(nested);
    }
    let mut projects: Vec<Project> = Vec::new();
    for dir in dirs {
        let probe = dir.join("_");
        let Ok(manifests) = locator.manifests_above(&probe) else {
            continue;
        };
        if let Some(project) = locate_project(&probe, &manifests)
            && !projects
                .iter()
                .any(|existing| existing.root == project.root)
        {
            projects.push(project);
        }
    }
    projects
}

fn select_stacks(
    explicit: Option<StackId>,
    all: bool,
    detected: &BTreeMap<StackId, BTreeSet<CheckKind>>,
) -> Vec<&'static hookah_domain::toolchain::StackRecommendation> {
    if let Some(id) = explicit {
        return vec![recommendation_for(id)];
    }
    if all || detected.is_empty() {
        return all_stacks().iter().collect();
    }
    detected.keys().map(|&id| recommendation_for(id)).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    struct FakeLocator {
        manifests: Vec<hookah_domain::project::Manifest>,
        nested: Vec<PathBuf>,
    }

    impl ProjectLocator for FakeLocator {
        fn manifests_above(
            &self,
            _: &Path,
        ) -> Result<Vec<hookah_domain::project::Manifest>, hookah_application::PortError> {
            Ok(self.manifests.clone())
        }

        fn nested_roots(
            &self,
            _: &Path,
            _: usize,
        ) -> Result<Vec<PathBuf>, hookah_application::PortError> {
            Ok(self.nested.clone())
        }
    }

    #[test]
    fn discover_projects_deduplicates_repeated_roots_and_keeps_distinct_ones() {
        let locator = FakeLocator {
            manifests: vec![
                hookah_domain::project::Manifest::from_path(Path::new("/r/package.json")).unwrap(),
                hookah_domain::project::Manifest::from_path(Path::new("/r/sub/pyproject.toml"))
                    .unwrap(),
            ],
            nested: vec![PathBuf::from("/r"), PathBuf::from("/r/sub")],
        };
        let found = discover_projects(&locator, Path::new("/r"));
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].root, PathBuf::from("/r"));
        assert_eq!(found[1].root, PathBuf::from("/r/sub"));
    }

    #[test]
    fn explicit_ecosystem_overrides_detection() {
        let mut detected = BTreeMap::new();
        detected.insert(StackId::Rust, BTreeSet::new());
        let chosen = select_stacks(Some(StackId::Python), false, &detected);
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].id, StackId::Python);
    }

    #[test]
    fn empty_detection_or_all_flag_returns_every_stack() {
        let empty = BTreeMap::new();
        let detected = BTreeMap::from([(StackId::Node, BTreeSet::new())]);

        let fallback = select_stacks(None, false, &empty);
        let all = select_stacks(None, true, &detected);
        let scoped = select_stacks(None, false, &detected);

        assert_eq!(fallback.len(), 8);
        assert_eq!(all.len(), 8);
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].id, StackId::Node);
    }

    #[test]
    fn csharp_output_omits_ast_grep() {
        let stack = recommendation_for(StackId::CSharp);
        let detected = BTreeMap::new();

        let text = render::text(&[stack], &detected);
        let json = render::json(&[stack], &detected);

        assert!(text.contains("Roslyn SDK analyzers"));
        assert!(json.contains("Roslyn SDK analyzers"));
        assert!(!text.to_ascii_lowercase().contains("ast-grep"));
        assert!(!json.to_ascii_lowercase().contains("ast-grep"));
    }

    #[test]
    fn detects_swift_without_lint_for_an_unconfigured_package() {
        let root =
            std::env::temp_dir().join(format!("hookah-recommend-swift-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Package.swift"), "").unwrap();

        let detected = detect_stacks(&root);

        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            detected.keys().copied().collect::<Vec<_>>(),
            [StackId::Swift]
        );
        assert!(!detected[&StackId::Swift].contains(&CheckKind::Lint));
    }

    #[test]
    fn swift_recommendation_renders_required_lint_in_json() {
        let stack = recommendation_for(StackId::Swift);
        let detected = BTreeMap::new();

        let output = render::json(&[stack], &detected);
        let document: serde_json::Value = serde_json::from_str(&output).unwrap();
        let swift = &document["stacks"][0];
        let lint = &swift["entries"][1];

        assert_eq!(swift["id"], "swift");
        assert_eq!(lint["kind"], "lint");
        assert_eq!(lint["required"], true);
        assert_eq!(lint["recommended"], "SwiftLint");
    }

    #[test]
    fn resolve_root_and_detect_stacks_cover_single_and_workspace_layouts() {
        let base =
            std::env::temp_dir().join(format!("hookah-recommend-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let workspace = base.join("workspace");
        std::fs::create_dir_all(workspace.join("child")).unwrap();
        std::fs::write(workspace.join("package.json"), r#"{"name":"root"}"#).unwrap();
        std::fs::write(
            workspace.join("child/pyproject.toml"),
            "[project]\nname = \"c\"\n",
        )
        .unwrap();
        let solo = base.join("solo");
        std::fs::create_dir_all(&solo).unwrap();
        std::fs::write(solo.join("package.json"), r#"{"name":"solo"}"#).unwrap();
        std::fs::write(solo.join("App.csproj"), "<Project />").unwrap();

        let abs = resolve_root(Some(&workspace));
        let detected = detect_stacks(&abs);
        let solo_detected = detect_stacks(&solo);

        let _ = std::fs::remove_dir_all(&base);

        assert!(abs.is_absolute());
        assert!(abs.ends_with("workspace"));
        assert!(detected.contains_key(&StackId::Python));
        assert!(!detected.contains_key(&StackId::Node));
        assert!(solo_detected.contains_key(&StackId::Node));
        assert!(!solo_detected.contains_key(&StackId::CSharp));
    }
}
