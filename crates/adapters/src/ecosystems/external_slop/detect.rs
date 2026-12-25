//! Local binary and configuration discovery for `pyscn` and `polyscan`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::slop::{ExternalSlopConfig, ExternalSlopEngine};
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, MissingTool, Tool};

use crate::ecosystems::python::detect::env::{exe_names, is_executable, search_dirs};

/// Tool name for `pyscn`.
pub const PYSCN: &str = "pyscn";
/// Tool name for `polyscan`.
pub const POLYSCAN: &str = "polyscan";

const EXTERNAL_SLOP_TIMEOUT: Duration = Duration::from_secs(60);

/// Detected external sloppiness tools and any missing-tool hints for one project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetectedExternal {
    pub tools: Vec<Tool>,
    pub missing: Vec<MissingTool>,
}

/// Detects external sloppiness analyzers for `project` using only local binaries.
pub fn detect(
    project: &Project,
    config: &ExternalSlopConfig,
    path_dirs: &[PathBuf],
    uv_env: Option<&Path>,
) -> DetectedExternal {
    let mut out = DetectedExternal::default();
    let Some(engine) = ExternalSlopEngine::for_ecosystem(project.ecosystem) else {
        return out;
    };
    if !config.allows(engine) {
        return out;
    }
    let configured = is_configured(&project.root, engine);
    if !configured && !config.explicitly_requested(engine) {
        return out;
    }
    match find_binary(project, engine, path_dirs, uv_env) {
        Some(program) => out.tools.push(build_tool(engine, &program, &project.root)),
        None => out.missing.push(missing_tool(engine)),
    }
    out
}

fn is_configured(root: &Path, engine: ExternalSlopEngine) -> bool {
    match engine {
        ExternalSlopEngine::Pyscn => {
            root.join(".pyscn.toml").is_file()
                || root.join("pyscn.toml").is_file()
                || pyproject_has_pyscn(root)
        }
        ExternalSlopEngine::Polyscan => {
            root.join("polyscan.toml").is_file() || root.join(".polyscan.toml").is_file()
        }
    }
}

fn pyproject_has_pyscn(root: &Path) -> bool {
    let Ok(text) = fs::read_to_string(root.join("pyproject.toml")) else {
        return false;
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return false;
    };
    doc.get("tool")
        .and_then(|tool| tool.as_table_like())
        .and_then(|tool| tool.get("pyscn"))
        .is_some_and(|pyscn| pyscn.as_table_like().is_some())
}

fn find_binary(
    project: &Project,
    engine: ExternalSlopEngine,
    path_dirs: &[PathBuf],
    uv_env: Option<&Path>,
) -> Option<PathBuf> {
    match engine {
        ExternalSlopEngine::Pyscn => find_python_venv_binary(&project.root, PYSCN, uv_env)
            .or_else(|| find_on_path(path_dirs, PYSCN)),
        ExternalSlopEngine::Polyscan => {
            let local = (project.ecosystem == Ecosystem::Node)
                .then(|| find_node_bin(&project.root, POLYSCAN))
                .flatten();
            local.or_else(|| find_on_path(path_dirs, POLYSCAN))
        }
    }
}

fn find_python_venv_binary(root: &Path, exe: &str, uv_env: Option<&Path>) -> Option<PathBuf> {
    if let Some(explicit) = uv_env {
        let venv = root.join(explicit);
        if venv.join("pyvenv.cfg").is_file()
            && let Some(bin) = venv_exe(&venv, exe)
        {
            return Some(bin);
        }
    }
    for dir in search_dirs(root) {
        for name in [".venv", "venv"] {
            let venv = dir.join(name);
            if venv.join("pyvenv.cfg").is_file()
                && let Some(bin) = venv_exe(&venv, exe)
            {
                return Some(bin);
            }
        }
    }
    None
}

fn venv_exe(venv: &Path, exe: &str) -> Option<PathBuf> {
    ["bin", "Scripts"]
        .iter()
        .flat_map(|sub| {
            exe_names(exe, cfg!(windows))
                .into_iter()
                .map(move |name| venv.join(sub).join(name))
        })
        .find(|path| is_executable(path))
}

fn find_node_bin(root: &Path, exe: &str) -> Option<PathBuf> {
    let names = node_exe_names(exe, cfg!(windows));
    for dir in node_search_dirs(root) {
        let bin_dir = dir.join("node_modules").join(".bin");
        if let Some(found) = names
            .iter()
            .map(|name| bin_dir.join(name))
            .find(|path| is_executable(path))
        {
            return Some(found);
        }
    }
    None
}

fn find_on_path(path_dirs: &[PathBuf], exe: &str) -> Option<PathBuf> {
    let names = exe_names(exe, cfg!(windows));
    path_dirs
        .iter()
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| is_executable(path))
}

fn node_search_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for dir in root.ancestors() {
        dirs.push(dir.to_path_buf());
        if dir.join(".git").exists()
            || dir.join("pnpm-workspace.yaml").is_file()
            || fs::read_to_string(dir.join("package.json"))
                .is_ok_and(|text| text.contains("\"workspaces\""))
        {
            return dirs;
        }
    }
    vec![root.to_path_buf()]
}

fn node_exe_names(exe: &str, windows: bool) -> Vec<String> {
    if windows {
        ["cmd", "exe", "bat"]
            .iter()
            .map(|ext| format!("{exe}.{ext}"))
            .collect()
    } else {
        vec![exe.to_owned()]
    }
}

fn build_tool(engine: ExternalSlopEngine, program: &Path, root: &Path) -> Tool {
    let args = match engine {
        ExternalSlopEngine::Pyscn => vec![
            Arg::Literal("analyze".into()),
            Arg::Literal("--json".into()),
            Arg::Literal("--output".into()),
            Arg::Literal("-".into()),
            Arg::Targets,
        ],
        ExternalSlopEngine::Polyscan => {
            let mut args = vec![
                Arg::Literal("analyze".into()),
                Arg::Literal("--format".into()),
                Arg::Literal("json".into()),
            ];
            let has_hidden = root.join(".polyscan.toml").is_file();
            let has_visible = root.join("polyscan.toml").is_file();
            if has_visible && !has_hidden {
                args.push(Arg::Literal("--config".into()));
                args.push(Arg::Literal("polyscan.toml".into()));
            }
            args.push(Arg::Targets);
            args
        }
    };
    Tool {
        name: engine.name().into(),
        kind: CheckKind::Slop,
        command: CommandSpec::new(program.to_string_lossy(), args, root, EXTERNAL_SLOP_TIMEOUT),
    }
}

fn missing_tool(engine: ExternalSlopEngine) -> MissingTool {
    match engine {
        ExternalSlopEngine::Pyscn => MissingTool::new(
            PYSCN,
            CheckKind::Slop,
            "install pyscn (e.g. `uv tool install pyscn` or `pip install pyscn`)",
        ),
        ExternalSlopEngine::Polyscan => MissingTool::new(
            POLYSCAN,
            CheckKind::Slop,
            "install polyscan and ensure it is on PATH",
        ),
    }
}
