//! One Roslyn pass per project. Reports are private to a single invocation.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::graph::{Graph, ancestors, json, nearest};
use crate::config::env::Host;
use crate::ecosystems::python::detect::env::{exe_names, is_executable};
use crate::store::cache_dir::project_cache_dir;
use hookah_domain::project::Project;
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool, Toolchain};

fn program(host: &Host, name: &str) -> Option<String> {
    let path = (host.var)("PATH")?;
    let names = exe_names(name, host.windows);
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| is_executable(p))
        .map(|p| p.to_string_lossy().into_owned())
}

struct LocalTool {
    command: String,
    version: String,
}

fn registration(name: &str, package: &str, tool: &serde_json::Value) -> Option<LocalTool> {
    let mut commands = tool["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str());
    let registered = commands
        .clone()
        .find(|cmd| *cmd == name || (name == "csharpier" && *cmd == "dotnet-csharpier"));
    let command = match registered {
        Some(command) => command,
        None if package.eq_ignore_ascii_case(name) => commands.next().unwrap_or(name),
        None => return None,
    };
    Some(LocalTool {
        command: command.to_owned(),
        version: tool["version"].as_str().unwrap_or_default().to_owned(),
    })
}

fn local(dir: &Path, name: &str) -> Option<LocalTool> {
    for parent in ancestors(dir) {
        let path = parent.join(".config/dotnet-tools.json");
        if !path.is_file() {
            continue;
        }
        let manifest = json(&path)?;
        for (package, tool) in manifest.get("tools")?.as_object()? {
            if let Some(local) = registration(name, package, tool) {
                return Some(local);
            }
        }
        if manifest["isRoot"] == true {
            break;
        }
    }
    None
}

pub(super) fn literal(text: impl Into<String>) -> Arg {
    Arg::Literal(text.into())
}

fn tool(
    root: &Path,
    kind: CheckKind,
    name: &str,
    program: &str,
    args: Vec<Arg>,
    seconds: u64,
) -> Tool {
    let command =
        CommandSpec::new(program, args, root, Duration::from_secs(seconds)).with_env(vec![
            ("DOTNET_CLI_UI_LANGUAGE".into(), "en-US".into()),
            ("DOTNET_CLI_TELEMETRY_OPTOUT".into(), "1".into()),
            (
                "DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE".into(),
                "true".into(),
            ),
        ]);
    Tool {
        name: name.into(),
        kind,
        command,
    }
}

pub(super) fn detect(project: &Project, host: &Host) -> Toolchain {
    let Some(sdk) = program(host, "dotnet") else {
        return Toolchain::default();
    };
    let Some(graph) = Graph::load(project) else {
        return Toolchain::default();
    };
    let root = &project.root;
    let mut tools = Vec::new();
    let formatter = local(root, "csharpier");
    let configured = formatter.is_some()
        || ancestors(root).any(|dir| {
            ["", ".json", ".yaml", ".yml"]
                .iter()
                .any(|ext| dir.join(format!(".csharpierrc{ext}")).is_file())
        });
    if configured
        && let Some(mut format) = external(
            root,
            host,
            &sdk,
            "csharpier",
            formatter.as_ref(),
            CheckKind::Format,
        )
    {
        if !formatter.is_some_and(|tool| tool.version.starts_with("0.")) {
            format.command.args.push(literal("format"));
        }
        format.command.args.push(Arg::Targets);
        tools.push(format);
    }
    tools.push(build(root, &sdk, &graph.owner.path));
    if !graph.tests().is_empty() {
        tools.push(tool(
            root,
            CheckKind::Test,
            "dotnet test",
            &sdk,
            vec![literal("test"), literal("--no-restore")],
            180,
        ));
    }
    if let Some(mut mutation) = external(
        root,
        host,
        &sdk,
        "dotnet-stryker",
        local(root, "dotnet-stryker").as_ref(),
        CheckKind::Mutation,
    ) {
        if let Some(config) = nearest(root, "stryker-config.json") {
            mutation
                .command
                .args
                .extend([literal("--config-file"), literal(config.to_string_lossy())]);
        }
        mutation.command.args.extend([
            literal("--skip-version-check"),
            literal("--reporter"),
            literal("json"),
        ]);
        tools.push(mutation);
    }
    Toolchain::new(tools)
}

fn external(
    root: &Path,
    host: &Host,
    sdk: &str,
    name: &str,
    local: Option<&LocalTool>,
    kind: CheckKind,
) -> Option<Tool> {
    let (program, args) = if let Some(local) = local {
        (
            sdk.to_owned(),
            vec![literal("tool"), literal("run"), literal(&local.command)],
        )
    } else {
        (program(host, name)?, vec![])
    };
    Some(tool(
        root,
        kind,
        name,
        &program,
        args,
        if kind == CheckKind::Format { 15 } else { 480 },
    ))
}

pub(super) fn report(root: &Path, suffix: &str) -> Option<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(project_cache_dir(root).ok()?.join(format!(
        "csharp-{}-{stamp}-{id}.{suffix}",
        std::process::id()
    )))
}

fn build(root: &Path, sdk: &str, path: &Path) -> Tool {
    let mut args = vec![
        literal("build"),
        literal(path.to_string_lossy()),
        literal("--no-restore"),
        literal("--nologo"),
        literal("-p:GenerateFullPaths=true"),
    ];
    if let Some(log) = report(root, "sarif") {
        // Escape the comma so MSBuild passes the SARIF version to csc as part of ErrorLog.
        args.push(literal(format!(
            "-p:ErrorLog={}%2Cversion=2.1",
            log.display()
        )));
    }
    tool(root, CheckKind::Lint, "dotnet build", sdk, args, 60)
}

pub(super) fn builds(project: &Project, tool: &Tool) -> Vec<Tool> {
    let mut commands = vec![tool.clone()];
    if let Some(graph) = Graph::load(project) {
        commands.extend(
            graph
                .dependents()
                .take(4)
                .map(|p| build(&project.root, &tool.command.program, &p.path)),
        );
    }
    commands
}

pub(super) fn report_path(tool: &Tool) -> Option<PathBuf> {
    let args = tool.command.expand_args(&[]);
    let path = match tool.kind {
        CheckKind::Lint => args
            .iter()
            .find_map(|a| a.strip_prefix("-p:ErrorLog="))?
            .strip_suffix("%2Cversion=2.1")?,
        CheckKind::Test => {
            let dir = &args.windows(2).find(|w| w[0] == "--results-directory")?[1];
            let name = args
                .iter()
                .find_map(|a| a.strip_prefix("trx;LogFileName="))?;
            return Some(Path::new(dir).join(name));
        }
        CheckKind::Mutation => &args.windows(2).find(|w| w[0] == "--output")?[1],
        _ => return None,
    };
    Some(PathBuf::from(path))
}

pub(super) fn cleanup(root: &Path, tool: &Tool) {
    if let Some(path) = report_path(tool)
        && path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("csharp-"))
        && let Ok(cache) = project_cache_dir(root)
        && path.parent() == Some(cache.as_path())
    {
        if tool.kind == CheckKind::Mutation {
            let _ = std::fs::remove_dir_all(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
}
