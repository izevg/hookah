//! Dashboard CLI and loopback protocol through the built binary.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod vscode;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "dashboard-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("project")).unwrap();
        Self(root)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
        cmd.arg("ui")
            .current_dir(self.0.join("project"))
            .env("HOME", self.0.join("home"))
            .env("USERPROFILE", self.0.join("home"))
            .env("XDG_CONFIG_HOME", self.0.join("home/config"))
            .env("PI_CODING_AGENT_DIR", self.0.join("home/pi"))
            .env("HERMES_HOME", self.0.join("home/hermes"))
            .env("OPENCLAW_STATE_DIR", self.0.join("home/openclaw"))
            .env("HOOKAH_CACHE_DIR", self.0.join("cache"));
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut child = self
            .command()
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if child.try_wait().unwrap().is_some() {
                return child.wait_with_output().unwrap();
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                panic!("UI command {args:?} should exit: {output:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .env("GIT_CONFIG_GLOBAL", self.0.join("no-git-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .current_dir(self.0.join("project"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {:?}", output);
    }

    fn serve(&self) -> Server {
        let mut server = Server {
            child: self
                .command()
                .args(["--port", "0"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
            port: 0,
        };
        let stdout = server.child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line).unwrap();
            let _ = tx.send(line);
        });
        let line = rx.recv_timeout(Duration::from_secs(15)).unwrap();
        server.port = line
            .trim_end()
            .strip_prefix("hookah ui: http://127.0.0.1:")
            .unwrap()
            .parse()
            .unwrap();
        assert_ne!(server.port, 0);
        server
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Server {
    child: Child,
    port: u16,
}

impl Server {
    fn fetch(&self, method: &str, route: &str, headers: &str, body: &str) -> (String, String) {
        let request = format!(
            "{method} {route} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            self.port,
            body.len()
        );
        self.raw(&request)
    }

    fn raw(&self, request: &str) -> (String, String) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .unwrap_or_else(|err| panic!("{request:?}: {err}"));
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains("X-Content-Type-Options: nosniff"));
        assert!(headers.contains("Cache-Control: no-store"));
        assert!(headers.contains("Connection: close"));
        assert!(headers.contains("Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:"));
        assert!(!headers.contains("Access-Control-Allow-Origin"));
        assert!(headers.contains(&format!("Content-Length: {}\r\n", body.len())));
        (headers.to_owned(), body.to_owned())
    }

    fn json(&self, method: &str, route: &str, headers: &str, input: &str, status: &str) -> Value {
        let (headers, body) = self.fetch(method, route, headers, input);
        assert!(
            headers.starts_with(&format!("HTTP/1.1 {status}\r\n")),
            "{headers}\n{body}"
        );
        assert!(headers.contains("Content-Type: application/json; charset=utf-8"));
        serde_json::from_str(&body).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const CSRF: &str = "X-Hookah-UI: 1\r\n";

fn snippet(port: u16) -> Value {
    json!({
        "name": "Hookah Dashboard",
        "command": format!("hookah ui --port {port}"),
        "icon": "lint",
        "stopOnSettle": true,
        "previewUrl": format!("http://127.0.0.1:{port}"),
        "autoOpenPreview": true,
    })
}

fn assert_json_null(obj: &Value, key: &str) {
    assert_eq!(
        obj.as_object().and_then(|map| map.get(key)),
        Some(&Value::Null),
        "expected explicit null key `{key}` in {obj}"
    );
}

fn assert_asset(server: &Server, route: &str, media: &str, expected: &str) {
    let (headers, body) = server.fetch("GET", route, "", "");
    assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(headers.contains(&format!("Content-Type: {media}; charset=utf-8\r\n")));
    assert!(body.contains(expected));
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
fn ui_server_rejects_a_busy_port() {
    let fixture = Fixture::new();
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = occupied.local_addr().unwrap().port().to_string();

    let output = fixture.run(&["--port", &port]);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains(&format!("cannot bind 127.0.0.1:{port}"))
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

#[test]
fn ui_serves_assets_and_refuses_bad_requests() {
    let fixture = Fixture::new();
    let server = fixture.serve();
    assert_asset(&server, "/", "text/html", "<title>Hookah dashboard</title>");
    assert_asset(&server, "/style.css", "text/css", ".masthead");
    assert_asset(
        &server,
        "/app.js",
        "application/javascript",
        "/api/overview",
    );
    let (headers, _) = server.fetch("GET", "/api/check", "", "");
    assert!(headers.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
    assert!(headers.lines().any(|line| line == "Allow: POST"));
    let (headers, _) = server.fetch("POST", "/", "", "");
    assert!(headers.starts_with("HTTP/1.1 405 Method Not Allowed"));
    assert!(headers.lines().any(|line| line == "Allow: GET"));
    server.json("POST", "/not-found", "", "", "404 Not Found");
    server.json(
        "GET",
        "/api/worktrees",
        "Origin: http://external.test\r\n",
        "",
        "200 OK",
    );
    server.json("POST", "/api/check", "", "", "403 Forbidden");
    server.json("POST", "/api/setup", CSRF, "null", "400 Bad Request");
    let (headers, _) = server.raw("GET / HTTP/1.1\r\nHost: forbidden.test\r\n\r\n");
    assert!(headers.starts_with("HTTP/1.1 403 Forbidden"));
    let (headers, _) = server.raw("POST /api/check HTTP/1.1\r\nContent-Length: 8192\r\n\r\n");
    assert!(headers.starts_with("HTTP/1.1 413 Payload Too Large"));
}

#[test]
fn ui_reports_overview_worktrees_and_check_results_for_a_non_git_root() {
    let fixture = Fixture::new();
    let server = fixture.serve();

    let data = server.json("GET", "/api/overview", "", "", "200 OK");
    let rows = server.json("GET", "/api/worktrees", "", "", "200 OK");
    let started = server.json("POST", "/api/check", CSRF, "{}", "202 Accepted");
    let completed = wait_for_ui_check(&server, Duration::from_secs(3)).expect("check completed");

    assert_eq!(data["name"], "project");
    assert!(data["root"].as_str().unwrap().ends_with("/project"));
    assert_json_null(&data, "branch");
    assert_eq!(data["current"], true);
    assert_json_null(&data["status"], "overall");
    assert_eq!(data["status"]["problems"], 0);
    assert_json_null(&data["status"], "at_ms");
    assert_eq!(data["status"]["projects"], json!([]));
    assert_eq!(data["slop"]["overall"]["v"], 2);
    assert_eq!(data["slop"]["overall"]["schema_version"], "2.0.0-evidence");
    assert_eq!(data["slop"]["overall"]["root"], data["root"]);
    assert_eq!(data["slop"]["overall"]["changed_only"], false);
    assert!(data["slop"]["changed"]["error"].is_string());
    assert!(data["agents"].is_array());
    assert!(data["config"]["slop_mode"].is_string());
    assert_eq!(
        data["check"],
        json!({"running":false,"last_error":null,"last_output":null})
    );
    assert_eq!(
        serde_json::from_str::<Value>(data["t3_snippet"].as_str().unwrap()).unwrap(),
        snippet(server.port)
    );
    assert_eq!(
        rows,
        json!([{"path":data["root"], "name":"project", "branch":null,
        "current":true,"overall":null,"problems":0,"at_ms":null,"changed_files":0,"diff_slop":null,"running":false}])
    );
    assert_eq!(started, json!({"started":true}));
    let check = &completed["check"];
    assert_eq!(check["running"], false);
    assert!(check["last_output"].as_str().unwrap().contains("skipped"));
    assert!(check["last_error"].is_string());
}

#[test]
fn ui_inspects_linked_worktrees_and_forbids_other_directories() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-b", "main"]);
    fs::write(
        fixture.0.join("project/legacy.ts"),
        "const value = unknownValue as any;\n",
    )
    .unwrap();
    fixture.git(&["add", "legacy.ts"]);
    fixture.git(&["commit", "-m", "init"]);
    let sibling = fixture.0.join("sibling + tree");
    fixture.git(&[
        "worktree",
        "add",
        "-b",
        "sibling",
        sibling.to_str().unwrap(),
    ]);
    fs::write(
        sibling.join("fresh.ts"),
        "export function ready() { return 1; }\n",
    )
    .unwrap();

    let server = fixture.serve();
    let trees = server.json("GET", "/api/worktrees", "", "", "200 OK");
    let rows = trees.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let current = rows.iter().find(|row| row["current"] == true).unwrap();
    let other = rows.iter().find(|row| row["current"] == false).unwrap();
    assert_eq!(current["branch"], "main");
    assert_eq!(current["diff_slop"]["findings_count"], 0);
    assert_eq!(other["branch"], "sibling");
    assert_eq!(other["name"], "sibling + tree");
    assert_eq!(other["changed_files"], 1);
    assert_eq!(other["diff_slop"]["findings_count"], 0);
    let query = other["path"]
        .as_str()
        .unwrap()
        .replace(' ', "%20")
        .replace('+', "%2B");
    let data = server.json(
        "GET",
        &format!("/api/overview?worktree={query}"),
        "",
        "",
        "200 OK",
    );
    assert_eq!(data["root"], other["path"]);
    assert_eq!(data["current"], false);
    assert_eq!(data["slop"]["changed"]["changed_only"], true);
    assert!(
        data["slop"]["overall"]["summary"]["findings_count"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(data["slop"]["changed"]["files"][0]["path"], "fresh.ts");
    assert_eq!(data["slop"]["changed"]["files"][0]["is_test"], false);
    assert_eq!(data["slop"]["changed"]["files"][0]["max_cc"], 1);
    assert_eq!(
        data["slop"]["changed"]["families"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    server.json("GET", "/api/overview?worktree=", "", "", "403 Forbidden");
    server.json("GET", "/api/overview?worktree=..", "", "", "403 Forbidden");
    server.json(
        "GET",
        "/api/overview?worktree=not-a-worktree",
        "",
        "",
        "403 Forbidden",
    );
    server.json(
        "POST",
        "/api/check",
        CSRF,
        r#"{"worktree":".."}"#,
        "403 Forbidden",
    );
    server.json(
        "POST",
        "/api/setup",
        CSRF,
        r#"{"worktree":".."}"#,
        "403 Forbidden",
    );
    let setup = server.json(
        "POST",
        "/api/setup",
        CSRF,
        &json!({"worktree":other["path"]}).to_string(),
        "200 OK",
    );
    assert_eq!(setup["ok"], true);
    assert!(setup["messages"].is_array());

    fs::write(sibling.join("unsafe.ts"), "const risky = source as any;\n").unwrap();
    let dirty = server.json("GET", "/api/worktrees", "", "", "200 OK");
    let rows = dirty.as_array().unwrap();
    let sibling_row = rows.iter().find(|row| row["branch"] == "sibling").unwrap();
    let current_row = rows.iter().find(|row| row["current"] == true).unwrap();
    assert_eq!(current_row["diff_slop"]["findings_count"], 0);
    assert!(sibling_row["diff_slop"]["findings_count"].as_u64().unwrap() > 0);

    fs::remove_file(sibling.join(".git")).unwrap();
    let init = Command::new("git")
        .arg("init")
        .arg("-b")
        .arg("unrelated")
        .arg(&sibling)
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    server.json(
        "GET",
        &format!("/api/overview?worktree={query}"),
        "",
        "",
        "403 Forbidden",
    );
}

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

fn setup_node_ui_fixture() -> Fixture {
    let fixture = Fixture::new();
    let project = fixture.0.join("project");
    fixture.git(&["init", "-b", "main"]);
    fs::write(
        project.join("package.json"),
        r#"{"name":"dashboard-fixture","version":"1.0.0"}"#,
    )
    .unwrap();
    fixture.git(&["add", "package.json"]);
    fixture.git(&["commit", "-m", "initial"]);
    fs::write(project.join("uncommitted.ts"), "export const value = 1;\n").unwrap();
    fixture
}

fn wait_for_ui_check(server: &Server, timeout: Duration) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        let report = server.json("GET", "/api/overview", "", "", "200 OK");
        if report["check"]["running"] == false {
            return Some(report);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn ui_reports_initial_worktree_and_detected_project_tools() {
    let fixture = setup_node_ui_fixture();
    let server = fixture.serve();

    let first = server.json("GET", "/api/overview", "", "", "200 OK");
    let trees = server.json("GET", "/api/worktrees", "", "", "200 OK");

    let trees = trees.as_array().unwrap();
    let rows = first["status"]["projects"].as_array().unwrap();
    let row = rows[0].as_object().unwrap();
    assert_eq!(first["branch"], "main");
    assert_eq!(trees.len(), 1);
    assert_eq!(trees[0]["current"], true);
    assert_eq!(trees[0]["path"], first["root"]);
    assert_eq!(rows.len(), 1);
    assert_eq!(row["root"], first["root"]);
    assert_eq!(row["ecosystem"], "node");
    assert!(row.contains_key("status"), "{first}");
    assert_eq!(row["status"], Value::Null);
    assert!(row["tools"].is_array());
    assert!(row["missing"].is_array());
}

#[test]
fn ui_reports_saved_check_status_and_matching_snapshot() {
    let fixture = setup_node_ui_fixture();
    let server = fixture.serve();
    server.json("POST", "/api/check", CSRF, "", "202 Accepted");

    let report = wait_for_ui_check(&server, Duration::from_secs(4)).expect("check completed");
    let snapshot = server.json("GET", "/api/snapshot", "", "", "200 OK");

    let status = &report["status"];
    let snapshot_obj = snapshot.as_object().unwrap();
    let project_status_obj = status["projects"][0]["status"].as_object().unwrap();
    let check_obj = report["check"].as_object().unwrap();
    assert_eq!(status["overall"], "pass", "{report}");
    assert!(status["at_ms"].is_u64());
    assert_eq!(project_status_obj["standing"], "pass");
    assert_eq!(project_status_obj["phase"], "stop");
    assert!(snapshot_obj.contains_key("slop"), "{snapshot}");
    assert!(project_status_obj.contains_key("slop"), "{status}");
    assert!(snapshot_obj["slop"].is_object(), "{snapshot}");
    assert_eq!(snapshot["status"]["overall"], "pass");
    assert_eq!(snapshot["status"]["at_ms"], status["at_ms"]);
    assert_eq!(snapshot_obj["slop"], project_status_obj["slop"]);
    assert_eq!(snapshot["check"]["running"], false);
    assert!(check_obj.contains_key("last_error"), "{report}");
    assert_eq!(check_obj["last_error"], Value::Null);
    assert!(
        check_obj["last_output"]
            .as_str()
            .unwrap()
            .starts_with("ok .")
    );
}
