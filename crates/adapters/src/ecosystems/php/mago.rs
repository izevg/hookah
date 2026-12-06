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
    let suffixes = target_suffixes(OS)?;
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

fn target_suffixes(os: &str) -> Option<&'static [&'static str]> {
    match os {
        "macos" => Some(&["apple-darwin"]),
        "windows" => Some(&["pc-windows-msvc"]),
        "linux" => Some(&["unknown-linux-musl", "unknown-linux-gnu"]),
        "freebsd" => Some(&["unknown-freebsd"]),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-php-mago-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        fn bin(&self, rel: &str, content: &str) -> PathBuf {
            let name = if cfg!(windows) {
                format!("{rel}.exe")
            } else {
                rel.to_owned()
            };
            let path = self.write(&name, content);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn target_suffixes_map_supported_operating_systems() {
        assert_eq!(target_suffixes("macos"), Some(&["apple-darwin"][..]));
        assert_eq!(target_suffixes("windows"), Some(&["pc-windows-msvc"][..]));
        assert_eq!(
            target_suffixes("linux"),
            Some(&["unknown-linux-musl", "unknown-linux-gnu"][..])
        );
        assert_eq!(target_suffixes("freebsd"), Some(&["unknown-freebsd"][..]));
        assert_eq!(target_suffixes("solaris"), None);
    }

    #[test]
    fn resolve_follows_bat_and_cmd_wrappers_without_bypassing_direct_proxies() {
        let dir = Dir::new();
        let vendor = dir.0.join("vendor");
        let proxy_body = "<?php // carthage-software/mago/composer/bin/mago";

        // Wrapper around a non-proxy shim resolves back to the wrapper itself.
        let bat = dir.write("plain/mago.bat", "@echo off\r\n");
        dir.write("plain/mago", "#!/bin/sh\n");
        assert_eq!(resolve(bat.clone(), Some(&vendor)), Some(bat));

        // Wrapper around a proxy shim resolves to None until the cached native binary exists.
        let bat_proxy = dir.write("wrapped/mago.bat", "@echo off\r\n");
        let cmd_proxy = dir.write("wrapped/mago.cmd", "@echo off\r\n");
        let sh_other = dir.write("wrapped/mago.sh", "#!/bin/sh\n");
        dir.write("wrapped/mago", proxy_body);
        assert_eq!(resolve(bat_proxy.clone(), Some(&vendor)), None);
        assert_eq!(resolve(cmd_proxy, Some(&vendor)), None);
        assert_eq!(resolve(sh_other.clone(), Some(&vendor)), Some(sh_other));

        // Once the cached native binary exists, the .bat wrapper resolves to that binary.
        let Some(suffix) = target_suffixes(OS).and_then(|s| s.first()) else {
            return;
        };
        dir.write(
            "vendor/composer/installed.json",
            r#"{"packages":[{"name":"carthage-software/mago","version":"v1.2.3"}]}"#,
        );
        let native = dir.bin(
            &format!(
                "vendor/carthage-software/mago/composer/bin/1.2.3/mago-1.2.3-{ARCH}-{suffix}/mago"
            ),
            "",
        );
        assert_eq!(resolve(bat_proxy, Some(&vendor)), Some(native));

        // A .bat file that is itself a proxy must not follow a non-proxy sibling.
        let direct_bat = dir.write("direct/mago.bat", proxy_body);
        dir.write("direct/mago", "#!/bin/sh\n");
        let empty_vendor = dir.0.join("empty-vendor");
        assert_eq!(resolve(direct_bat, Some(&empty_vendor)), None);

        // Internal Mago proxy detection requires both the namespace and ensure_binary markers.
        let ns_only = dir.write("markers/ns_only", "<?php namespace Mago\\Internal;");
        let fn_only = dir.write("markers/fn_only", "<?php ensure_binary();");
        let both = dir.write(
            "markers/both",
            "<?php namespace Mago\\Internal; ensure_binary();",
        );
        assert_eq!(resolve(ns_only.clone(), Some(&empty_vendor)), Some(ns_only));
        assert_eq!(resolve(fn_only.clone(), Some(&empty_vendor)), Some(fn_only));
        assert_eq!(resolve(both, Some(&empty_vendor)), None);
    }

    #[test]
    fn cached_rejects_empty_dot_and_traversal_versions() {
        let Some(suffix) = target_suffixes(OS).and_then(|s| s.first()) else {
            return;
        };
        for version in ["", "bad/ver", ".", ".."] {
            let dir = Dir::new();
            dir.write(
                "vendor/composer/installed.json",
                &format!(
                    r#"{{"packages":[{{"name":"carthage-software/mago","version":"{version}"}}]}}"#
                ),
            );
            let release = dir
                .0
                .join("vendor/carthage-software/mago/composer/bin")
                .join(version)
                .join(format!("mago-{version}-{ARCH}-{suffix}"));
            fs::create_dir_all(&release).unwrap();
            let bin = release.join(if cfg!(windows) { "mago.exe" } else { "mago" });
            fs::write(&bin, "").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
            }
            assert_eq!(cached(&dir.0.join("vendor")), None, "version={version:?}");
        }
    }
}
