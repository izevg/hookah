//! VS Code and Cursor `extensions.json` registry updates.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use hookah_domain::path::slashed;
use serde_json::{Map, Value, json};

const EXTENSION_ID: &str = "hookah.hookah-dashboard";
const INDEX: &str = "extensions.json";
const OBSOLETE: &str = ".obsolete";

type Error = Box<dyn std::error::Error>;

/// Registers the installed extension in `extensions.json` and clears it from `.obsolete`.
pub(super) fn register(
    lock: &Path,
    dir: &Path,
    target: &Path,
    relative: &str,
    version: &str,
) -> Result<(), Error> {
    update_index(lock, dir, target, relative, version)?;
    clear_obsolete(lock, dir, relative)
}

fn update_index(
    lock: &Path,
    dir: &Path,
    target: &Path,
    relative: &str,
    version: &str,
) -> Result<(), Error> {
    let path = dir.join(INDEX);
    let mut entries = match read_regular(&path)? {
        Some(text) => serde_json::from_str::<Vec<Value>>(&text)
            .map_err(|err| format!("invalid {}: {err}", path.display()))?,
        None => Vec::new(),
    };
    entries.retain(|entry| !is_hookah(entry));
    entries.push(entry(target, relative, version, now_ms()));
    write_atomic(lock, &path, "extensions.json", &Value::Array(entries))
}

fn clear_obsolete(lock: &Path, dir: &Path, relative: &str) -> Result<(), Error> {
    let path = dir.join(OBSOLETE);
    let Some(text) = read_regular(&path)? else {
        return Ok(());
    };
    let mut map = serde_json::from_str::<Map<String, Value>>(&text)
        .map_err(|err| format!("invalid {}: {err}", path.display()))?;
    if map.remove(relative).is_none() {
        return Ok(());
    }
    write_atomic(lock, &path, "obsolete.json", &Value::Object(map))
}

fn read_regular(path: &Path) -> Result<Option<String>, Error> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(fs::read_to_string(path)?)),
        Ok(_) => Err(format!("{} must be a regular file", path.display()).into()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn write_atomic(lock: &Path, path: &Path, stage_name: &str, value: &Value) -> Result<(), Error> {
    let staged = lock.join(stage_name);
    fs::write(&staged, serde_json::to_string(value)?)?;
    fs::rename(&staged, path)?;
    Ok(())
}

fn is_hookah(entry: &Value) -> bool {
    entry["identifier"]["id"]
        .as_str()
        .is_some_and(|id| id.eq_ignore_ascii_case(EXTENSION_ID))
}

fn entry(target: &Path, relative: &str, version: &str, timestamp_ms: u64) -> Value {
    let path = uri_path(&slashed(target));
    json!({
        "identifier": { "id": EXTENSION_ID },
        "version": version,
        "location": { "$mid": 1, "path": path, "scheme": "file" },
        "relativeLocation": relative,
        "metadata": {
            "installedTimestamp": timestamp_ms,
            "pinned": true,
            "source": "vsix"
        }
    })
}

fn uri_path(slashed_path: &str) -> String {
    if slashed_path.starts_with('/') {
        slashed_path.to_owned()
    } else {
        format!("/{slashed_path}")
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hookah-vscode-reg-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn creates_and_updates_extensions_index_preserving_unrelated_entries() {
        let dir = temp("index");
        let lock = dir.join(".lock");
        fs::create_dir(&lock).unwrap();
        let target = dir.join("hookah.hookah-dashboard-0.7.0");

        register(
            &lock,
            &dir,
            &target,
            "hookah.hookah-dashboard-0.7.0",
            "0.7.0",
        )
        .unwrap();
        let first: Vec<Value> =
            serde_json::from_str(&fs::read_to_string(dir.join(INDEX)).unwrap()).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["identifier"]["id"], EXTENSION_ID);
        assert_eq!(first[0]["version"], "0.7.0");
        assert_eq!(
            first[0]["relativeLocation"],
            "hookah.hookah-dashboard-0.7.0"
        );
        assert_eq!(first[0]["location"]["scheme"], "file");
        assert_eq!(first[0]["metadata"]["source"], "vsix");
        assert!(first[0]["metadata"]["installedTimestamp"].as_u64().unwrap() > 1_000_000_000_000);

        let mixed = json!([
            { "identifier": { "id": "other.ext" }, "version": "1.0.0" },
            { "identifier": { "id": "Hookah.Hookah-Dashboard" }, "version": "0.6.0" }
        ]);
        fs::write(dir.join(INDEX), mixed.to_string()).unwrap();

        register(
            &lock,
            &dir,
            &target,
            "hookah.hookah-dashboard-0.7.0",
            "0.7.0",
        )
        .unwrap();
        let second: Vec<Value> =
            serde_json::from_str(&fs::read_to_string(dir.join(INDEX)).unwrap()).unwrap();
        assert_eq!(second.len(), 2);
        assert_eq!(second[0]["identifier"]["id"], "other.ext");
        assert_eq!(second[1]["identifier"]["id"], EXTENSION_ID);
        assert_eq!(second[1]["version"], "0.7.0");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clears_only_the_installed_version_from_obsolete() {
        let dir = temp("obsolete");
        let lock = dir.join(".lock");
        fs::create_dir(&lock).unwrap();
        let target = dir.join("hookah.hookah-dashboard-0.7.0");

        fs::write(
            dir.join(OBSOLETE),
            r#"{"other.ext-1.0.0":true,"hookah.hookah-dashboard-0.7.0":true}"#,
        )
        .unwrap();
        register(
            &lock,
            &dir,
            &target,
            "hookah.hookah-dashboard-0.7.0",
            "0.7.0",
        )
        .unwrap();
        let obsolete: Map<String, Value> =
            serde_json::from_str(&fs::read_to_string(dir.join(OBSOLETE)).unwrap()).unwrap();
        assert_eq!(obsolete.len(), 1);
        assert_eq!(obsolete["other.ext-1.0.0"], Value::Bool(true));

        // Second register leaves .obsolete untouched when entry is already absent.
        let before = fs::read_to_string(dir.join(OBSOLETE)).unwrap();
        register(
            &lock,
            &dir,
            &target,
            "hookah.hookah-dashboard-0.7.0",
            "0.7.0",
        )
        .unwrap();
        assert_eq!(fs::read_to_string(dir.join(OBSOLETE)).unwrap(), before);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_invalid_json_and_formats_uri_paths() {
        assert_eq!(uri_path("/Users/me/ext"), "/Users/me/ext");
        assert_eq!(uri_path("C:/Users/me/ext"), "/C:/Users/me/ext");

        let dir = temp("invalid");
        let lock = dir.join(".lock");
        fs::create_dir(&lock).unwrap();
        let target = dir.join("hookah.hookah-dashboard-0.7.0");

        fs::write(dir.join(INDEX), "not json").unwrap();
        assert!(
            register(
                &lock,
                &dir,
                &target,
                "hookah.hookah-dashboard-0.7.0",
                "0.7.0"
            )
            .unwrap_err()
            .to_string()
            .contains("invalid")
        );
        fs::write(dir.join(INDEX), "[]").unwrap();
        fs::write(dir.join(OBSOLETE), "[]").unwrap();
        assert!(
            register(
                &lock,
                &dir,
                &target,
                "hookah.hookah-dashboard-0.7.0",
                "0.7.0"
            )
            .unwrap_err()
            .to_string()
            .contains("invalid")
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_index_file() {
        use std::os::unix::fs::symlink;

        let dir = temp("symlink");
        let lock = dir.join(".lock");
        fs::create_dir(&lock).unwrap();
        let outside = dir.join("outside.json");
        fs::write(&outside, "[]").unwrap();
        symlink(&outside, dir.join(INDEX)).unwrap();
        let target = dir.join("hookah.hookah-dashboard-0.7.0");

        assert!(
            register(
                &lock,
                &dir,
                &target,
                "hookah.hookah-dashboard-0.7.0",
                "0.7.0"
            )
            .unwrap_err()
            .to_string()
            .contains("must be a regular file")
        );
        assert!(read_regular(&outside.join(INDEX)).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
