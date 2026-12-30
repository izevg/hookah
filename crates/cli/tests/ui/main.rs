//! Dashboard CLI and loopback protocol through the built binary.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod branch;
mod fixture;
mod setup;
mod t3;
mod vscode;

use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::process::Command;
use std::time::{Duration, Instant};

use fixture::{Fixture, Server};
use serde_json::{Value, json};
use t3::snippet;

const CSRF: &str = "X-Hookah-UI: 1\r\n";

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
    assert_json_null(&data, "branch_base");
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
    rejects_outside_worktrees(&server);
    let setup = server.json(
        "POST",
        "/api/setup",
        CSRF,
        &json!({"worktree":other["path"]}).to_string(),
        "200 OK",
    );
    assert_eq!(setup["ok"], true);
    assert!(setup["messages"].is_array());

    rejects_replaced_worktree(&server, &sibling, &query);
}

fn rejects_outside_worktrees(server: &Server) {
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
}

fn rejects_replaced_worktree(server: &Server, sibling: &std::path::Path, query: &str) {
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
        .arg(sibling)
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
