//! Python toolchain detection.
//!
//! The project root is the directory of the nearest `pyproject.toml`. Tools are found in the
//! project's environment (see [`env`]) and configured by `pyproject.toml`, `setup.cfg`,
//! `tox.ini`, and the tools' own files (see [`config`]). All commands run in the project root; the
//! commands below are shown without their environment prefix (`<venv>/bin/` or `poetry run`).
//!
//! | Check        | Tool          | Command                                                         | Timeout |
//! |--------------|---------------|-----------------------------------------------------------------|---------|
//! | format       | `ruff`        | `ruff format --force-exclude {files}`                           | 30 s    |
//! | format       | `black`       | `black {files}` (only without ruff; needs `[tool.black]` or a declared dependency) | 30 s |
//! | lint         | `ruff`        | `ruff check --output-format json --force-exclude --no-fix {files}` | 30 s |
//! | typecheck    | `ty`          | `ty check --output-format concise --no-progress --color never --force-exclude {edit-files}` (preferred over `mypy`) | 60 s |
//! | typecheck    | `mypy`        | `mypy [-O json] --show-column-numbers --show-error-codes --no-error-summary --no-color-output {files}` (see below) | 120 s |
//! | architecture | `lint-imports`| `lint-imports` (project-wide; `PYTHONPATH=src` in the src layout) | 60 s  |
//! | unused       | `unref`       | `unref --config pyproject.toml --output-format concise` (preferred) | 60 s |
//! | unused       | `vulture`     | `vulture` (configured paths)                                    | 60 s    |
//! | test         | `pytest`      | `pytest [--testmon --ignore-glob=<heavy>...] [-m "not (<heavy markers>)"] -rfE --tb=short -q --color=no --rootdir=. {tests}` | 300 s |
//! | mutation     | `mutmut`      | `mutmut run {globs}` (mutmut 3 only)                            | 480 s   |
//!
//! `-O json` is used only when the installed mypy is known to be 1.11 or newer (read from the
//! virtual environment); otherwise the text output is parsed. mypy checks the whole project, so an
//! edit's importers are covered: without `files`/`packages`/`modules` in its own configuration it
//! gets the top-level packages (`src/<pkg>`, or the root packages of the flat layout) before the
//! changed files outside them; with them it gets no arguments at all and checks what the project says. mypy runs when it is available and
//! configured (`[tool.mypy]`, `mypy.ini`, `.mypy.ini`, `setup.cfg [mypy]`, `tox.ini [mypy]`) or a
//! declared dependency. import-linter needs its own configuration. With `pytest-testmon`
//! installed, pytest runs with `--testmon` and no file arguments, so testmon picks the tests.
//! Light tests only: `-m` deselects the heavy markers (`integration`, `e2e`, `slow`) the project
//! registers (see [`markers`]), and under testmon `--ignore-glob` skips heavy paths (see
//! [`select::heavy_ignores`]).
//!
//! Tools the project configures or implies but the environment lacks become [`MissingTool`]s:
//! mutmut when pytest is available, and ruff, mypy, import-linter, Unref, or Vulture when configured. The hint
//! matches the package manager (`uv add --dev`, `poetry add --group dev`, `pip install`).

pub mod config;
pub mod env;
pub mod markers;

use std::path::Path;
use std::time::Duration;

use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, MissingTool, Tool, Toolchain};

use crate::ecosystems::python::{layout, select};
use config::{Config, MypyConfig};
use env::{Env, Invocation, Manager, ToolRef};

/// Name of the `ruff format` tool.
pub const RUFF_FORMAT: &str = "ruff-format";
/// Name of the `black` tool.
pub const BLACK: &str = "black";
/// Name of the `ruff check` tool.
pub const RUFF: &str = "ruff";
/// Name of the Astral `ty` tool.
pub const TY: &str = "ty";
/// Name of the mypy tool.
pub const MYPY: &str = "mypy";
/// Name of the import-linter tool.
pub const IMPORT_LINTER: &str = "import-linter";
/// Name of the Unref tool.
pub const UNREF: &str = "unref";
/// Name of the Vulture tool.
pub const VULTURE: &str = "vulture";
/// Name of the pytest tool.
pub const PYTEST: &str = "pytest";
/// Name of the mutmut tool.
pub const MUTMUT: &str = "mutmut";

const RUFF_REF: ToolRef = ToolRef {
    exe: "ruff",
    package: "ruff",
};
const BLACK_REF: ToolRef = ToolRef {
    exe: "black",
    package: "black",
};
const TY_REF: ToolRef = ToolRef {
    exe: TY,
    package: TY,
};
const MYPY_REF: ToolRef = ToolRef {
    exe: "mypy",
    package: "mypy",
};
const IMPORT_LINTER_REF: ToolRef = ToolRef {
    exe: "lint-imports",
    package: "import-linter",
};
const UNREF_REF: ToolRef = ToolRef {
    exe: UNREF,
    package: UNREF,
};
const VULTURE_REF: ToolRef = ToolRef {
    exe: VULTURE,
    package: VULTURE,
};
const PYTEST_REF: ToolRef = ToolRef {
    exe: "pytest",
    package: "pytest",
};
const MUTMUT_REF: ToolRef = ToolRef {
    exe: "mutmut",
    package: "mutmut",
};

const FORMAT_TIMEOUT: Duration = Duration::from_secs(30);
const LINT_TIMEOUT: Duration = Duration::from_secs(30);
const TY_TIMEOUT: Duration = Duration::from_secs(60);
const MYPY_TIMEOUT: Duration = Duration::from_secs(120);
const IMPORT_LINTER_TIMEOUT: Duration = Duration::from_secs(60);
const UNUSED_TIMEOUT: Duration = Duration::from_secs(60);
const PYTEST_TIMEOUT: Duration = Duration::from_secs(300);
const MUTMUT_TIMEOUT: Duration = Duration::from_secs(480);

/// The first mypy version with `-O json`.
const MYPY_JSON: (u32, u32) = (1, 11);
/// mutmut major versions below this are not supported.
const MUTMUT_MIN_MAJOR: u32 = 3;

/// Everything detected about one project: its environment and configuration.
#[derive(Debug, Clone)]
pub struct Setup {
    /// Where tools run.
    pub env: Env,
    /// What the project configures.
    pub config: Config,
}

impl Setup {
    /// Detects the setup of the project at `root`, using the process's `PATH`.
    pub fn load(root: &Path) -> Self {
        let path_dirs = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let uv_env = uv_environment(std::env::var_os("UV_PROJECT_ENVIRONMENT"));
        Self::with_env(root, path_dirs, uv_env)
    }

    /// Detects the setup with an explicit `PATH` and `$UV_PROJECT_ENVIRONMENT`.
    pub fn with_env(
        root: &Path,
        path_dirs: Vec<std::path::PathBuf>,
        uv_env: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            env: Env::resolve(root, path_dirs, uv_env),
            config: Config::load(root),
        }
    }

    /// Detects the setup with an explicit `PATH`.
    pub fn with_path(root: &Path, path_dirs: Vec<std::path::PathBuf>) -> Self {
        Self::with_env(root, path_dirs, None)
    }

    /// Whether pytest runs through `pytest-testmon`.
    pub fn testmon(&self) -> bool {
        self.env.tool(PYTEST_REF).is_some() && self.env.has_package("pytest-testmon")
    }
}

/// `$UV_PROJECT_ENVIRONMENT` as a path; an empty value counts as unset.
fn uv_environment(value: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    value
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
}

fn spec(
    inv: Invocation,
    args: &[&str],
    tail: Vec<Arg>,
    root: &Path,
    timeout: Duration,
) -> CommandSpec {
    let mut all: Vec<Arg> = inv.args.into_iter().map(Arg::Literal).collect();
    all.extend(args.iter().map(|a| Arg::Literal((*a).to_string())));
    all.extend(tail);
    CommandSpec::new(inv.program, all, root, timeout).with_env(inv.env)
}

fn tool(name: &str, kind: CheckKind, command: CommandSpec) -> Tool {
    Tool {
        name: name.into(),
        kind,
        command,
    }
}

/// Builds the toolchain of the project at `root`.
pub fn toolchain(setup: &Setup, root: &Path) -> Toolchain {
    let Setup { env, config } = setup;
    let mut tools = Vec::new();
    let mut missing = Vec::new();
    detect_style(setup, root, &mut tools, &mut missing);
    detect_typechecker(env, config, root, env.manager(), &mut tools, &mut missing);
    detect_architecture(setup, root, &mut tools, &mut missing);
    detect_unused(setup, root, &mut tools, &mut missing);
    detect_runtime(setup, root, &mut tools, &mut missing);
    Toolchain::new(tools).with_missing(missing)
}

fn detect_style(setup: &Setup, root: &Path, tools: &mut Vec<Tool>, missing: &mut Vec<MissingTool>) {
    let Setup { env, config } = setup;
    let manager = env.manager();
    let targets = || vec![Arg::Targets];
    // Format and lint.
    let ruff = env.tool(RUFF_REF);
    if let Some(inv) = ruff.clone() {
        tools.push(tool(
            RUFF_FORMAT,
            CheckKind::Format,
            spec(
                inv.clone(),
                &["format", "--force-exclude"],
                targets(),
                root,
                FORMAT_TIMEOUT,
            ),
        ));
        tools.push(tool(
            RUFF,
            CheckKind::Lint,
            spec(
                inv,
                &[
                    "check",
                    "--output-format",
                    "json",
                    "--force-exclude",
                    "--no-fix",
                ],
                targets(),
                root,
                LINT_TIMEOUT,
            ),
        ));
    } else {
        if config.ruff_configured() {
            missing.push(missing_tool("ruff", CheckKind::Lint, manager));
        }
        let black = env
            .tool(BLACK_REF)
            .filter(|_| config.black_configured() || config.declares("black"));
        if let Some(inv) = black {
            tools.push(tool(
                BLACK,
                CheckKind::Format,
                spec(inv, &[], targets(), root, FORMAT_TIMEOUT),
            ));
        }
    }
}

fn detect_architecture(
    setup: &Setup,
    root: &Path,
    tools: &mut Vec<Tool>,
    missing: &mut Vec<MissingTool>,
) {
    let Setup { env, config } = setup;
    let manager = env.manager();
    // Architecture.
    if config.importlinter_configured() {
        match env.tool(IMPORT_LINTER_REF) {
            Some(inv) => {
                let inv = if layout::has_src_layout(root) {
                    inv.with_env("PYTHONPATH", "src")
                } else {
                    inv
                };
                tools.push(tool(
                    IMPORT_LINTER,
                    CheckKind::Architecture,
                    spec(inv, &[], vec![], root, IMPORT_LINTER_TIMEOUT),
                ));
            }
            None => missing.push(missing_tool(
                "import-linter",
                CheckKind::Architecture,
                manager,
            )),
        }
    }
}

fn detect_unused(
    setup: &Setup,
    root: &Path,
    tools: &mut Vec<Tool>,
    missing: &mut Vec<MissingTool>,
) {
    let Setup { env, config } = setup;
    let manager = env.manager();
    // Choose one whole-project analyzer. Configured Vulture can cover a missing Unref.
    for (configured, analyzer, args) in [
        (
            config.unref_configured(),
            UNREF_REF,
            &["--config", "pyproject.toml", "--output-format", "concise"][..],
        ),
        (config.vulture_configured(), VULTURE_REF, &[][..]),
    ] {
        if !configured {
            continue;
        }
        match env.tool(analyzer) {
            Some(inv) => {
                tools.push(tool(
                    analyzer.exe,
                    CheckKind::Unused,
                    spec(inv, args, vec![], root, UNUSED_TIMEOUT),
                ));
                break;
            }
            None => missing.push(missing_tool(analyzer.package, CheckKind::Unused, manager)),
        }
    }
}

fn detect_runtime(
    setup: &Setup,
    root: &Path,
    tools: &mut Vec<Tool>,
    missing: &mut Vec<MissingTool>,
) {
    let Setup { env, config } = setup;
    let manager = env.manager();
    let targets = || vec![Arg::Targets];
    // Tests and mutation testing.
    let pytest = env.tool(PYTEST_REF);
    if let Some(inv) = pytest.clone() {
        let mut args = Vec::new();
        let mut tail = Vec::new();
        if setup.testmon() {
            args.push("--testmon".to_string());
            // testmon picks the tests itself, so heavy ones are ignored by path.
            args.extend(select::heavy_ignores(root));
        } else {
            tail = targets();
        }
        if let Some(expression) = config.heavy_marker_expression() {
            args.extend(["-m".to_string(), expression]);
        }
        args.extend(["-rfE", "--tb=short", "-q", "--color=no", "--rootdir=."].map(String::from));
        tools.push(tool(
            PYTEST,
            CheckKind::Test,
            spec(
                inv,
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
                tail,
                root,
                PYTEST_TIMEOUT,
            ),
        ));
    }
    let too_old = env
        .version("mutmut")
        .is_some_and(|(major, _)| major < MUTMUT_MIN_MAJOR);
    match env.tool(MUTMUT_REF) {
        Some(inv) if !too_old => tools.push(tool(
            MUTMUT,
            CheckKind::Mutation,
            spec(inv, &["run"], targets(), root, MUTMUT_TIMEOUT),
        )),
        Some(_) => missing.push(MissingTool::new(
            "mutmut",
            CheckKind::Mutation,
            format!(
                "mutmut {MUTMUT_MIN_MAJOR} or newer is required; upgrade with `{}`",
                manager.install_hint("'mutmut>=3'")
            ),
        )),
        None if pytest.is_some() => {
            missing.push(missing_tool("mutmut", CheckKind::Mutation, manager));
        }
        None => {}
    }
}

fn detect_typechecker(
    env: &Env,
    config: &Config,
    root: &Path,
    manager: Manager,
    tools: &mut Vec<Tool>,
    missing: &mut Vec<MissingTool>,
) {
    // Prefer ty over mypy when both are configured. Configured mypy can cover a missing ty.
    if config.ty_configured() {
        match env.tool(TY_REF) {
            Some(inv) => {
                tools.push(ty_tool(inv, root));
                return;
            }
            None => missing.push(missing_tool(TY, CheckKind::Typecheck, manager)),
        }
    }
    match (env.tool(MYPY_REF), config.mypy()) {
        (Some(inv), configured) if configured.is_some() || config.declares("mypy") => {
            tools.push(mypy_tool(env, config, inv, configured, root));
        }
        (None, Some(_)) => missing.push(missing_tool("mypy", CheckKind::Typecheck, manager)),
        _ => {}
    }
}

fn ty_tool(inv: Invocation, root: &Path) -> Tool {
    tool(
        TY,
        CheckKind::Typecheck,
        spec(
            inv,
            &[
                "check",
                "--output-format",
                "concise",
                "--no-progress",
                "--color",
                "never",
                "--force-exclude",
            ],
            vec![Arg::EditTargets],
            root,
            TY_TIMEOUT,
        ),
    )
}

fn mypy_tool(
    env: &Env,
    config: &Config,
    inv: Invocation,
    configured: Option<MypyConfig>,
    root: &Path,
) -> Tool {
    let json = env.version("mypy").is_some_and(|v| v >= MYPY_JSON);
    let mut args = Vec::new();
    if json {
        args.extend(["-O", "json"]);
    }
    args.extend([
        "--show-column-numbers",
        "--show-error-codes",
        "--no-error-summary",
        "--no-color-output",
    ]);
    if configured == Some(MypyConfig::ToxIni) {
        args.extend(["--config-file", "tox.ini"]);
    }
    // The whole project, not just the changed files: an edit breaks its importers, which
    // mypy only reports when it checks them. Its incremental cache keeps that fast.
    // Configured `files`/`packages`/`modules` win: no arguments make mypy use them.
    let mut tail = Vec::new();
    if !config.mypy_names_targets() {
        let packages: Vec<String> = layout::top_level_packages(root)
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        tail.extend(packages.iter().cloned().map(Arg::Literal));
        // A file inside a package is checked with it; mypy rejects it given twice.
        tail.push(Arg::TargetsOutside(packages));
    }
    tool(
        MYPY,
        CheckKind::Typecheck,
        spec(inv, &args, tail, root, MYPY_TIMEOUT),
    )
}

fn missing_tool(package: &str, kind: CheckKind, manager: Manager) -> MissingTool {
    MissingTool::new(package, kind, manager.install_hint(package))
}

// Unix only: the fake tools are files with an execute bit named without an extension.
#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {

    use crate::ecosystems::python::fixture::Scratch;

    use super::*;

    /// A project with a venv holding `tools` (and `site` dist-infos), plus `files`.
    fn project(
        name: &str,
        tools: &[&str],
        dists: &[&str],
        files: &[(&str, &str)],
    ) -> (Scratch, Toolchain) {
        let s = Scratch::new(name);
        s.write(".venv/pyvenv.cfg", "");
        for t in tools {
            s.executable(&format!(".venv/bin/{t}"));
        }
        for d in dists {
            s.write(
                &format!(".venv/lib/python3.12/site-packages/{d}.dist-info/METADATA"),
                "",
            );
        }
        for (f, text) in files {
            s.write(f, text);
        }
        let tc = toolchain(&Setup::with_path(s.root(), vec![]), s.root());
        (s, tc)
    }

    #[test]
    fn empty_uv_project_environment_is_unset() {
        assert_eq!(uv_environment(None), None);
        assert_eq!(uv_environment(Some("".into())), None);
        assert_eq!(
            uv_environment(Some("/envs/x".into())),
            Some("/envs/x".into())
        );
    }

    fn names(tc: &Toolchain) -> Vec<&str> {
        tc.tools().iter().map(|t| t.name.as_str()).collect()
    }

    fn argv(tc: &Toolchain, name: &str, targets: &[&str]) -> (String, Vec<String>) {
        let t = tc.tools().iter().find(|t| t.name == name).unwrap();
        let targets: Vec<String> = targets.iter().map(|s| (*s).to_string()).collect();
        (t.command.program.clone(), t.command.expand_args(&targets))
    }

    const BOTH_UNUSED_TOOLS: &str =
        "[tool.unref]\nexclude = ['generated']\n[tool.vulture]\npaths = ['src']\n";

    #[test]
    fn unref_takes_precedence_without_scheduling_vulture() {
        let (scratch, tc) = project(
            "unref-preferred",
            &["unref", "vulture"],
            &[],
            &[("pyproject.toml", BOTH_UNUSED_TOOLS)],
        );
        let tools: Vec<_> = tc.of_kind(CheckKind::Unused).collect();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "unref");
        assert_eq!(tools[0].command.cwd, scratch.root());
        assert_eq!(tools[0].command.timeout, Duration::from_secs(60));
        let (program, args) = argv(&tc, "unref", &["only_changed.py"]);
        assert_eq!(Path::new(&program), scratch.root().join(".venv/bin/unref"));
        assert_eq!(
            args,
            ["--config", "pyproject.toml", "--output-format", "concise"]
        );
        assert!(tc.missing().is_empty());
    }

    #[test]
    fn a_declared_unref_dependency_opts_in_without_configuration() {
        let (_, tc) = project(
            "unref-dependency",
            &["unref"],
            &[],
            &[(
                "pyproject.toml",
                "[dependency-groups]\ndev = ['unref>=0.3.2']\n",
            )],
        );
        assert_eq!(
            tc.of_kind(CheckKind::Unused)
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["unref"]
        );
        assert!(tc.missing().is_empty());
    }

    #[test]
    fn an_unconfigured_unref_does_not_replace_vulture() {
        let (_, tc) = project(
            "unref-unconfigured",
            &["unref", "vulture"],
            &[],
            &[("pyproject.toml", "[tool.vulture]\npaths = ['src']\n")],
        );
        assert_eq!(
            tc.of_kind(CheckKind::Unused)
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["vulture"]
        );
    }

    #[test]
    fn a_missing_unref_falls_back_to_configured_vulture_and_reports_the_missing_tool() {
        let (_, tc) = project(
            "unref-missing",
            &["vulture"],
            &[],
            &[("pyproject.toml", BOTH_UNUSED_TOOLS), ("uv.lock", "")],
        );
        assert_eq!(
            tc.of_kind(CheckKind::Unused)
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["vulture"]
        );
        assert_eq!(
            tc.missing(),
            [MissingTool::new(
                "unref",
                CheckKind::Unused,
                "uv add --dev unref"
            )]
        );
    }

    #[test]
    fn vulture_uses_configured_paths_and_the_project_environment() {
        let (scratch, tc) = project(
            "vulture-configured",
            &["vulture"],
            &[],
            &[(
                "pyproject.toml",
                "[tool.vulture]\npaths = ['src', 'whitelist.py']\n",
            )],
        );
        let t = tc.of_kind(CheckKind::Unused).next().unwrap();
        assert_eq!(t.name, "vulture");
        assert_eq!(t.command.cwd, scratch.root());
        assert_eq!(t.command.timeout, Duration::from_secs(60));
        let (program, args) = argv(&tc, "vulture", &["only_changed.py"]);
        assert_eq!(
            Path::new(&program),
            scratch.root().join(".venv/bin/vulture")
        );
        assert!(args.is_empty());
        assert!(tc.missing().is_empty());
    }

    #[test]
    fn vulture_on_path_without_project_configuration_is_ignored() {
        let scratch = Scratch::new("vulture-unconfigured");
        scratch.write("pyproject.toml", "[project]\nname = 'vulture'\n");
        scratch.executable("bin/vulture");
        let setup = Setup::with_path(scratch.root(), vec![scratch.root().join("bin")]);
        let tc = toolchain(&setup, scratch.root());
        assert!(tc.of_kind(CheckKind::Unused).next().is_none());
        assert!(tc.missing().is_empty());
    }

    #[test]
    fn vulture_missing_from_the_configured_environment_is_a_notice() {
        let (_, tc) = project(
            "vulture-missing",
            &[],
            &[],
            &[
                ("pyproject.toml", "[tool.vulture]\npaths = ['src']\n"),
                ("uv.lock", ""),
            ],
        );
        assert!(tc.of_kind(CheckKind::Unused).next().is_none());
        assert_eq!(
            tc.missing(),
            [MissingTool::new(
                "vulture",
                CheckKind::Unused,
                "uv add --dev vulture"
            )]
        );
    }

    #[test]
    fn full_toolchain_in_a_src_layout_venv() {
        let (s, tc) = project(
            "tc-full",
            &["ruff", "mypy", "lint-imports", "pytest", "mutmut"],
            &["mypy-1.11.2", "mutmut-3.8.1"],
            &[
                (
                    "pyproject.toml",
                    "[tool.mypy]\nstrict = true\n[tool.importlinter]\nroot_package = \"shop\"\n",
                ),
                ("src/shop/__init__.py", ""),
            ],
        );
        assert_eq!(
            names(&tc),
            [
                "ruff-format",
                "ruff",
                "mypy",
                "import-linter",
                "pytest",
                "mutmut"
            ]
        );
        assert!(tc.missing().is_empty());
        let bin = |t: &str| {
            s.root()
                .join(".venv/bin")
                .join(t)
                .to_string_lossy()
                .into_owned()
        };

        assert_eq!(
            argv(&tc, "ruff-format", &["a.py"]),
            (
                bin("ruff"),
                ["format", "--force-exclude", "a.py"]
                    .map(String::from)
                    .to_vec()
            )
        );
        assert_eq!(
            argv(&tc, "ruff", &["a.py"]).1,
            [
                "check",
                "--output-format",
                "json",
                "--force-exclude",
                "--no-fix",
                "a.py"
            ]
        );
        assert_eq!(
            argv(&tc, "mypy", &["a.py"]).1,
            [
                "-O",
                "json",
                "--show-column-numbers",
                "--show-error-codes",
                "--no-error-summary",
                "--no-color-output",
                "src/shop",
                "a.py"
            ]
        );
        // The src layout needs src on the import path for import-linter.
        let (program, args) = argv(&tc, "import-linter", &["a.py"]);
        assert_eq!(program, bin("lint-imports"));
        assert!(args.is_empty());
        let spec = &tc
            .tools()
            .iter()
            .find(|t| t.name == "import-linter")
            .unwrap()
            .command;
        assert_eq!(spec.env, [("PYTHONPATH".to_string(), "src".to_string())]);
        assert_eq!(
            argv(&tc, "pytest", &["tests/test_a.py"]).1,
            [
                "-rfE",
                "--tb=short",
                "-q",
                "--color=no",
                "--rootdir=.",
                "tests/test_a.py"
            ]
        );
        assert_eq!(
            argv(&tc, "mutmut", &["shop.a.x[_ǁ]*"]).1,
            ["run", "shop.a.x[_ǁ]*"]
        );
        let timeouts: Vec<u64> = tc
            .tools()
            .iter()
            .map(|t| t.command.timeout.as_secs())
            .collect();
        assert_eq!(timeouts, [30, 30, 120, 60, 300, 480]);
        assert!(tc.tools().iter().all(|t| t.command.cwd == s.root()));
    }

    #[test]
    fn flat_layout_runs_import_linter_directly() {
        let (_s, tc) = project(
            "tc-flat",
            &["lint-imports"],
            &[],
            &[
                (
                    "pyproject.toml",
                    "[tool.importlinter]\nroot_package = \"shop\"\n",
                ),
                ("shop/__init__.py", ""),
            ],
        );
        assert!(argv(&tc, "import-linter", &[]).0.ends_with("/lint-imports"));
    }

    #[test]
    fn black_only_when_there_is_no_ruff_and_it_is_configured_or_declared() {
        let (_s, tc) = project(
            "tc-black",
            &["black"],
            &[],
            &[("pyproject.toml", "[tool.black]\n")],
        );
        assert_eq!(names(&tc), ["black"]);
        assert_eq!(argv(&tc, "black", &["a.py"]).1, ["a.py"]);
        let (_s, tc) = project(
            "tc-black-dep",
            &["black"],
            &[],
            &[("pyproject.toml", "[dependency-groups]\ndev = [\"black\"]\n")],
        );
        assert_eq!(names(&tc), ["black"]);
        // Installed but neither configured nor declared: not the project's tool.
        let (_s, tc) = project("tc-black-stray", &["black"], &[], &[("pyproject.toml", "")]);
        assert!(tc.tools().is_empty());
        // Ruff wins over black.
        let (_s, tc) = project(
            "tc-ruff-wins",
            &["black", "ruff"],
            &[],
            &[("pyproject.toml", "[tool.black]\n")],
        );
        assert_eq!(names(&tc), ["ruff-format", "ruff"]);
    }

    #[test]
    fn mypy_needs_configuration_or_a_declaration() {
        let (_s, tc) = project("tc-mypy-none", &["mypy"], &[], &[("pyproject.toml", "")]);
        assert!(tc.tools().is_empty());
        let (_s, tc) = project(
            "tc-mypy-dep",
            &["mypy"],
            &[],
            &[(
                "pyproject.toml",
                "[project.optional-dependencies]\ndev = [\"mypy>=1\"]\n",
            )],
        );
        assert_eq!(names(&tc), ["mypy"]);
    }

    #[test]
    fn mypy_json_needs_a_known_new_version() {
        let cfg = [("pyproject.toml", "[tool.mypy]\n")];
        let (_s, tc) = project("tc-mypy-old", &["mypy"], &["mypy-1.10.1"], &cfg);
        assert_eq!(argv(&tc, "mypy", &[]).1[0], "--show-column-numbers");
        let (_s, tc) = project("tc-mypy-unknown", &["mypy"], &[], &cfg);
        assert_eq!(argv(&tc, "mypy", &[]).1[0], "--show-column-numbers");
        let (_s, tc) = project("tc-mypy-new", &["mypy"], &["mypy-2.4.1"], &cfg);
        assert_eq!(&argv(&tc, "mypy", &[]).1[..2], ["-O", "json"]);
    }

    #[test]
    fn mypy_checks_the_top_level_packages_then_the_changed_files() {
        let cfg =
            "[tool.mypy]\nstrict = true\n[[tool.mypy.overrides]]\nmodule = \"x\"\nfiles = 1\n";
        let (_s, tc) = project(
            "tc-mypy-src",
            &["mypy"],
            &[],
            &[
                ("pyproject.toml", cfg),
                ("src/shop/__init__.py", ""),
                ("src/other/a.py", ""),
            ],
        );
        let args = argv(&tc, "mypy", &["a.py", "src/shop/b.py", "src/other/c.py"]).1;
        assert_eq!(&args[args.len() - 3..], ["src/other", "src/shop", "a.py"]);
        let (_s, tc) = project(
            "tc-mypy-flat",
            &["mypy"],
            &[],
            &[("pyproject.toml", cfg), ("shop/__init__.py", "")],
        );
        let args = argv(&tc, "mypy", &["a.py", "shop/b.py"]).1;
        assert_eq!(&args[args.len() - 2..], ["shop", "a.py"]);
        // No package to find: just the changed files, as before.
        let (_s, tc) = project("tc-mypy-bare", &["mypy"], &[], &[("pyproject.toml", cfg)]);
        let args = argv(&tc, "mypy", &["a.py"]).1;
        assert_eq!(args.last().map(String::as_str), Some("a.py"));
        assert!(!args.contains(&"shop".to_string()));
    }

    #[test]
    fn mypy_with_configured_targets_takes_no_arguments() {
        let (_s, tc) = project(
            "tc-mypy-files",
            &["mypy"],
            &[],
            &[
                ("pyproject.toml", "[tool.mypy]\nfiles = [\"src\"]\n"),
                ("src/shop/__init__.py", ""),
            ],
        );
        let args = argv(&tc, "mypy", &["a.py"]).1;
        assert_eq!(
            args,
            [
                "--show-column-numbers",
                "--show-error-codes",
                "--no-error-summary",
                "--no-color-output"
            ]
        );
    }

    #[test]
    fn mypy_configured_only_in_tox_ini_gets_the_config_file() {
        let (_s, tc) = project(
            "tc-mypy-tox",
            &["mypy"],
            &[],
            &[("tox.ini", "[mypy]\nstrict = True\n")],
        );
        let args = argv(&tc, "mypy", &["a.py"]).1;
        assert!(args.windows(2).any(|w| w == ["--config-file", "tox.ini"]));
    }

    #[test]
    fn testmon_replaces_file_arguments() {
        let (s, tc) = project("tc-testmon", &["pytest"], &["pytest_testmon-2.3.0"], &[]);
        let expected: Vec<String> = ["--testmon".to_string()]
            .into_iter()
            .chain(select::heavy_ignores(s.root()))
            .chain(["-rfE", "--tb=short", "-q", "--color=no", "--rootdir=."].map(String::from))
            .collect();
        assert_eq!(argv(&tc, "pytest", &["tests/test_a.py"]).1, expected);
    }

    #[test]
    fn only_registered_heavy_markers_are_deselected() {
        let markers = "[tool.pytest.ini_options]\nmarkers = [\"slow: s\", \"e2e: e\", \"unit\"]\n";
        let (_s, tc) = project(
            "tc-markers",
            &["pytest"],
            &[],
            &[("pyproject.toml", markers)],
        );
        let args = argv(&tc, "pytest", &["tests/test_a.py"]).1;
        assert!(args.windows(2).any(|w| w == ["-m", "not (e2e or slow)"]));
        assert_eq!(args.last().map(String::as_str), Some("tests/test_a.py"));

        // Nothing registered: no `-m`, which strict markers would reject for unknown names.
        let (_s, tc) = project("tc-nomarkers", &["pytest"], &[], &[]);
        let args = argv(&tc, "pytest", &["tests/test_a.py"]).1;
        assert!(!args.iter().any(|a| a == "-m"));
    }

    #[test]
    fn missing_mutmut_is_reported_with_a_manager_matched_hint() {
        let (_s, tc) = project("tc-nomut", &["pytest"], &[], &[("uv.lock", "")]);
        assert_eq!(
            tc.missing(),
            [MissingTool::new(
                "mutmut",
                CheckKind::Mutation,
                "uv add --dev mutmut"
            )]
        );
        let (_s, tc) = project("tc-nomut-poetry", &["pytest"], &[], &[("poetry.lock", "")]);
        assert_eq!(tc.missing()[0].hint, "poetry add --group dev mutmut");
        let (_s, tc) = project("tc-nomut-pip", &["pytest"], &[], &[]);
        assert_eq!(tc.missing()[0].hint, "pip install mutmut");
        // Without pytest there is nothing to mutate against.
        let (_s, tc) = project("tc-nopytest", &[], &[], &[]);
        assert!(tc.is_empty());
    }

    #[test]
    fn mutmut_2_is_unsupported() {
        let (_s, tc) = project("tc-mut2", &["pytest", "mutmut"], &["mutmut-2.5.1"], &[]);
        assert!(!names(&tc).contains(&"mutmut"));
        assert!(tc.missing()[0].hint.contains("mutmut 3 or newer"));
    }

    #[test]
    fn configured_but_absent_tools_are_missing() {
        let (_s, tc) = project(
            "tc-cfg-missing",
            &[],
            &[],
            &[(
                "pyproject.toml",
                "[tool.ruff]\n[tool.mypy]\n[tool.importlinter]\n",
            )],
        );
        let kinds: Vec<(&str, CheckKind)> = tc
            .missing()
            .iter()
            .map(|m| (m.name.as_str(), m.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("ruff", CheckKind::Lint),
                ("mypy", CheckKind::Typecheck),
                ("import-linter", CheckKind::Architecture)
            ]
        );
    }

    #[test]
    fn uv_project_without_a_venv_uses_path_tools_and_uv_hints() {
        let s = Scratch::new("tc-uv");
        s.write("uv.lock", "[[package]]\nname = \"ruff\"\n");
        s.executable("bin/ruff");
        s.executable("bin/pytest");
        let setup = Setup::with_path(s.root(), vec![s.root().join("bin")]);
        let tc = toolchain(&setup, s.root());
        assert_eq!(names(&tc), ["ruff-format", "ruff", "pytest"]);
        assert_eq!(
            argv(&tc, "ruff", &[]).0,
            s.root().join("bin/ruff").to_string_lossy()
        );
        assert_eq!(tc.missing()[0].hint, "uv add --dev mutmut");
    }

    #[test]
    fn poetry_environment_runs_tools_through_poetry() {
        let s = Scratch::new("tc-poetry");
        s.write(
            "poetry.lock",
            "[[package]]\nname = \"ruff\"\n\n[[package]]\nname = \"pytest\"\n",
        );
        s.executable("bin/poetry");
        let setup = Setup::with_path(s.root(), vec![s.root().join("bin")]);
        let tc = toolchain(&setup, s.root());
        assert_eq!(names(&tc), ["ruff-format", "ruff", "pytest"]);
        let (program, args) = argv(&tc, "ruff", &["a.py"]);
        assert_eq!(program, "poetry");
        assert_eq!(&args[..2], ["run", "ruff"]);
        assert_eq!(tc.missing()[0].hint, "poetry add --group dev mutmut");
    }

    #[test]
    fn ty_is_preferred_over_mypy_and_scopes_targets_to_edit_only() {
        use hookah_domain::session::Phase;

        let (_, tc) = project(
            "ty-prefers-over-mypy",
            &["ty", "mypy"],
            &[],
            &[
                ("pyproject.toml", "[tool.ty]\n[tool.mypy]\nstrict = true\n"),
                ("uv.lock", ""),
            ],
        );
        let typecheckers: Vec<_> = tc.of_kind(CheckKind::Typecheck).collect();
        assert_eq!(typecheckers.len(), 1);
        let ty = typecheckers[0];
        assert_eq!(ty.name, TY);
        assert_eq!(ty.command.timeout, Duration::from_secs(60));
        assert!(tc.missing().is_empty());

        let targets = ["src/a.py".to_string()];
        assert_eq!(
            ty.for_phase(Phase::Edit).command.expand_args(&targets),
            [
                "check",
                "--output-format",
                "concise",
                "--no-progress",
                "--color",
                "never",
                "--force-exclude",
                "src/a.py"
            ]
        );
        assert_eq!(
            ty.for_phase(Phase::Stop).command.expand_args(&targets),
            [
                "check",
                "--output-format",
                "concise",
                "--no-progress",
                "--color",
                "never",
                "--force-exclude"
            ]
        );
    }

    #[test]
    fn a_missing_ty_falls_back_to_configured_mypy_and_reports_the_missing_tool() {
        let (_, tc) = project(
            "ty-missing-fallback",
            &["mypy"],
            &[],
            &[
                ("ty.toml", ""),
                ("pyproject.toml", "[tool.mypy]\nstrict = true\n"),
                ("uv.lock", ""),
            ],
        );
        assert_eq!(
            tc.of_kind(CheckKind::Typecheck)
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            [MYPY]
        );
        assert_eq!(
            tc.missing(),
            [MissingTool::new(
                TY,
                CheckKind::Typecheck,
                "uv add --dev ty"
            )]
        );
    }

    #[test]
    fn ty_without_project_opt_in_is_ignored() {
        let (_, tc) = project(
            "ty-unconfigured",
            &["ty"],
            &[],
            &[("pyproject.toml", "[project]\nname = \"demo\"\n")],
        );
        assert!(tc.of_kind(CheckKind::Typecheck).next().is_none());
        assert!(tc.missing().is_empty());
    }

    #[test]
    fn path_environment_resolves_tools_on_path() {
        let s = Scratch::new("tc-path");
        s.executable("bin/ruff");
        let setup = Setup::with_path(s.root(), vec![s.root().join("bin")]);
        let tc = toolchain(&setup, s.root());
        assert_eq!(names(&tc), ["ruff-format", "ruff"]);
    }
}
