//! Read SDK projects and their nearest shared inputs without evaluating MSBuild.
mod solution;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use hookah_domain::project::Project;
use serde_json::Value;

use crate::ecosystems::{java::xml, output::normalize};

pub(super) use solution::Graph;

pub(super) fn extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case(ext))
}

pub(super) fn ancestors(dir: &Path) -> impl Iterator<Item = &Path> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(key).map(PathBuf::from);
    dir.ancestors().scan(false, move |stop, path| {
        if *stop || home.as_deref() == Some(path) {
            return None;
        }
        *stop = path.join(".git").exists();
        Some(path)
    })
}

pub(super) fn nearest(dir: &Path, name: &str) -> Option<PathBuf> {
    ancestors(dir).map(|p| p.join(name)).find(|p| p.is_file())
}

pub(super) fn json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn resolve(dir: &Path, include: &str) -> PathBuf {
    normalize(&dir.join(include.trim().replace('\\', "/")))
}

#[derive(Debug, Default)]
pub(super) struct CsProject {
    pub path: PathBuf,
    pub references: BTreeSet<PathBuf>,
    pub packages: BTreeSet<String>,
    pub properties: BTreeMap<String, String>,
}

impl CsProject {
    pub fn owner(project: &Project) -> Option<Self> {
        let path = project
            .manifests
            .iter()
            .map(|m| &m.path)
            .find(|p| extension(p, "csproj") && p.parent() == Some(&project.root))
            .cloned()
            .or_else(|| {
                solution::files(&project.root)
                    .into_iter()
                    .find(|p| extension(p, "csproj"))
            })?;
        Self::read(path)
    }

    fn read(path: PathBuf) -> Option<Self> {
        let dir = path.parent()?;
        let mut model = Self::default();
        for shared in ["Directory.Build.props", "Directory.Packages.props"] {
            if let Some(props) = nearest(dir, shared) {
                model.import(&props)?;
            }
        }
        model.import(&path)?;
        model.path = path;
        Some(model)
    }

    fn import(&mut self, path: &Path) -> Option<()> {
        let doc = xml::parse(&fs::read_to_string(path).ok()?).ok()?;
        if doc.name != "Project" {
            return None;
        }
        for item in doc.descendants() {
            match item.name.as_str() {
                "ProjectReference" => {
                    if let Some(include) = item.attr("Include") {
                        self.references.insert(resolve(path.parent()?, include));
                    }
                }
                // PackageVersion alone only pins a version, it does not install a package.
                "PackageReference" | "GlobalPackageReference" => {
                    if let Some(package) = item.attr("Include") {
                        self.packages.insert(package.trim().to_ascii_lowercase());
                    }
                }
                "IsTestProject"
                | "TestingPlatformDotnetTestSupport"
                | "UseMicrosoftTestingPlatformRunner"
                | "Nullable"
                | "AnalysisLevel"
                | "EnforceCodeStyleInBuild"
                | "AssemblyName" => {
                    self.properties
                        .insert(item.name.clone(), item.text.trim().into());
                }
                _ => {}
            }
        }
        Some(())
    }

    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(&self.path)
    }

    pub fn architecture(&self) -> bool {
        self.packages
            .iter()
            .any(|name| name == "netarchtest.rules" || name.starts_with("tngtech.archunitnet"))
    }

    fn enabled(&self, key: &str) -> bool {
        self.properties
            .get(key)
            .is_some_and(|s| s.eq_ignore_ascii_case("true"))
    }

    pub fn mtp(&self) -> bool {
        self.enabled("TestingPlatformDotnetTestSupport")
            || self.enabled("UseMicrosoftTestingPlatformRunner")
            || self.packages.contains("tunit")
    }

    pub fn test(&self) -> bool {
        if self.properties.contains_key("IsTestProject") {
            return self.enabled("IsTestProject");
        }
        self.mtp()
            || self.architecture()
            || self.packages.iter().any(|p| {
                matches!(
                    p.as_str(),
                    "xunit"
                        | "xunit.v3"
                        | "nunit"
                        | "mstest.testframework"
                        | "mstest"
                        | "microsoft.net.test.sdk"
                )
            })
    }

    pub fn sources(&self) -> Vec<PathBuf> {
        solution::walk(self.dir(), "cs")
    }
}
