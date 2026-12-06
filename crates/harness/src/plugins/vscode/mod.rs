//! Dashboard extension package for VS Code and Cursor.

use super::orca::PluginFile;

/// The extension's manifest, also used to determine its installed folder name.
pub const MANIFEST: &str = include_str!("extension/package.json");

/// The files that make up the extension. The dashboard itself is served by the binary.
pub const PLUGIN_FILES: &[PluginFile] = &[
    PluginFile {
        path: "package.json",
        text: MANIFEST,
    },
    PluginFile {
        path: "extension.js",
        text: include_str!("extension/extension.js"),
    },
    PluginFile {
        path: "icon.svg",
        text: include_str!("extension/icon.svg"),
    },
    PluginFile {
        path: "README.md",
        text: include_str!("extension/README.md"),
    },
];

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn manifest_loads_only_shipped_entry_points() {
        let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
        assert_eq!(manifest["name"], "hookah-dashboard");
        assert_eq!(manifest["publisher"], "hookah");
        assert_eq!(manifest["version"], "0.7.0");
        assert_eq!(manifest["engines"]["vscode"], "^1.85.0");
        let main = manifest["main"]
            .as_str()
            .unwrap()
            .strip_prefix("./")
            .unwrap();
        let container = &manifest["contributes"]["viewsContainers"]["activitybar"][0];
        assert_eq!(container["id"], "hookah");
        let icon = container["icon"].as_str().unwrap();
        for path in [main, icon, "package.json", "README.md"] {
            assert!(PLUGIN_FILES.iter().any(|file| file.path == path), "{path}");
        }
        assert!(PLUGIN_FILES.len() <= 4);
    }

    #[test]
    fn declared_views_and_commands_match_the_runtime() {
        let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
        let script = include_str!("extension/extension.js");
        let view = &manifest["contributes"]["views"]["hookah"][0];
        assert_eq!(view["type"], "webview");
        assert_eq!(view["id"], "hookah.dashboard");
        assert!(script.contains(view["id"].as_str().unwrap()));
        assert_eq!(
            manifest["activationEvents"],
            json!(["onStartupFinished", "onView:hookah.dashboard"])
        );
        let commands = manifest["contributes"]["commands"].as_array().unwrap();
        let actual: Vec<_> = commands
            .iter()
            .map(|command| command["command"].as_str().unwrap())
            .collect();
        assert_eq!(
            actual,
            [
                "hookah.openDashboard",
                "hookah.checkChanged",
                "hookah.refresh"
            ]
        );
        assert!(actual.iter().all(|command| script.contains(command)));
        assert_eq!(
            manifest["contributes"]["configuration"]["properties"]["hookah.binary"]["default"],
            "hookah"
        );
    }
}
