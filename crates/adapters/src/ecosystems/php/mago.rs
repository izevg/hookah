use std::{
    env::consts::{ARCH, OS},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use serde_json::Value;

use super::config::executable_in;

/// Composer's Mago entry point can download a binary or generate a schema at startup.
/// Resolve its already installed native binary directly to keep hook execution offline.
pub(super) fn resolve(executable: PathBuf, vendor: Option<&Path>) -> Option<PathBuf> {
    let mut prefix = Vec::new();
    File::open(&executable)
        .ok()?
        .take(8192)
        .read_to_end(&mut prefix)
        .ok()?;
    let prefix = String::from_utf8_lossy(&prefix);
    let proxy = prefix.contains("carthage-software/mago/composer/bin/mago")
        || (prefix.contains("namespace Mago\\Internal;") && prefix.contains("ensure_binary("));
    if !proxy
        && executable
            .extension()
            .is_some_and(|ext| ext == "bat" || ext == "cmd")
    {
        let shim = executable.with_extension("");
        if shim.is_file() {
            return resolve(shim, vendor).map(|path| {
                if path == executable.with_extension("") {
                    executable
                } else {
                    path
                }
            });
        }
    }
    if proxy {
        cached(vendor?)
    } else {
        Some(executable)
    }
}

fn cached(vendor: &Path) -> Option<PathBuf> {
    let installed: Value =
        serde_json::from_slice(&fs::read(vendor.join("composer/installed.json")).ok()?).ok()?;
    let packages = installed.get("packages").unwrap_or(&installed).as_array()?;
    let version = packages
        .iter()
        .find(|package| package["name"].as_str() == Some("carthage-software/mago"))?["version"]
        .as_str()?
        .trim_start_matches('v');
    if version.is_empty()
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
        || version == "."
        || version == ".."
    {
        return None;
    }
    let suffixes: &[&str] = match OS {
        "macos" => &["apple-darwin"],
        "windows" => &["pc-windows-msvc"],
        "linux" => &["unknown-linux-musl", "unknown-linux-gnu"],
        "freebsd" => &["unknown-freebsd"],
        _ => return None,
    };
    let release = vendor
        .join("carthage-software/mago/composer/bin")
        .join(version);
    suffixes.iter().find_map(|suffix| {
        executable_in(
            &release.join(format!("mago-{version}-{ARCH}-{suffix}")),
            "mago",
        )
    })
}
