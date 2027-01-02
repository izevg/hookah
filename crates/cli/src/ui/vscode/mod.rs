//! Export and install the VS Code and Cursor dashboard package.

mod registry;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use hookah_harness::vscode::{MANIFEST, PLUGIN_FILES};
use serde_json::Value;

const PREFIX: &str = "hookah.hookah-dashboard-";
const STAGING: &str = ".hookah-dashboard-install";

type Error = Box<dyn std::error::Error>;

pub(super) enum Editor {
    VsCode,
    Cursor,
}

impl Editor {
    fn extensions(&self) -> Result<PathBuf, Error> {
        let (variable, folder) = match self {
            Self::VsCode => ("VSCODE_EXTENSIONS_DIR", ".vscode"),
            Self::Cursor => ("CURSOR_EXTENSIONS_DIR", ".cursor"),
        };
        if let Some(path) = std::env::var_os(variable).filter(|path| !path.is_empty()) {
            return Ok(PathBuf::from(path));
        }
        let home = hookah_setup::Env::from_process()
            .home
            .ok_or("Cannot determine the home directory")?;
        Ok(home.join(folder).join("extensions"))
    }

    pub(super) fn install(&self) -> Result<PathBuf, Error> {
        let dir = self.extensions()?;
        install(&dir).map_err(|err| format!("cannot install into {}: {err}", dir.display()).into())
    }
}

pub(super) fn export(dir: &Path) -> Result<Vec<hookah_setup::Installed>, hookah_setup::SetupError> {
    hookah_setup::write_plugin(dir, PLUGIN_FILES)
}

fn version_key(text: &str) -> Option<[u32; 3]> {
    let mut components = text.split('-').next()?.split('.');
    let version = [
        components.next()?.parse().ok()?,
        components.next()?.parse().ok()?,
        components.next()?.parse().ok()?,
    ];
    components.next().is_none().then_some(version)
}

fn install(dir: &Path) -> Result<PathBuf, Error> {
    let manifest: Value = serde_json::from_str(MANIFEST)?;
    let version = manifest["version"]
        .as_str()
        .ok_or("The extension manifest has no version")?;
    let current = version_key(version).ok_or("The extension manifest has an invalid version")?;
    let name = format!("{PREFIX}{version}");
    let target = dir.join(&name);
    fs::create_dir_all(dir)?;

    // Serialize installers in this extension directory. Stage on the same filesystem as the
    // destination so the editor discovers only the published package.
    let lock = dir.join(STAGING);
    fs::create_dir(&lock).map_err(|err| format!("cannot stage at {}: {err}", lock.display()))?;
    let result = publish(&lock, &target)
        .and_then(|()| prune(dir, current))
        .and_then(|()| registry::register(&lock, dir, &target, &name, version));
    // If restoring an existing package failed, leave its backup available for recovery.
    if !lock.join("previous").exists() || result.is_ok() {
        let cleanup = fs::remove_dir_all(&lock);
        if result.is_ok() {
            cleanup?;
        }
    }
    result?;
    Ok(target)
}

fn installed(target: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(format!("{} must be a directory", target.display()).into()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn publish(lock: &Path, target: &Path) -> Result<(), Error> {
    let previous = installed(target)?;
    if previous
        && PLUGIN_FILES.iter().all(|file| {
            let path = target.join(file.path);
            fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                && fs::read_to_string(&path).is_ok_and(|text| text == file.text)
        })
    {
        return Ok(());
    }

    let staged = lock.join("package");
    export(&staged)?;
    let backup = lock.join("previous");
    if previous {
        fs::rename(target, &backup)?;
    }
    if let Err(err) = fs::rename(staged, target) {
        if previous && let Err(restore) = fs::rename(&backup, target) {
            return Err(format!(
                "cannot publish the extension: {err}; cannot restore {}: {restore}",
                backup.display()
            )
            .into());
        }
        return Err(err.into());
    }
    if previous {
        fs::remove_dir_all(backup)?;
    }
    Ok(())
}

fn prune(dir: &Path, current: [u32; 3]) -> Result<(), Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let old = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(PREFIX))
            .and_then(version_key)
            .is_some_and(|version| version < current);
        if old && entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-vscode-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn installs_all_files_and_only_replaces_a_package_that_needs_repair() {
        let fixture = Fixture::new();
        let target = install(&fixture.0).unwrap();
        for file in PLUGIN_FILES {
            assert_eq!(
                fs::read_to_string(target.join(file.path)).unwrap(),
                file.text
            );
        }
        let script = target.join("extension.js");
        let modified = fs::metadata(&script).unwrap().modified().unwrap();
        assert_eq!(install(&fixture.0).unwrap(), target);
        assert_eq!(fs::metadata(&script).unwrap().modified().unwrap(), modified);
        fs::write(&script, "old script").unwrap();
        assert_eq!(install(&fixture.0).unwrap(), target);
        assert!(fs::read_to_string(script).unwrap().contains("activate"));
        assert!(!fixture.0.join(STAGING).exists());
    }

    #[test]
    fn cleans_up_only_older_extension_directories() {
        let fixture = Fixture::new();
        let old = fixture.0.join(format!("{PREFIX}0.6.99"));
        let newer = fixture.0.join(format!("{PREFIX}0.10.0"));
        let unrelated = fixture.0.join("other.extension-0.1.0");
        let file = fixture.0.join(format!("{PREFIX}0.4.0"));
        for folder in [&old, &newer, &unrelated] {
            fs::create_dir(folder).unwrap();
        }
        fs::write(&file, "keep").unwrap();
        install(&fixture.0).unwrap();
        assert!(!old.exists());
        assert!(newer.is_dir() && unrelated.is_dir() && file.is_file());
    }

    #[test]
    fn rejects_a_file_target_and_keeps_previous_versions() {
        let fixture = Fixture::new();
        let old = fixture.0.join(format!("{PREFIX}0.6.0"));
        fs::create_dir(&old).unwrap();
        let target = fixture.0.join(format!("{PREFIX}0.7.0"));
        fs::write(&target, "keep").unwrap();

        assert!(
            install(&fixture.0)
                .unwrap_err()
                .to_string()
                .contains("must be a directory")
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        assert!(old.is_dir());
        assert!(!fixture.0.join(STAGING).exists());
        assert!(install(&target).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_target_and_keeps_symlinked_older_versions() {
        use std::os::unix::fs::symlink;

        let fixture = Fixture::new();
        let outside = Fixture::new();
        let target = fixture.0.join(format!("{PREFIX}0.7.0"));
        symlink(&outside.0, &target).unwrap();
        assert!(install(&fixture.0).is_err());
        fs::remove_file(&target).unwrap();

        let old_link = fixture.0.join(format!("{PREFIX}0.6.0"));
        symlink(&outside.0, &old_link).unwrap();
        install(&fixture.0).unwrap();
        assert!(
            fs::symlink_metadata(&old_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(outside.0.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn publish_fails_before_staging_when_target_parent_is_a_file() {
        let fixture = Fixture::new();
        let lock = fixture.0.join(STAGING);
        fs::create_dir(&lock).unwrap();
        let parent_file = fixture.0.join("not-a-dir");
        fs::write(&parent_file, "x").unwrap();

        assert!(publish(&lock, &parent_file.join("child")).is_err());
        assert!(!lock.join("package").exists());
    }
}
