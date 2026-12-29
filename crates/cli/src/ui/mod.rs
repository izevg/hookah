//! Local dashboard command and editor integrations.

mod api;
mod server;
mod t3;
mod vscode;

use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::process::Command;

use hookah_application::{Ports, ProjectStatus};
use hookah_domain::path::slashed;
use hookah_domain::project::locate_project;
use hookah_domain::status::{Standing, overall};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::args::UiArgs;

const DEFAULT_PORT: u16 = 43117;

pub(super) fn run(args: UiArgs, limit: usize) -> i32 {
    match execute(args, limit) {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(io::stderr(), "hookah ui: {error}");
            1
        }
    }
}

pub(super) fn export_vscode(dir: &Path) -> i32 {
    match vscode::export(dir) {
        Ok(files) => {
            for file in files {
                let action = if file.wrote { "wrote" } else { "unchanged" };
                let _ = writeln!(io::stdout(), "{action} {}", file.path.display());
            }
            0
        }
        Err(error) => {
            let _ = writeln!(io::stderr(), "hookah: plugin: {error}");
            1
        }
    }
}

fn execute(args: UiArgs, limit: usize) -> Result<(), Box<dyn std::error::Error>> {
    let editor = if args.install_vscode {
        Some(vscode::Editor::VsCode)
    } else if args.install_cursor {
        Some(vscode::Editor::Cursor)
    } else {
        None
    };
    if let Some(editor) = editor {
        let path = editor.install()?;
        writeln!(
            io::stdout(),
            "Installed Hookah Dashboard in {}",
            path.display()
        )?;
        writeln!(io::stdout(), "Run Developer: Reload Window in the editor.")?;
        return Ok(());
    }
    if args.print_t3_json {
        writeln!(io::stdout(), "{}", t3::snippet(t3::fixed_port(args.port)?))?;
        return Ok(());
    }
    if args.install_t3 {
        let port = t3::fixed_port(args.port)?;
        writeln!(
            io::stdout(),
            "{} t3.json",
            t3::install(&root(&args)?, port)?
        )?;
        return Ok(());
    }

    let root = root(&args)?;
    let listener = bind(args.port)?;
    let port = listener.local_addr()?.port();
    let url = t3::url(port);
    writeln!(io::stdout(), "hookah ui: {url}")?;
    io::stdout().flush()?;
    if args.open {
        let launch = browser(&url).spawn();
        if let Err(error) = launch {
            let _ = writeln!(io::stderr(), "hookah ui: cannot open browser: {error}");
        }
    }
    server::serve(&listener, api::Dashboard::new(root, port, limit));
    Ok(())
}

fn root(args: &UiArgs) -> io::Result<PathBuf> {
    let requested = args.root.as_deref().unwrap_or(Path::new("."));
    let root = hookah_harness::protocol::canonical_dir(&std::path::absolute(requested)?);
    if root.is_dir() {
        Ok(root)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{} is not a directory", requested.display()),
        ))
    }
}

fn bind(port: Option<u16>) -> io::Result<TcpListener> {
    let bind = |port| TcpListener::bind((Ipv4Addr::LOCALHOST, port));
    if let Some(port) = port {
        return bind(port).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot bind 127.0.0.1:{port}: {error}"),
            )
        });
    }
    (DEFAULT_PORT..=43130)
        .find_map(|port| bind(port).ok())
        .map_or_else(|| bind(0), Ok)
}

fn browser(url: &str) -> Command {
    #[cfg(target_os = "macos")]
    let (program, args) = ("open", vec![url]);
    #[cfg(windows)]
    let (program, args) = ("cmd", vec!["/c", "start", "", url]);
    #[cfg(not(any(target_os = "macos", windows)))]
    let (program, args) = ("xdg-open", vec![url]);
    let mut command = Command::new(program);
    command.args(args);
    command
}

fn standings(projects: &[ProjectStatus]) -> Value {
    let records = || {
        projects
            .iter()
            .filter_map(|project| project.recorded.as_ref())
    };
    json!({
        "overall": overall(records().map(|r| r.status.standing)).map(Standing::name),
        "problems": records().map(|r| r.status.problems).sum::<usize>(),
        "at_ms": records().map(|r| r.at_ms).max(),
    })
}

fn project(row: &ProjectStatus, ports: Ports<'_>) -> Value {
    let mut result = json!({
        "root": slashed(&row.root), "ecosystem": null, "tools": [], "missing": [],
        "status": row.recorded.as_ref().map(|r| json!({
            "phase": r.status.phase.name(), "standing": r.status.standing.name(),
            "problems": r.status.problems, "detail": r.status.detail, "at_ms": r.at_ms,
            "lines": r.status.lines, "slop": crate::slop::render::summary_json(r.status.slop),
            "check_kinds": r.status.phase.check_kinds().iter().map(|kind| kind.name()).collect::<Vec<_>>(),
        })),
    });
    let probe = row.root.join(".hookah");
    if let Some(project) = ports
        .locator
        .manifests_above(&probe)
        .ok()
        .and_then(|manifests| locate_project(&probe, &manifests))
    {
        result["ecosystem"] = json!(project.ecosystem.name());
        match ports.detector.detect(&project) {
            Ok(toolchain) => {
                result["tools"] = json!(
                    toolchain
                        .tools()
                        .iter()
                        .map(|t| json!({
                            "name": t.name, "kind": t.kind.name(),
                        }))
                        .collect::<Vec<_>>()
                );
                result["missing"] = json!(
                    toolchain
                        .missing()
                        .iter()
                        .map(|t| json!({
                            "name": t.name, "kind": t.kind.name(), "hint": t.hint,
                        }))
                        .collect::<Vec<_>>()
                );
            }
            Err(error) => result["detection_error"] = json!(error.to_string()),
        }
    }
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn explicit_ports_bind_loopback_and_report_collisions() {
        let listener = bind(Some(0)).unwrap();
        let address = listener.local_addr().unwrap();
        assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
        let error = bind(Some(address.port())).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("cannot bind {address}"))
        );
    }

    #[test]
    fn automatic_port_prefers_the_requested_range_and_falls_back() {
        let reserved: Vec<_> = (DEFAULT_PORT..=43130)
            .filter_map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())
            .collect();
        let ephemeral = bind(None).unwrap();
        assert!(!(DEFAULT_PORT..=43130).contains(&ephemeral.local_addr().unwrap().port()));
        if let Some(first) = reserved.into_iter().next() {
            let port = first.local_addr().unwrap().port();
            drop(first);
            assert_eq!(bind(None).unwrap().local_addr().unwrap().port(), port);
        }
    }

    #[test]
    fn browser_command_passes_the_loopback_url() {
        let url = "http://127.0.0.1:43117";
        let command = browser(url);
        assert_eq!(command.get_args().last().unwrap(), url);
        #[cfg(target_os = "macos")]
        assert_eq!(command.get_program(), "open");
        #[cfg(windows)]
        assert_eq!(command.get_program(), "cmd");
        #[cfg(not(any(target_os = "macos", windows)))]
        assert_eq!(command.get_program(), "xdg-open");
    }
}
