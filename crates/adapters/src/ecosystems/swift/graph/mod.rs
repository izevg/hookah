//! SwiftPM describes evaluated manifests. Literal declarations are a best-effort offline fallback.
mod fallback;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hookah_application::{error::PortError, ports::CheckRunner};
use hookah_domain::toolchain::CommandSpec;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::commands::literal;
use super::files::directory;
use crate::ecosystems::cache::{CacheConfig, Input, cached};
use crate::ecosystems::output::normalize;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Graph {
    pub targets: Vec<Target>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Target {
    pub name: String,
    pub test: bool,
    pub dir: PathBuf,
    pub dependencies: Vec<String>,
    default_base: Option<String>,
}

impl Target {
    fn new(name: &str, kind: &str, path: Option<&str>, dependencies: Vec<String>) -> Option<Self> {
        let base = match kind {
            "test" => "Tests",
            "plugin" => "Plugins",
            "regular" | "executable" | "macro" => "Sources",
            _ => return None,
        };
        if name.is_empty() || name.starts_with('-') || name.contains(['/', '\\']) {
            return None;
        }
        let dir = path.map_or_else(|| Path::new(base).join(name), PathBuf::from);
        directory(&dir).then(|| Self {
            name: name.into(),
            test: kind == "test",
            dir: normalize(&dir),
            dependencies,
            default_base: path.is_none().then(|| base.to_owned()),
        })
    }

    fn parse(value: &Value) -> Option<Self> {
        let dependencies = value["dependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d["byName"][0].as_str().or_else(|| d["target"][0].as_str()))
            .map(str::to_owned)
            .collect();
        Self::new(
            value["name"].as_str()?,
            value["type"].as_str()?,
            value["path"].as_str(),
            dependencies,
        )
    }
}

impl Graph {
    // SwiftPM also accepts Sources/*.swift and Tests/*.swift for a single
    // target. Check this after the cache lookup so layout changes are visible.
    fn layout(mut self, root: &Path) -> Self {
        for base in ["Sources", "Tests", "Plugins"] {
            let mut candidates = self
                .targets
                .iter_mut()
                .filter(|t| t.default_base.as_deref() == Some(base));
            if let (Some(target), None) = (candidates.next(), candidates.next())
                && !root.join(&target.dir).is_dir()
                && root.join(base).is_dir()
            {
                target.dir = base.into();
            }
        }
        self
    }

    pub fn owner(&self, file: &Path) -> Option<&Target> {
        self.targets
            .iter()
            .filter(|t| file.starts_with(&t.dir))
            .max_by_key(|t| t.dir.components().count())
    }

    fn parse(json: &str) -> Option<Self> {
        let dump: Value = serde_json::from_str(json).ok()?;
        Some(Self {
            targets: dump["targets"]
                .as_array()?
                .iter()
                .filter_map(Target::parse)
                .collect(),
        })
    }

    pub fn load(
        root: &Path,
        swift: Option<&str>,
        cache: &CacheConfig,
        runner: &dyn CheckRunner,
    ) -> Self {
        let manifest = root.join("Package.swift");
        if !manifest.is_file() {
            return Self::default();
        }
        if let Some(program) = swift {
            let inputs = [Input::File(manifest.clone()), Input::File(program.into())];
            let result = cached(cache, root, "swift-package.json", &inputs, || {
                let command = CommandSpec::new(
                    program,
                    vec![literal("package"), literal("dump-package")],
                    root,
                    Duration::from_secs(10),
                );
                let output = runner.run(&command, &[])?;
                if output.success()
                    && let Some(graph) = Self::parse(&output.stdout)
                {
                    return Ok((graph, vec![]));
                }
                Err(PortError::new("swift package dump-package failed"))
            });
            if let Ok((graph, _)) = result {
                return graph.layout(root);
            }
        }
        fallback::parse(&std::fs::read_to_string(manifest).unwrap_or_default()).layout(root)
    }
}
