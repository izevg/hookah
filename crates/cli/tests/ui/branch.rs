use super::*;

fn repository() -> Fixture {
    let fixture = Fixture::new();
    fixture.git(&["init", "-b", "main"]);
    fs::write(
        fixture.0.join("project/.hookah.toml"),
        "[slop.thresholds]\nmax_cc = 1\n",
    )
    .unwrap();
    fs::write(fixture.0.join("project/app.rs"), "fn feature() {}\n").unwrap();
    fixture.git(&["add", ".hookah.toml", "app.rs"]);
    fixture.git(&["commit", "-m", "base"]);
    fixture.git(&["checkout", "-b", "feature"]);
    fs::write(
        fixture.0.join("project/app.rs"),
        "fn feature() {\n    if true { todo!(); }\n}\n",
    )
    .unwrap();
    fixture.git(&["add", "app.rs"]);
    fixture.git(&["commit", "-m", "feature"]);
    fixture
}

#[test]
fn reads_the_committed_branch_and_structured_findings() {
    let fixture = repository();
    let server = fixture.serve();

    let value = server.json("GET", "/api/slop/branch?base=main", "", "", "200 OK");

    assert_eq!(value["v"], 2);
    assert_eq!(value["schema_version"], "2.0.0-evidence");
    assert_eq!(value["partial"], false);
    let branch = &value["branch"];
    assert_eq!(branch["target"], "head");
    assert_eq!(branch["include_uncommitted"], false);
    assert_eq!(branch["requested_base"], "main");
    assert_eq!(branch["resolved_base"], "main");
    assert!(branch["merge_base"].as_str().unwrap().len() >= 40);
    assert_eq!(branch["before"]["summary"]["review_sites"], 0);
    assert_eq!(branch["after"]["summary"]["review_sites"], 1);
    assert_eq!(branch["touched_files"]["shared"], 1);
    assert_eq!(branch["changed_lines"]["app.rs"], json!([[1, 3]]));
    let finding = &value["after_finding_details"][0];
    assert_eq!(finding["path"], "app.rs");
    assert_eq!(finding["line"], 1);
    assert_eq!(finding["rule"], "slop/complexity");
    assert!(!finding["message"].as_str().unwrap().is_empty());
}

#[test]
fn working_tree_adds_uncommitted_files_without_changing_the_index() {
    let fixture = repository();
    let root = fixture.0.join("project");
    fs::write(root.join("staged.rs"), "fn staged() {}\n").unwrap();
    fixture.git(&["add", "staged.rs"]);
    fs::write(root.join("untracked.rs"), "fn untracked() {}\n").unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let server = fixture.serve();

    let value = server.json(
        "GET",
        "/api/slop/branch?base=HEAD&include_uncommitted=true",
        "",
        "",
        "200 OK",
    );
    let index_after = fs::read(root.join(".git/index")).unwrap();
    let clean = server.json(
        "GET",
        "/api/slop/branch?base=HEAD&include_uncommitted=false",
        "",
        "",
        "200 OK",
    );

    assert_eq!(value["branch"]["target"], "working_tree");
    assert_eq!(value["branch"]["include_uncommitted"], true);
    assert_eq!(value["branch"]["touched_files"]["added"], 2);
    assert_eq!(
        value["branch"]["changed_lines"]["untracked.rs"],
        json!([[1, 1]])
    );
    assert_eq!(index_after, index);
    assert_eq!(clean["branch"]["touched_files"]["after"], 0);
    assert_eq!(clean["after_finding_details"], json!([]));
}

fn bad_branch_query(query: &str) -> serde_json::Value {
    let fixture = repository();
    let server = fixture.serve();
    server.json(
        "GET",
        &format!("/api/slop/branch?{query}"),
        "",
        "",
        "400 Bad Request",
    )
}

#[test]
fn rejects_empty_branch_base() {
    let data = bad_branch_query("base=");
    assert!(
        data["error"]
            .as_str()
            .unwrap()
            .contains("nonempty base ref"),
        "{data}"
    );
}

#[test]
fn rejects_whitespace_branch_base() {
    let data = bad_branch_query("base=%20");
    assert!(
        data["error"]
            .as_str()
            .unwrap()
            .contains("nonempty base ref"),
        "{data}"
    );
}

#[test]
fn rejects_leading_dash_branch_base() {
    let data = bad_branch_query("base=%2DHEAD");
    assert!(
        data["error"]
            .as_str()
            .unwrap()
            .contains("nonempty base ref"),
        "{data}"
    );
}

#[test]
fn rejects_unknown_branch_base() {
    let data = bad_branch_query("base=missing");
    assert!(
        data["error"]
            .as_str()
            .unwrap()
            .contains("Cannot resolve base ref missing"),
        "{data}"
    );
}

#[test]
fn rejects_non_boolean_include_uncommitted() {
    let data = bad_branch_query("base=main&include_uncommitted=1");
    assert!(
        data["error"]
            .as_str()
            .unwrap()
            .contains("must be true or false"),
        "{data}"
    );
}

#[test]
fn forbids_branch_request_outside_registered_worktrees() {
    let fixture = repository();
    let server = fixture.serve();

    let data = server.json(
        "GET",
        "/api/slop/branch?base=main&worktree=..",
        "",
        "",
        "403 Forbidden",
    );

    assert!(!data["error"].as_str().unwrap().is_empty());
}

#[test]
fn overview_prefers_upstream_then_remote_default_then_local_base() {
    let fixture = repository();
    let server = fixture.serve();
    let detected = || server.json("GET", "/api/overview", "", "", "200 OK")["branch_base"].clone();

    let local = detected();
    fixture.git(&["update-ref", "refs/remotes/origin/main", "main"]);
    fixture.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);
    let remote = detected();
    fixture.git(&["branch", "release/0.9.0", "main"]);
    fixture.git(&["branch", "--set-upstream-to=release/0.9.0"]);
    let upstream = detected();
    fixture.git(&["checkout", "main"]);
    let same_branch = detected();

    assert_eq!(local, "main");
    assert_eq!(remote, "origin/main");
    assert_eq!(upstream, "release/0.9.0");
    assert!(same_branch.is_null());
}

#[test]
fn lists_branches_for_a_linked_worktree_and_omits_symbolic_remote_refs() {
    let fixture = repository();
    fixture.git(&["branch", "release/0.9.0", "main"]);
    fixture.git(&["worktree", "add", "../sibling", "release/0.9.0"]);
    fixture.git(&["update-ref", "refs/remotes/origin/main", "main"]);
    fixture.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);
    let server = fixture.serve();

    let branches = server.json(
        "GET",
        "/api/slop/refs?worktree=../sibling",
        "",
        "",
        "200 OK",
    );
    let forbidden = server.json("GET", "/api/slop/refs?worktree=..", "", "", "403 Forbidden");

    let mut refs = branches["refs"].as_array().unwrap().clone();
    refs.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    assert_eq!(
        refs,
        json!(["feature", "main", "origin/main", "release/0.9.0"])
            .as_array()
            .unwrap()
            .to_owned()
    );
    assert!(!forbidden["error"].as_str().unwrap().is_empty());
}
