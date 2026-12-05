//! T3 Code's project action format and atomic config update.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::num::NonZeroU16;
use std::path::Path;

use serde_json::{Map, Value, json};

const NAME: &str = "Hookah Dashboard";

pub(super) fn fixed_port(port: Option<u16>) -> Result<u16, &'static str> {
    NonZeroU16::new(port.unwrap_or(super::DEFAULT_PORT))
        .map(NonZeroU16::get)
        .ok_or("T3 Code requires a fixed port for its preview URL")
}

pub(super) fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

fn entry(port: u16) -> Map<String, Value> {
    Map::from_iter([
        ("name".into(), json!(NAME)),
        ("command".into(), json!(format!("hookah ui --port {port}"))),
        ("icon".into(), json!("lint")),
        ("stopOnSettle".into(), json!(true)),
        ("previewUrl".into(), json!(url(port))),
        ("autoOpenPreview".into(), json!(true)),
    ])
}

pub(super) fn snippet(port: u16) -> String {
    format!("{:#}", Value::Object(entry(port)))
}

fn merge(before: Option<&str>, port: u16) -> Result<Option<String>, String> {
    let mut config = match before {
        Some(text) => serde_json::from_str::<Map<String, Value>>(text)
            .map_err(|err| format!("invalid t3.json: {err}"))?,
        None => Map::new(),
    };
    let scripts = config
        .entry("scripts")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("t3.json scripts must be an array")?;
    let wanted = entry(port);
    match scripts
        .iter_mut()
        .filter_map(Value::as_object_mut)
        .find(|script| script.get("name").and_then(Value::as_str) == Some(NAME))
    {
        Some(script) => {
            if wanted
                .iter()
                .all(|(key, value)| script.get(key) == Some(value))
            {
                return Ok(None);
            }
            script.extend(wanted);
        }
        None => scripts.push(Value::Object(wanted)),
    }
    Ok(Some(format!("{:#}\n", Value::Object(config))))
}

pub(super) fn install(root: &Path, port: u16) -> Result<&'static str, Box<dyn std::error::Error>> {
    let path = root.join("t3.json");
    let staging = root.join(".t3.json.hookah.tmp");
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .map_err(|err| format!("cannot stage t3.json: {err}"))?;
    let result = write(file, &path, &staging, port);
    let _ = fs::remove_file(staging);
    result
}

fn write(
    mut file: fs::File,
    path: &Path,
    staging: &Path,
    port: u16,
) -> Result<&'static str, Box<dyn std::error::Error>> {
    let before = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            file.set_permissions(metadata.permissions())?;
            Some(fs::read_to_string(path)?)
        }
        Ok(_) => return Err("t3.json must be a regular file".into()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    let Some(after) = merge(before.as_deref(), port)? else {
        return Ok("unchanged");
    };
    file.write_all(after.as_bytes())?;
    drop(file);
    fs::rename(staging, path)?;
    Ok(if before.is_some() {
        "updated"
    } else {
        "created"
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn an_unreadable_config_path_is_an_error_instead_of_an_empty_config() {
        let path = std::env::current_exe().unwrap();
        let staging =
            std::env::temp_dir().join(format!("dashboard-staging-{}", std::process::id()));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&staging)
            .unwrap();
        let result = write(file, &path.join("t3.json"), &staging, 43117);
        assert!(fs::read(&staging).unwrap().is_empty());
        fs::remove_file(staging).unwrap();
        assert_eq!(
            result
                .unwrap_err()
                .downcast_ref::<io::Error>()
                .unwrap()
                .kind(),
            io::ErrorKind::NotADirectory
        );
    }

    #[test]
    fn merge_preserves_top_level_values_and_adds_a_scripts_array() {
        let text = merge(Some(r#"{"iconPath":"dashboard.svg"}"#), 43117)
            .unwrap()
            .unwrap();
        let config: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(config["iconPath"], "dashboard.svg");
        assert_eq!(config["scripts"], json!([entry(43117)]));
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn merge_skips_unrelated_scripts_even_when_they_use_hookah() {
        let before = r#"{"scripts":[42,{"name":"Check","command":"hookah ui --port 4"}]}"#;
        let text = merge(Some(before), 43117).unwrap().unwrap();
        let config: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            config["scripts"],
            json!([42,{"name":"Check","command":"hookah ui --port 4"},entry(43117)])
        );
    }
}
