use super::*;

#[test]
fn ui_setup_applies_only_project_hooks_and_reports_config_errors() {
    let fixture = Fixture::new();
    let project = fixture.0.join("project");
    fs::create_dir_all(fixture.0.join("home/.claude")).unwrap();
    fs::create_dir_all(fixture.0.join("home/.zcode/cli")).unwrap();
    fs::create_dir_all(fixture.0.join("home/.kimi-code")).unwrap();
    fs::write(
        project.join(".hookah.toml"),
        "[slop]\nmode = 'block'\nprofile = 'strict'\n",
    )
    .unwrap();
    let server = fixture.serve();
    let overview = || server.json("GET", "/api/overview", "", "", "200 OK");
    let setup = || server.json("POST", "/api/setup", CSRF, "", "200 OK");
    let data = overview();
    assert_eq!(data["config"]["slop_mode"], "block");
    assert_eq!(data["config"]["slop_profile"], "strict");
    assert!(
        data["config"]["slop_source"]
            .as_str()
            .unwrap()
            .ends_with(".hookah.toml")
    );
    let agents = data["agents"].as_array().unwrap();
    let agent = |name| {
        agents
            .iter()
            .find(|row| row["harness"] == name)
            .unwrap_or_else(|| panic!("Missing {name}: {agents:?}"))
    };
    assert_eq!(agent("claude")["status"], "missing");
    assert_eq!(agent("zcode")["status"], "user");
    assert_eq!(
        agent("kimi")["user_command"],
        "hookah setup kimi --scope user"
    );

    fs::create_dir(project.join(".claude")).unwrap();
    let config = project.join(".claude/settings.json");
    fs::write(&config, "{ invalid").unwrap();
    assert_eq!(setup()["ok"], false);
    assert_eq!(fs::read_to_string(&config).unwrap(), "{ invalid");
    fs::remove_file(&config).unwrap();
    let result = setup();
    assert_eq!(result["ok"], true, "{result}");
    assert!(
        result["messages"]
            .as_array()
            .unwrap()
            .contains(&json!("claude: project hooks configured"))
    );
    assert!(
        result["messages"]
            .as_array()
            .unwrap()
            .contains(&json!("zcode: run hookah setup zcode --scope user"))
    );
    let text = fs::read_to_string(&config).unwrap();
    assert!(text.contains("hook claude"));
    assert!(
        overview()["agents"]
            .as_array()
            .unwrap()
            .contains(&json!({"harness":"claude","status":"ok","user_command":null}))
    );
    assert!(!project.join("zcode.json").exists());
    assert!(!fixture.0.join("home/.zcode/cli/config.json").exists());
    assert_eq!(setup()["ok"], true);
    assert_eq!(fs::read_to_string(&config).unwrap(), text);
}

#[cfg(unix)]
macro_rules! project_setup_symlink_tests {
    ($(($name:ident, $target:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            use std::os::unix::fs::symlink;

            let fixture = Fixture::new();
            let project = fixture.0.join("project");
            let external = fixture.0.join("outside.json");
            fs::write(&external, "{}").unwrap();
            fs::create_dir_all(fixture.0.join("home/.claude")).unwrap();
            fs::create_dir(project.join(".claude")).unwrap();
            let link = project.join(".claude").join($target);
            symlink(&external, &link).unwrap();
            let server = fixture.serve();

            let result = server.json("POST", "/api/setup", CSRF, "", "200 OK");

            assert_eq!(result["ok"], false, "{result}");
            assert!(
                result["messages"]
                    .to_string()
                    .contains("inside the worktree")
            );
            assert_eq!(fs::read_to_string(&external).unwrap(), "{}");
        }
    )*};
}

#[cfg(unix)]
project_setup_symlink_tests!(
    (ui_project_setup_refuses_settings_symlink, "settings.json"),
    (
        ui_project_setup_refuses_tmp_symlink,
        "settings.json.hookah.tmp"
    ),
    (
        ui_project_setup_refuses_bak_symlink,
        "settings.json.hookah.bak"
    ),
);
