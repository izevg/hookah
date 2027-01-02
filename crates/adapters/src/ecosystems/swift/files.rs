use hookah_application::ports::BaselineTargets;
use hookah_domain::project::Ecosystem;
use std::path::{Component, Path, PathBuf};

fn local(path: &Path) -> bool {
    path.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

// Use the same generated-directory rules as file classification.
pub(super) fn directory(path: &Path) -> bool {
    local(path) && !path.ends_with(".git") && Ecosystem::Swift.can_check(&path.join("file.swift"))
}

fn nested(root: &Path, dir: &Path) -> bool {
    !dir.as_os_str().is_empty() && root.join(dir).join("Package.swift").is_file()
}

pub(super) fn source<'a>(root: &Path, path: &'a Path) -> Option<&'a Path> {
    let rel = path.strip_prefix(root).unwrap_or(path);
    (local(rel) && Ecosystem::Swift.can_check(rel)).then_some(rel)
}

pub(super) fn walk(root: &Path, start: &Path) -> std::io::Result<Vec<PathBuf>> {
    if !directory(start) || root.join(start).is_symlink() {
        return Ok(vec![]);
    }
    let mut dirs = vec![start.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        if nested(root, &dir) {
            continue;
        }
        for entry in std::fs::read_dir(root.join(&dir))? {
            let entry = entry?;
            let ty = entry.file_type()?;
            let rel = dir.join(entry.file_name());
            if ty.is_dir() && directory(&rel) {
                dirs.push(rel);
            } else if ty.is_file() && Ecosystem::Swift.can_check(&rel) {
                files.push(rel);
            }
        }
    }
    files.sort();
    Ok(files)
}

pub(super) fn baseline(root: &Path) -> BaselineTargets {
    let files = walk(root, Path::new(""));
    BaselineTargets {
        incomplete: files.is_err(),
        targets: files
            .unwrap_or_default()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    }
}
