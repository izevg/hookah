#![allow(clippy::unwrap_used)]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::worktrees::parse_trees;
use super::*;

fn wait_for_check(dashboard: &Dashboard, path: &Path) -> Check {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let check = dashboard.check_state(path);
        if !check.running {
            return check;
        }
        assert!(Instant::now() < deadline, "check has not settled");
        std::thread::yield_now();
    }
}

#[test]
fn deduplicates_only_the_same_worktree_and_resets_output_for_the_next_run() {
    let root = PathBuf::from("/workspace");
    let sibling = root.join("sibling");
    let dashboard = Arc::new(Dashboard::new(root.clone(), 43117, 37));
    let (finish, blocked) = mpsc::channel();
    let (entered, received) = mpsc::channel();

    assert_eq!(
        dashboard.start_check(root.clone(), move |path, limit| {
            assert_eq!(path, Path::new("/workspace"));
            entered.send(limit).unwrap();
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            (Some("finished".into()), Some("degraded".into()))
        }),
        Ok(true)
    );
    assert_eq!(received.recv_timeout(Duration::from_secs(2)).unwrap(), 37);
    assert!(dashboard.check_state(&root).running);
    assert_eq!(
        dashboard.start_check(root.clone(), |_, _| panic!("duplicate check ran")),
        Ok(false)
    );
    assert_eq!(
        dashboard.start_check(sibling.clone(), |_, _| (Some("sibling".into()), None)),
        Ok(true)
    );
    assert_eq!(
        wait_for_check(&dashboard, &sibling).last_output.as_deref(),
        Some("sibling")
    );

    finish.send(()).unwrap();
    let last = wait_for_check(&dashboard, &root);
    assert_eq!(last.last_output.as_deref(), Some("finished"));
    assert_eq!(last.last_error.as_deref(), Some("degraded"));
    let (finish, blocked) = mpsc::channel();
    assert_eq!(
        dashboard.start_check(root.clone(), move |_, _| {
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            panic!("fixture check panicked")
        }),
        Ok(true)
    );
    let running = dashboard.check_state(&root);
    assert!(running.running && running.last_error.is_none() && running.last_output.is_none());
    finish.send(()).unwrap();
    let ended = wait_for_check(&dashboard, &root);
    assert_eq!(
        ended.last_error.as_deref(),
        Some("Check stopped after an internal error")
    );
    assert!(ended.last_output.is_none());
}

#[test]
fn porcelain_ignores_bare_prunable_and_non_directory_entries() {
    let cwd = std::env::current_dir().unwrap();
    let name = cwd.to_str().unwrap();
    let manifest = cwd.join("Cargo.toml");
    let unknown = cwd.join("missing-worktree");
    let text = format!(
        "worktree {name}\0bare\0\0worktree {name}\0prunable expired\0\0\
         worktree {}\0HEAD aaa\0\0worktree {}\0HEAD bbb\0\0\
         worktree {name}\0HEAD ccc\0branch refs/heads/first\0\0\
         worktree {name}\0HEAD ddd\0detached\0\0",
        manifest.display(),
        unknown.display()
    );
    let found = parse_trees(&text);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].branch.as_deref(), Some("first"));
    assert_eq!(found[1].branch, None);
    assert_eq!(found[0].path, cwd);
}

#[test]
fn configured_user_hooks_win_and_zcode_uses_the_standalone_cli_scope() {
    let mut d = Detection {
        target: Target::Zcode,
        binary: None,
        config_dir: true,
        project: Some(true),
        user: false,
    };
    assert_eq!(
        agent(&d),
        json!({"harness":"zcode","status":"user","user_command":"hookah setup zcode --scope user"})
    );
    d.user = true;
    assert_eq!(agent(&d)["status"], "ok");
    d.target = Target::Claude;
    d.user = false;
    assert_eq!(agent(&d)["status"], "ok");
    d.project = Some(false);
    assert_eq!(
        agent(&d),
        json!({"harness":"claude","status":"missing","user_command":null})
    );
    d.user = true;
    assert_eq!(agent(&d)["status"], "ok");
    d.target = Target::Kimi;
    d.user = false;
    d.project = None;
    assert_eq!(agent(&d)["status"], "user");
}

#[test]
fn setup_env_overrides_cwd_for_the_requested_worktree() {
    let target = Path::new("/hookah-worktree-override");
    assert_eq!(setup_env(target).cwd, target);
}
