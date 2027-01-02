use crate::store::cache_dir::{project_cache_dir, try_project_cache_path};
use hookah_domain::toolchain::{CheckKind, Tool};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn cache(root: &Path) -> Option<PathBuf> {
    if try_project_cache_path(root)?.starts_with(root) {
        return None;
    }
    project_cache_dir(root).ok()
}

pub(super) fn create(root: &Path, name: &str) -> Option<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = cache(root)?.join(format!("swift-{}-{stamp}-{id}", std::process::id()));
    std::fs::create_dir(&dir).ok()?;
    Some(dir.join(name))
}

// Muter 17 treats a .json path as a directory. JSON is valid YAML, so
// give it a private .yml copy without changing the package configuration.
pub(super) fn muter_config(root: &Path, config: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(config).ok()?;
    serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes).ok()?;
    let path = create(root, "muter.conf.yml")?;
    if std::fs::write(&path, bytes).is_err() {
        remove(&path);
        return None;
    }
    Some(path)
}

pub(in crate::ecosystems::swift) fn report_path(root: &Path, tool: &Tool) -> Option<PathBuf> {
    if tool.kind != CheckKind::Test || tool.name != "swift test" {
        return None;
    }
    private_path(root, tool, "--xunit-output", "results.xml")
}

fn private_path(root: &Path, tool: &Tool, flag: &str, name: &str) -> Option<PathBuf> {
    let args = tool.command.expand_args(&[]);
    let path = PathBuf::from(&args.windows(2).find(|pair| pair[0] == flag)?[1]);
    let dir = path.parent()?;
    let cache = try_project_cache_path(root)?;
    (path.file_name()? == name
        && dir.parent()? == cache
        && dir.file_name()?.to_str()?.starts_with("swift-")
        && !dir.is_symlink())
    .then_some(path)
}

fn remove(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir(dir);
    }
}

pub(in crate::ecosystems::swift) fn cleanup(root: &Path, tool: &Tool) {
    let path = match (tool.kind, tool.name.as_str()) {
        (CheckKind::Mutation, "muter") => {
            private_path(root, tool, "--configuration", "muter.conf.yml")
        }
        _ => report_path(root, tool),
    };
    if let Some(path) = path {
        remove(&path);
    }
}
