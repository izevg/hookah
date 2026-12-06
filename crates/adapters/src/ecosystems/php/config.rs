use std::fs;
use std::path::{Component, Path, PathBuf};

use quick_xml::{Reader, events::Event};
use serde_json::Value;
use toml_edit::DocumentMut;

pub(super) struct Config<'a> {
    pub root: &'a Path,
    pub composer: Value,
    pub bin_dir: PathBuf,
    pub vendor_dir: PathBuf,
    path_dirs: Vec<PathBuf>,
}

impl<'a> Config<'a> {
    pub fn load(root: &'a Path) -> Self {
        let composer: Value = fs::read(root.join("composer.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let vendor = composer
            .pointer("/config/vendor-dir")
            .and_then(Value::as_str)
            .unwrap_or("vendor");
        let bin_dir = composer
            .pointer("/config/bin-dir")
            .and_then(Value::as_str)
            .map_or_else(|| Path::new(vendor).join("bin"), PathBuf::from);
        let path_dirs = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        let vendor_dir = root.join(vendor);
        Self {
            root,
            composer,
            bin_dir: root.join(bin_dir),
            vendor_dir,
            path_dirs,
        }
    }

    pub fn file(&self, names: &[&'static str]) -> Option<&'static str> {
        names
            .iter()
            .copied()
            .find(|name| self.root.join(name).is_file())
    }

    pub fn package(&self, packages: &[&str]) -> bool {
        ["require", "require-dev"].iter().any(|key| {
            packages
                .iter()
                .any(|name| self.composer[key].get(*name).is_some())
        })
    }

    pub fn local(&self, name: &str) -> Option<PathBuf> {
        executable_in(&self.bin_dir, name)
    }

    pub fn binary(&self, name: &str) -> Option<PathBuf> {
        let resolve = |candidate: PathBuf, vendor| {
            if name == "mago" {
                super::mago::resolve(candidate, vendor)
            } else {
                Some(candidate)
            }
        };
        self.local(name)
            .and_then(|path| resolve(path, Some(self.vendor_dir.as_path())))
            .or_else(|| {
                self.path_dirs.iter().find_map(|dir| {
                    let path = executable_in(&self.root.join(dir), name)?;
                    resolve(path, None)
                })
            })
    }

    pub fn guard(&self) -> bool {
        fs::read_to_string(self.root.join("mago.toml"))
            .ok()
            .and_then(|text| text.parse::<DocumentMut>().ok())
            .is_some_and(|toml| {
                toml.get("guard")
                    .is_some_and(toml_edit::Item::is_table_like)
            })
    }

    pub fn phpstan_uses_configured_paths(&self, config: &str) -> bool {
        // Includes can define the paths outside the primary configuration.
        fs::read_to_string(self.root.join(config)).is_ok_and(|text| {
            text.lines()
                .filter(|line| !line.trim_start().starts_with('#'))
                .any(|line| {
                    line.split(['{', ',']).any(|entry| {
                        entry.split_once(':').is_some_and(|(key, _)| {
                            matches!(key.trim().trim_matches(['\'', '"']), "paths" | "includes")
                        })
                    })
                })
        })
    }

    pub fn phpcs(&self) -> Option<&'static str> {
        self.file(&[
            "phpcs.xml",
            ".phpcs.xml",
            "phpcs.xml.dist",
            ".phpcs.xml.dist",
        ])
    }

    pub fn phpcs_has_paths(&self) -> bool {
        let Some(xml) = self
            .phpcs()
            .and_then(|path| fs::read_to_string(self.root.join(path)).ok())
        else {
            return false;
        };
        let mut reader = Reader::from_str(&xml);
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) if e.name().as_ref() == b"file" => return true,
                Ok(Event::Eof) | Err(_) => return false,
                _ => {}
            }
        }
    }

    pub fn psalm_unused(&self, config: &str) -> PsalmUnused {
        let Ok(xml) = fs::read_to_string(self.root.join(config)) else {
            return PsalmUnused::Disabled;
        };
        let mut reader = Reader::from_str(&xml);
        loop {
            match reader.read_event() {
                Ok(Event::Start(e) | Event::Empty(e)) if e.local_name().as_ref() == b"psalm" => {
                    let mut unused = PsalmUnused::Implicit;
                    for attr in e.attributes().flatten() {
                        let value = attr.value.as_ref();
                        if matches!(
                            attr.key.as_ref(),
                            b"findUnusedCode" | b"findUnusedVariablesAndParams"
                        ) && matches!(value, b"false" | b"0")
                        {
                            return PsalmUnused::Disabled;
                        }
                        if attr.key.as_ref() == b"findUnusedCode" && matches!(value, b"true" | b"1")
                        {
                            unused = PsalmUnused::Enabled;
                        }
                    }
                    return unused;
                }
                Ok(Event::Eof) | Err(_) => return PsalmUnused::Disabled,
                _ => {}
            }
        }
    }

    pub fn psr4_roots(&self, dev: bool) -> impl Iterator<Item = PathBuf> {
        let key = if dev { "autoload-dev" } else { "autoload" };
        self.composer[key]["psr-4"]
            .as_object()
            .into_iter()
            .flat_map(|map| map.values())
            .flat_map(|value| {
                value
                    .as_array()
                    .map_or(std::slice::from_ref(value), Vec::as_slice)
            })
            .filter_map(Value::as_str)
            .filter_map(project_relative)
    }
}

pub(super) fn project_relative(path: &str) -> Option<PathBuf> {
    let mut relative = PathBuf::new();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(relative)
}

#[derive(PartialEq, Eq)]
pub(super) enum PsalmUnused {
    Implicit,
    Enabled,
    Disabled,
}

pub(super) fn executable_in(dir: &Path, name: &str) -> Option<PathBuf> {
    let suffixes = if cfg!(windows) {
        &[".exe", ".bat", ".cmd"][..]
    } else {
        &[""][..]
    };
    suffixes
        .iter()
        .map(|suffix| dir.join(format!("{name}{suffix}")))
        .find(|path| {
            fs::metadata(path).is_ok_and(|meta| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    meta.is_file() && meta.permissions().mode() & 0o111 != 0
                }
                #[cfg(not(unix))]
                meta.is_file()
            })
        })
}
