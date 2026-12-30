use super::*;

pub(super) fn snippet(port: u16) -> Value {
    json!({
        "name": "Hookah Dashboard",
        "command": format!("hookah ui --port {port}"),
        "icon": "lint",
        "stopOnSettle": true,
        "previewUrl": format!("http://127.0.0.1:{port}"),
        "autoOpenPreview": true,
    })
}

#[test]
fn ui_print_emits_only_a_t3_entry_and_accepts_an_explicit_port() {
    let fixture = Fixture::new();

    let default_out = fixture.run(&["--print-t3-json"]);
    let explicit_out = fixture.run(&["--print-t3-json", "--port", "4242"]);

    assert!(default_out.status.success(), "{default_out:?}");
    assert!(default_out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&default_out.stdout).unwrap(),
        snippet(43117)
    );
    assert!(explicit_out.status.success(), "{explicit_out:?}");
    assert!(explicit_out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&explicit_out.stdout).unwrap(),
        snippet(4242)
    );
    assert!(!fixture.0.join("project/t3.json").exists());
}

#[test]
fn ui_install_creates_t3_config_at_root_and_updates_it_in_place() {
    let fixture = Fixture::new();
    let root = fixture.0.join("explicit root");
    fs::create_dir(&root).unwrap();
    let config = root.join("t3.json");
    let install = |port| {
        fixture.run(&[
            "--root",
            root.to_str().unwrap(),
            "--install-t3",
            "--port",
            port,
        ])
    };
    let created = install("4141");
    assert!(created.status.success(), "{created:?}");
    assert!(
        String::from_utf8(created.stdout)
            .unwrap()
            .contains("created")
    );
    let read = || serde_json::from_slice::<Value>(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(read(), json!({"scripts": [snippet(4141)]}));

    let unrelated = json!({"name":"Dev", "command":"cargo run", "runOnSettle":true});
    let mut with_custom = snippet(4141);
    with_custom["custom"] = json!("keep");
    fs::write(
        &config,
        json!({"iconPath":"logo.svg", "scripts":[unrelated, with_custom, {"name":"Test"}]})
            .to_string(),
    )
    .unwrap();
    let updated = install("4142");
    assert!(updated.status.success(), "{updated:?}");
    assert!(
        String::from_utf8(updated.stdout)
            .unwrap()
            .contains("updated")
    );
    let mut expected = snippet(4142);
    expected["custom"] = json!("keep");
    assert_eq!(
        read(),
        json!({"iconPath":"logo.svg", "scripts":[unrelated, expected, {"name":"Test"}]})
    );
    let installed = fs::read(&config).unwrap();
    let unchanged = install("4142");
    assert!(unchanged.status.success(), "{unchanged:?}");
    assert!(
        String::from_utf8(unchanged.stdout)
            .unwrap()
            .contains("unchanged")
    );
    assert_eq!(fs::read(&config).unwrap(), installed);
}

macro_rules! malformed_t3_config_tests {
    ($(($name:ident, $text:expr)),* $(,)?) => {$(
        #[test]
        fn $name() {
            let fixture = Fixture::new();
            let path = fixture.0.join("project/t3.json");
            fs::write(&path, $text).unwrap();

            let output = fixture.run(&["--install-t3"]);

            assert_eq!(output.status.code(), Some(1));
            assert!(
                String::from_utf8(output.stderr)
                    .unwrap()
                    .contains("t3.json")
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), $text);
            assert!(!fixture.0.join("project/.t3.json.hookah.tmp").exists());
        }
    )*};
}

malformed_t3_config_tests!(
    (ui_install_leaves_broken_json_config_untouched, "{ broken"),
    (ui_install_leaves_array_json_config_untouched, "[]"),
    (
        ui_install_leaves_object_scripts_config_untouched,
        "{\"scripts\":{}}"
    ),
);

#[test]
fn ui_t3_commands_require_a_fixed_port() {
    let fixture = Fixture::new();

    let print_zero = fixture.run(&["--print-t3-json", "--port", "0"]);
    let install_zero = fixture.run(&["--install-t3", "--port", "0"]);

    assert_eq!(print_zero.status.code(), Some(1));
    assert!(
        String::from_utf8(print_zero.stderr)
            .unwrap()
            .contains("fixed port")
    );
    assert_eq!(install_zero.status.code(), Some(1));
    assert!(
        String::from_utf8(install_zero.stderr)
            .unwrap()
            .contains("fixed port")
    );
}

#[test]
fn ui_install_t3_rejects_a_missing_root() {
    let fixture = Fixture::new();

    let output = fixture.run(&["--root", "absent", "--install-t3"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("absent is not a directory")
    );
}

#[cfg(unix)]
#[test]
fn ui_t3_install_refuses_config_symlink() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let project = fixture.0.join("project");
    let external = fixture.0.join("outside.json");
    fs::write(&external, "{}").unwrap();
    symlink(&external, project.join("t3.json")).unwrap();

    let refused = fixture.run(&["--install-t3"]);

    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8(refused.stderr)
            .unwrap()
            .contains("t3.json must be a regular file")
    );
    assert_eq!(fs::read_to_string(&external).unwrap(), "{}");
}
