use super::*;

const EXTENSIONS: [&str; 2] = ["VSCODE_EXTENSIONS_DIR", "CURSOR_EXTENSIONS_DIR"];

#[test]
fn exports_the_editor_extension_and_requires_an_output_directory() {
    let fixture = Fixture::new();
    let cmd = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
        cmd.current_dir(fixture.0.join("project"))
            .args(["plugin", "vscode"]);
        cmd
    };
    let missing = cmd().output().unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("--out <dir>"));

    let out = fixture.0.join("export");
    let output = cmd().arg("--out").arg(&out).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_package(&out);
}

#[test]
fn installs_to_the_requested_editor_directory_and_reports_reload() {
    let fixture = Fixture::new();
    for (flag, target) in ["--install-vscode", "--install-cursor"]
        .into_iter()
        .zip(EXTENSIONS)
    {
        let output = fixture
            .command()
            .env(EXTENSIONS[0], fixture.0.join(EXTENSIONS[0]))
            .env(EXTENSIONS[1], fixture.0.join(EXTENSIONS[1]))
            .arg(flag)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let folder = fixture.0.join(target).join("hookah.hookah-dashboard-0.7.0");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains(&folder.display().to_string()));
        assert!(stdout.contains("Developer: Reload Window"));
        assert_package(&folder);
    }
    assert!(!fixture.0.join("home/.vscode").exists());
    assert!(!fixture.0.join("home/.cursor").exists());
}

#[test]
fn reports_an_unchecked_snapshot_without_an_audit() {
    let fixture = Fixture::new();
    let server = fixture.serve();
    assert_eq!(
        server.json("GET", "/api/snapshot", "", "", "200 OK"),
        json!({
            "status": {"overall": null, "problems": 0, "at_ms": null},
            "slop_index": null,
            "check": {"running": false, "last_error": null}
        })
    );
}

fn assert_package(dir: &std::path::Path) {
    let package: Value =
        serde_json::from_slice(&fs::read(dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(package["name"], "hookah-dashboard");
    assert_eq!(package["version"], "0.7.0");
    for file in ["extension.js", "icon.svg", "README.md"] {
        assert!(dir.join(file).is_file(), "{file}");
    }
}
