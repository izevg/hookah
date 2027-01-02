use super::{Language, SourceFile, io_error};
use hookah_application::error::PortError;
use hookah_domain::slop::SlopConfig;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(crate) struct Discovery {
    pub(crate) files: Vec<SourceFile>,
    pub(crate) dirs: Vec<PathBuf>,
}

#[cfg(test)]
pub(crate) fn discover(root: &Path, config: &SlopConfig) -> Result<Discovery, PortError> {
    discover_with_roles(root, config, None)
}

pub(crate) fn discover_with_roles(
    root: &Path,
    config: &SlopConfig,
    is_test_override: Option<&dyn Fn(&Path) -> bool>,
) -> Result<Discovery, PortError> {
    Ok(discover_with_limit(root, config, None, is_test_override)?.unwrap_or_default())
}

pub(crate) fn discover_bounded(
    root: &Path,
    config: &SlopConfig,
    max_non_ui_files: usize,
) -> Result<Option<Discovery>, PortError> {
    discover_with_limit(root, config, Some(max_non_ui_files), None)
}

fn discover_with_limit(
    root: &Path,
    config: &SlopConfig,
    max_non_ui_files: Option<usize>,
    is_test_override: Option<&dyn Fn(&Path) -> bool>,
) -> Result<Option<Discovery>, PortError> {
    let mut dirs = vec![PathBuf::new()];
    let mut discovery = Discovery::default();
    let mut non_ui_count = 0usize;
    while let Some(dir) = dirs.pop() {
        discovery.dirs.push(dir.clone());
        let absolute = root.join(&dir);
        for entry in fs::read_dir(&absolute).map_err(|error| io_error(&absolute, &error))? {
            let entry = entry.map_err(|error| io_error(&absolute, &error))?;
            let name = entry.file_name();
            if !walkable(&name.to_string_lossy()) {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|error| io_error(&entry.path(), &error))?;
            let path = dir.join(name);
            if kind.is_dir() {
                dirs.push(path);
                continue;
            }
            let Some(language) = kind
                .is_file()
                .then(|| source_language(&path, config))
                .flatten()
            else {
                continue;
            };
            non_ui_count += usize::from(language != Language::Ui);
            if max_non_ui_files.is_some_and(|limit| non_ui_count > limit) {
                return Ok(None);
            }
            discovery.files.push(SourceFile {
                is_test: is_test(&path, language)
                    || is_test_override.is_some_and(|check| check(&path)),
                language,
                path,
            });
        }
    }
    Ok(Some(discovery))
}

pub(super) fn walkable(name: &str) -> bool {
    !name.starts_with('.')
        && !name.starts_with("cmake-build-")
        && !matches!(
            name,
            "node_modules"
                | "target"
                | "dist"
                | "build"
                | "out"
                | "coverage"
                | "venv"
                | "__pycache__"
                | "vendor"
                | "CMakeFiles"
                | "_deps"
        )
}

pub(super) fn source_language(path: &Path, config: &SlopConfig) -> Option<Language> {
    let language = language_for_path(path)?;
    (language != Language::Ui || config.rules.ui_a11y).then_some(language)
}

pub(super) fn language_for_path(path: &Path) -> Option<Language> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with('.')
        || name.contains(".generated.")
        || name.contains(".min.")
        || name.ends_with(".d.ts")
        || name.ends_with(".d.mts")
        || name.ends_with(".d.cts")
    {
        return None;
    }
    use hookah_domain::project::Ecosystem;
    match Language::from_extension(path.extension()?.to_str()?)? {
        Language::Swift => Ecosystem::Swift.can_check(path).then_some(Language::Swift),
        Language::CSharp => Ecosystem::CSharp
            .can_check(path)
            .then_some(Language::CSharp),
        language => Some(language),
    }
}

pub(super) fn is_test(path: &Path, language: Language) -> bool {
    use hookah_domain::project::Ecosystem;
    let ecosystem = match language {
        Language::Cpp => Ecosystem::Cpp,
        Language::Swift => Ecosystem::Swift,
        Language::CSharp => Ecosystem::CSharp,
        Language::Node => Ecosystem::Node,
        Language::Python => Ecosystem::Python,
        Language::Rust => Ecosystem::Rust,
        Language::Java => Ecosystem::Java,
        Language::Php => Ecosystem::Php,
        Language::Ui => return false,
    };
    hookah_domain::session::is_test_path(path, ecosystem)
}
