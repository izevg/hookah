//! Command-line interface.
//!
//! - `hookah check <path>...`: run the edit phase on files directly (for humans and CI).
//! - `hookah check --changed`: run the stop phase over everything changed in a project.
//! - `hookah slop [PATHS...] [--json]`: audit source sloppiness without running external checks.
//! - `hookah ui`: run the local dashboard or install its editor integration.
//! - `hookah status [--json]`: print the latest recorded outcome of each project under a directory.
//! - `hookah hook <harness>`: read a harness hook payload from stdin and answer in that
//!   harness's protocol.
//! - `hookah detect <path>`: print the detected project and toolchain, for debugging.
//! - `hookah recommend`: show recommended quality and testing harnesses per ecosystem.
//! - `hookah plugin <harness>`: print the plugin source of a plugin-based harness, or with
//!   `--out <dir>` write the plugin's files (Orca).
//! - `hookah baseline --session <id> --root <dir>`: the background job that a session-start hook
//!   spawns (hidden). It records the project's existing findings so later reports show only new
//!   ones.
//! - `hookah update [--check]`: look for a newer official release and install it (or only report).
//! - `--report-limit <N>` (global): cap on findings shown per report.
//!
//! - `hookah setup <harness>` / `hookah setup --detect`: write the hook config of a harness, or
//!   survey which harnesses are installed and configured.
//! - `hookah uninstall <harness>|--all`: take out what `setup` wrote, and nothing else.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use hookah_domain::verdict::DEFAULT_LIMIT;

/// Run format, lint, and related tests on files an AI coding agent edits.
#[derive(Debug, Parser)]
#[command(name = "hookah", version, about)]
pub struct Cli {
    /// Maximum number of findings shown per report.
    #[arg(long, global = true, value_name = "N", default_value_t = DEFAULT_LIMIT)]
    pub report_limit: usize,

    /// What to do.
    #[command(subcommand)]
    pub command: Command,
}

/// The subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the edit phase on files, or with `--changed` the stop phase on all changed files;
    /// exits 1 if any check fails.
    Check {
        /// Files to check.
        #[arg(required_unless_present = "changed", conflicts_with = "changed")]
        paths: Vec<PathBuf>,

        /// Check everything changed since the last commit in the project at `--root`, the way the
        /// stop hook does: static checks, then related tests and mutation testing.
        #[arg(long)]
        changed: bool,

        /// The directory to check with `--changed`; ignored without it. Defaults to the current
        /// directory.
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,

        /// Print one versioned JSON verification report.
        #[arg(long)]
        json: bool,

        /// Enforce strict fail-closed verification policy.
        #[arg(long, conflicts_with = "assist")]
        strict: bool,

        /// Use fail-open assist verification policy.
        #[arg(long, conflicts_with = "strict")]
        assist: bool,
    },
    /// Audit source evidence and optionally check for regressions.
    Slop(SlopArgs),
    /// Open the local quality dashboard or install its editor integration.
    Ui(UiArgs),
    /// Print the latest check outcome recorded for the project at a directory and for the projects
    /// nested below it. Reads what the hooks recorded; runs no checks.
    Status {
        /// The directory to look at. Defaults to the current directory.
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,

        /// Print one JSON document instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Answer an agent harness hook: payload on stdin, response on stdout/stderr.
    Hook {
        /// The harness that sent the payload.
        harness: HarnessKind,
    },
    /// Print the plugin source for a harness that loads plugins, to redirect into its plugin
    /// directory (for example `hookah plugin opencode > .opencode/plugins/hookah.ts`), or write
    /// a multi-file plugin with `--out` (`hookah plugin orca --out ./hookah-orca-plugin`).
    Plugin {
        /// The harness the plugin is for.
        harness: PluginKind,

        /// Write the plugin's files into this directory instead of printing. Required for Orca
        /// and VS Code / Cursor, whose plugins have several files.
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
    },
    /// Write or merge the hook config of an agent harness, or list the installed ones.
    ///
    /// Non-interactive and idempotent: existing settings are kept, hookah's entries are added or
    /// updated in place, and the original file is backed up once to `<file>.hookah.bak`.
    Setup(SetupArgs),
    /// Remove what `hookah setup` wrote: hookah's hook entries or plugin files for one harness,
    /// or for every configured harness with `--all`.
    ///
    /// The exact inverse of setup. Only hookah's own entries leave a config file, a plugin file
    /// leaves only while it still has the content hookah wrote, and the `.hookah.bak` backups are
    /// left alone. Running it again changes nothing.
    Uninstall(UninstallArgs),
    #[command(flatten)]
    Maintenance(MaintenanceCommand),
}

/// Background jobs, updates, and project diagnostics.
#[derive(Debug, Subcommand)]
pub enum MaintenanceCommand {
    /// Compute the finding baseline of a project for an agent session. Spawned by `hookah hook`
    /// on a session start; not meant to be run by hand.
    #[command(hide = true)]
    Baseline {
        /// The agent session id.
        #[arg(long)]
        session: String,
        /// The project root.
        #[arg(long)]
        root: PathBuf,
        /// Generation of the background job claim.
        #[arg(long)]
        generation: Option<String>,
    },
    /// Check the official GitHub releases for a newer hookah and install it, or with `--check`
    /// only report. A session start also checks, in the background and at most once a day, and
    /// installs by itself unless `HOOKAH_NO_UPDATE=1` or `[update]` in the user config says no.
    Update {
        /// Only report whether a newer release exists; install nothing.
        #[arg(long, conflicts_with = "background")]
        check: bool,
        /// The throttled, silent run a session start spawns; not meant to be run by hand.
        #[arg(long, hide = true)]
        background: bool,
    },
    /// Print the config files in effect for a path and the tool environment they set, with the
    /// file each variable comes from. Use it to check config instead of editing a hook command.
    Config {
        /// File or directory to inspect; defaults to the current directory.
        #[arg(default_value = ".")]
        path: PathBuf,

        /// Check whether a model identifier would be allowed or skipped by the effective `models`
        /// filter. Pass `""` to test a hook that reports no model.
        #[arg(long, value_name = "MODEL", conflicts_with = "hook")]
        model: Option<String>,

        /// Read a hook payload from stdin for this harness, report the extracted model identifier
        /// and its source, and explain whether the effective `models` filter allows or skips it.
        /// Runs no checks and writes nothing.
        #[arg(long, value_enum, value_name = "HARNESS", conflicts_with = "model")]
        hook: Option<HarnessKind>,
    },
    /// Print the project and toolchain found for a path.
    Detect {
        /// File or directory to inspect.
        path: PathBuf,
    },
    /// Show recommended quality and testing harnesses per ecosystem.
    Recommend(RecommendArgs),
}

/// Arguments of `hookah recommend`.
#[derive(Debug, Args)]
pub struct RecommendArgs {
    /// Ecosystem to show (`node`, `python`, `rust`, `java`, `php`, `cpp`, `csharp`, `swift`,
    /// or aliases like `ts`, `py`, `rs`, `c++`, `dotnet`, `swiftpm`). Defaults to the ecosystem
    /// detected at `--root`, or all ecosystems when none is detected.
    #[arg(short, long, value_name = "ECOSYSTEM", conflicts_with = "all")]
    pub ecosystem: Option<String>,

    /// Show recommendations for all supported ecosystems even inside a detected project.
    #[arg(long)]
    pub all: bool,

    /// Directory to inspect for auto-detection. Defaults to the current directory.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,

    /// Print one JSON document instead of text.
    #[arg(long)]
    pub json: bool,
}

/// Arguments of `hookah ui`.
#[derive(Debug, Args)]
pub struct UiArgs {
    /// Project or worktree directory. Defaults to the current directory.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,

    /// Loopback port. Defaults to the first available port in 43117–43130.
    #[arg(long, value_name = "N")]
    pub port: Option<u16>,

    /// Launch the system browser after the dashboard starts.
    #[arg(long)]
    pub open: bool,

    /// Print the T3 Code script entry and exit.
    #[arg(long, conflicts_with = "open")]
    pub print_t3_json: bool,

    /// Create or update the T3 Code script entry in t3.json and exit.
    #[arg(long, conflicts_with_all = ["open", "print_t3_json"])]
    pub install_t3: bool,

    /// Install the dashboard extension in VS Code and exit.
    #[arg(long, conflicts_with_all = ["open", "print_t3_json", "install_t3"])]
    pub install_vscode: bool,

    /// Install the dashboard extension in Cursor and exit.
    #[arg(long, conflicts_with_all = ["open", "print_t3_json", "install_t3", "install_vscode"])]
    pub install_cursor: bool,
}

/// Arguments of `hookah slop`.
#[derive(Debug, Args)]
pub struct SlopArgs {
    /// Files or directories relative to the audit root, or absolute paths.
    #[arg(value_name = "PATHS", conflicts_with = "changed")]
    pub paths: Vec<PathBuf>,

    /// Report evidence for Git-changed files under the audit root.
    #[arg(long)]
    pub changed: bool,

    /// Compare the merge base of this ref and HEAD against HEAD.
    #[arg(long, value_name = "REF", conflicts_with_all = ["changed", "paths", "fail_on_regression", "session"])]
    pub base: Option<String>,

    /// Include staged, unstaged and untracked files in the branch comparison.
    #[arg(long, requires = "base")]
    pub include_uncommitted: bool,

    /// The directory to audit. Defaults to the current directory.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,

    /// Print one versioned JSON report.
    #[arg(long)]
    pub json: bool,

    #[arg(long, hide = true, value_name = "N", num_args = 0..=1, default_missing_value = "")]
    pub max_score: Option<String>,

    /// Exit 1 on a verified structural regression against a session baseline.
    #[arg(long)]
    pub fail_on_regression: bool,

    /// Session whose baseline to use for regression comparison.
    #[arg(long, requires = "fail_on_regression", conflicts_with = "base")]
    pub session: Option<String>,

    /// Maximum number of file rows. Defaults to 10 in text and unlimited in JSON.
    #[arg(long, value_name = "N")]
    pub top: Option<usize>,

    /// Include test files in the text table.
    #[arg(long)]
    pub include_tests: bool,
}

/// Arguments of `hookah setup`.
#[derive(Debug, Args)]
pub struct SetupArgs {
    /// The harness to configure.
    #[arg(required_unless_present = "detect", conflicts_with = "detect")]
    pub harness: Option<HarnessKind>,

    /// List installed harnesses and which are already configured. Read-only.
    #[arg(long)]
    pub detect: bool,

    /// Which config to edit: the project's or the user's. Defaults to `project`, or `user` for
    /// Kimi Code, which has no project config.
    #[arg(long, value_enum, conflicts_with = "detect")]
    pub scope: Option<ScopeKind>,

    /// Show the file that would be written, and write nothing.
    #[arg(long, conflicts_with_all = ["detect", "print"])]
    pub dry_run: bool,

    /// Print only the config snippet, and write nothing.
    #[arg(long, conflicts_with = "detect")]
    pub print: bool,

    /// The command that starts hookah in each hook, for example `mise exec -- hookah`. Defaults to
    /// the absolute path of this binary.
    #[arg(long, value_name = "CMD", conflicts_with = "detect")]
    pub command: Option<String>,
}

/// Arguments of `hookah uninstall`. Shaped like `hookah setup`: the harness is the positional
/// argument and `--scope` and `--dry-run` mean the same, so the one command undoes the other.
#[derive(Debug, Args)]
pub struct UninstallArgs {
    /// The harness to remove hookah from. `orca` is the Orca plugin folder (see `--dir`).
    #[arg(
        required_unless_present_any = ["all", "purge_cache"],
        conflicts_with = "all"
    )]
    pub harness: Option<UninstallKind>,

    /// Remove hookah from every harness that `hookah setup --detect` reports as configured, at
    /// `--scope` (both scopes when none is given). Does not cover the Orca plugin.
    #[arg(long, conflicts_with = "dir")]
    pub all: bool,

    /// Which config to edit: the project's or the user's. Defaults like setup: `project`, or
    /// `user` for the harnesses that have no project config.
    #[arg(long, value_enum)]
    pub scope: Option<ScopeKind>,

    /// With `orca`: the folder `hookah plugin orca --out` wrote. Defaults to
    /// `~/.hookah-orca-plugin`.
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,

    /// Show what would be removed, and change nothing.
    #[arg(long)]
    pub dry_run: bool,

    /// Also delete hookah's cache directory (baselines, status, tool caches).
    #[arg(long)]
    pub purge_cache: bool,

    /// Delete a plugin file even when its content is not what hookah writes.
    #[arg(long)]
    pub force: bool,
}

/// What `hookah uninstall` takes a harness name for: the setup harnesses, and Orca.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UninstallKind {
    /// Claude Code.
    Claude,
    /// Codex CLI.
    Codex,
    /// Qoder CLI.
    Qoder,
    /// ZCode.
    Zcode,
    /// Kimi Code.
    Kimi,
    /// Google Antigravity CLI (agy).
    #[value(alias = "agy")]
    Antigravity,
    /// Cursor.
    Cursor,
    /// opencode.
    Opencode,
    /// Hermes Agent.
    Hermes,
    /// Pi coding agent.
    Pi,
    /// OpenClaw.
    Openclaw,
    /// The Orca plugin folder written by `hookah plugin orca --out`.
    Orca,
}

impl UninstallKind {
    /// The setup harness this names, `None` for Orca.
    pub fn harness(self) -> Option<HarnessKind> {
        let value = self.to_possible_value()?;
        HarnessKind::from_str(value.get_name(), false).ok()
    }
}

/// Where a harness config lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ScopeKind {
    /// The current project's config.
    Project,
    /// The user's config, for every project.
    User,
}

/// Supported agent harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HarnessKind {
    /// Claude Code command hooks.
    Claude,
    /// Codex CLI command hooks.
    Codex,
    /// Qoder CLI command hooks.
    Qoder,
    /// ZCode command hooks.
    Zcode,
    /// Kimi Code command hooks.
    Kimi,
    /// Google Antigravity CLI (agy).
    #[value(alias = "agy")]
    Antigravity,
    /// Cursor (the IDE agent and `cursor-agent`) command hooks.
    Cursor,
    /// opencode, through the bundled plugin (`hookah plugin opencode`).
    Opencode,
    /// Hermes Agent, through the bundled plugin (`hookah setup hermes`).
    Hermes,
    /// Pi coding agent, through the bundled extension (`hookah plugin pi`).
    Pi,
    /// OpenClaw, through the bundled plugin (`hookah plugin openclaw`).
    Openclaw,
}

/// Harnesses that ship a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PluginKind {
    /// The opencode TypeScript plugin.
    Opencode,
    /// The Orca plugin: a folder with a manifest and TypeScript sources.
    Orca,
    /// The VS Code and Cursor dashboard extension folder.
    Vscode,
    /// The Hermes Agent Python plugin (its `__init__.py`).
    Hermes,
    /// The Pi TypeScript extension.
    Pi,
    /// The OpenClaw JavaScript plugin (its entry point; `hookah setup openclaw` also writes
    /// the manifest).
    Openclaw,
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn recommend_help_advertises_swift_and_swiftpm() {
        let args = ["hookah", "recommend", "--help"];

        let help = Cli::try_parse_from(args).unwrap_err();
        let text = help.to_string();

        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        assert!(text.contains("`swift`"));
        assert!(text.contains("`swiftpm`"));
    }

    #[test]
    fn parses_ui_defaults_and_server_options() {
        let parse = |args| match Cli::try_parse_from(args).unwrap().command {
            Command::Ui(args) => args,
            other => panic!("unexpected command: {other:?}"),
        };
        let defaults = parse(vec!["hookah", "ui"]);
        assert!(defaults.root.is_none() && defaults.port.is_none());
        assert!(!defaults.open && !defaults.print_t3_json && !defaults.install_t3);
        assert!(!defaults.install_vscode && !defaults.install_cursor);
        let options = parse(vec![
            "hookah", "ui", "--root", "project", "--port", "0", "--open",
        ]);
        assert_eq!(options.root, Some("project".into()));
        assert_eq!(options.port, Some(0));
        assert!(options.open);
    }

    #[test]
    fn ui_requires_a_valid_port_and_disallows_combining_action_flags() {
        let actions = [
            "--open",
            "--print-t3-json",
            "--install-t3",
            "--install-vscode",
            "--install-cursor",
        ];
        for (index, one) in actions.iter().enumerate() {
            for other in &actions[index + 1..] {
                let error = Cli::try_parse_from(["hookah", "ui", one, other]).unwrap_err();
                assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
            }
        }
        assert!(Cli::try_parse_from(["hookah", "ui", "--port", "65536"]).is_err());
    }

    #[test]
    fn version_flag_prints_the_cargo_version() {
        let err = Cli::try_parse_from(["hookah", "--version"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::DisplayVersion);
        assert_eq!(
            err.to_string().trim(),
            format!("hookah {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn parses_check_with_global_limit() {
        let cli = Cli::try_parse_from(["hookah", "check", "a.rs", "b.rs", "--report-limit", "3"])
            .unwrap();
        assert_eq!(cli.report_limit, 3);
        assert!(matches!(cli.command, Command::Check { paths, .. } if paths.len() == 2));
    }

    #[test]
    fn parses_slop_paths_and_output_options() {
        let cli = Cli::try_parse_from([
            "hookah",
            "slop",
            "src/a.rs",
            "lib",
            "--root",
            "workspace",
            "--json",
            "--session",
            "s",
            "--fail-on-regression",
            "--top",
            "0",
        ])
        .unwrap();
        let Command::Slop(args) = cli.command else {
            panic!("expected slop arguments");
        };
        assert_eq!(args.paths, ["src/a.rs", "lib"].map(PathBuf::from));
        assert_eq!(args.root, Some(PathBuf::from("workspace")));
        assert!(args.json && args.fail_on_regression && !args.changed);
        assert_eq!(args.session.as_deref(), Some("s"));
        assert_eq!(args.top, Some(0));
    }

    #[test]
    fn slop_accepts_an_empty_scope_and_rejects_conflicting_paths() {
        let cli = Cli::try_parse_from(["hookah", "slop", "--changed"]).unwrap();
        assert!(
            matches!(cli.command, Command::Slop(args) if args.changed && args.paths.is_empty() && args.top.is_none())
        );
        assert!(Cli::try_parse_from(["hookah", "slop", "--changed", "file.rs"]).is_err());
    }

    #[test]
    fn limit_defaults_to_domain_default() {
        let cli = Cli::try_parse_from(["hookah", "hook", "claude"]).unwrap();
        assert_eq!(cli.report_limit, DEFAULT_LIMIT);
        assert!(matches!(
            cli.command,
            Command::Hook {
                harness: HarnessKind::Claude
            }
        ));
    }

    #[test]
    fn parses_plugin_and_hook_for_hermes() {
        let cli = Cli::try_parse_from(["hookah", "plugin", "hermes"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Plugin {
                harness: PluginKind::Hermes,
                out: None
            }
        ));
        let cli = Cli::try_parse_from(["hookah", "hook", "hermes"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Hook {
                harness: HarnessKind::Hermes
            }
        ));
    }

    #[test]
    fn parses_plugin_and_opencode_hook() {
        let cli = Cli::try_parse_from(["hookah", "plugin", "opencode"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Plugin {
                harness: PluginKind::Opencode,
                out: None
            }
        ));
        let cli = Cli::try_parse_from(["hookah", "plugin", "openclaw"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Plugin {
                harness: PluginKind::Openclaw,
                out: None
            }
        ));
        let cli = Cli::try_parse_from(["hookah", "hook", "openclaw"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Hook {
                harness: HarnessKind::Openclaw
            }
        ));
        let cli = Cli::try_parse_from(["hookah", "hook", "opencode"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Hook {
                harness: HarnessKind::Opencode
            }
        ));
    }

    #[test]
    fn parses_plugin_and_hook_for_pi() {
        let cli = Cli::try_parse_from(["hookah", "plugin", "pi"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Plugin {
                harness: PluginKind::Pi,
                out: None
            }
        ));
        let cli = Cli::try_parse_from(["hookah", "hook", "pi"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Hook {
                harness: HarnessKind::Pi
            }
        ));
    }

    #[test]
    fn maintenance_commands_keep_their_top_level_names_and_help_order() {
        use clap::CommandFactory;
        let command = Cli::command();

        let visible: Vec<_> = command
            .get_subcommands()
            .filter(|c| !c.is_hide_set())
            .map(|c| c.get_name())
            .collect();

        assert_eq!(
            visible,
            [
                "check",
                "slop",
                "ui",
                "status",
                "hook",
                "plugin",
                "setup",
                "uninstall",
                "update",
                "config",
                "detect",
                "recommend"
            ]
        );
    }

    #[test]
    fn parses_the_hidden_baseline_job() {
        let cli = Cli::try_parse_from(["hookah", "baseline", "--session=-odd id", "--root", "/p"])
            .unwrap();
        match cli.command {
            Command::Maintenance(MaintenanceCommand::Baseline {
                session,
                root,
                generation,
            }) => {
                assert_eq!(session, "-odd id");
                assert_eq!(root, PathBuf::from("/p"));
                assert_eq!(generation, None);
            }
            other => panic!("expected baseline, got {other:?}"),
        }
    }

    #[test]
    fn parses_setup_forms() {
        let cli = Cli::try_parse_from([
            "hookah",
            "setup",
            "kimi",
            "--scope",
            "user",
            "--dry-run",
            "--command",
            "mise exec -- hookah",
        ])
        .unwrap();
        match cli.command {
            Command::Setup(a) => {
                assert_eq!(a.harness, Some(HarnessKind::Kimi));
                assert_eq!(a.scope, Some(ScopeKind::User));
                assert!(a.dry_run && !a.print && !a.detect);
                assert_eq!(a.command.as_deref(), Some("mise exec -- hookah"));
            }
            other => panic!("expected setup, got {other:?}"),
        }
        let cli = Cli::try_parse_from(["hookah", "setup", "--detect"]).unwrap();
        assert!(matches!(cli.command, Command::Setup(a) if a.detect && a.harness.is_none()));
    }

    #[test]
    fn rejects_inconsistent_setup_flags() {
        for bad in [
            &["hookah", "setup"][..],
            &["hookah", "setup", "claude", "--detect"],
            &["hookah", "setup", "--detect", "--dry-run"],
            &["hookah", "setup", "claude", "--dry-run", "--print"],
            &["hookah", "setup", "nope"],
        ] {
            assert!(Cli::try_parse_from(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn check_rejects_missing_path_and_changed() {
        let result = Cli::try_parse_from(["hookah", "check"]);

        assert!(result.is_err());
    }

    #[test]
    fn check_rejects_path_combined_with_changed() {
        let result = Cli::try_parse_from(["hookah", "check", "a.rs", "--changed"]);

        assert!(result.is_err());
    }

    #[test]
    fn check_parses_changed_with_root_and_default_policy_flags() {
        let cli = Cli::try_parse_from(["hookah", "check", "--changed", "--root", "d"]).unwrap();

        assert!(matches!(
            cli.command,
            Command::Check {
                ref paths,
                changed: true,
                ref root,
                json: false,
                strict: false,
                assist: false,
            } if paths.is_empty() && *root == Some(PathBuf::from("d"))
        ));
    }

    #[test]
    fn check_parses_changed_with_json_enabled() {
        let cli = Cli::try_parse_from(["hookah", "check", "--changed", "--json"]).unwrap();

        assert!(matches!(
            cli.command,
            Command::Check {
                changed: true,
                json: true,
                ..
            }
        ));
    }

    #[test]
    fn check_parses_json_and_strict_flags() {
        let cli = Cli::try_parse_from(["hookah", "check", "a.rs", "--json", "--strict"]).unwrap();

        assert!(matches!(
            cli.command,
            Command::Check {
                ref paths,
                changed: false,
                json: true,
                strict: true,
                assist: false,
                ..
            } if *paths == vec![PathBuf::from("a.rs")]
        ));
    }

    #[test]
    fn check_rejects_conflicting_strict_and_assist_flags() {
        let result = Cli::try_parse_from(["hookah", "check", "a.rs", "--strict", "--assist"]);

        assert!(result.is_err());
    }

    #[test]
    fn parses_status_and_the_orca_plugin() {
        let cli = Cli::try_parse_from(["hookah", "status", "--json", "--root", "w"]).unwrap();
        match cli.command {
            Command::Status { root, json } => {
                assert!(json);
                assert_eq!(root, Some(PathBuf::from("w")));
            }
            other => panic!("expected status, got {other:?}"),
        }
        let cli = Cli::try_parse_from(["hookah", "plugin", "orca", "--out", "o"]).unwrap();
        match cli.command {
            Command::Plugin { harness, out } => {
                assert_eq!(harness, PluginKind::Orca);
                assert_eq!(out, Some(PathBuf::from("o")));
            }
            other => panic!("expected plugin, got {other:?}"),
        }
    }

    #[test]
    fn parses_uninstall_forms() {
        let cli = Cli::try_parse_from([
            "hookah",
            "uninstall",
            "kimi",
            "--scope",
            "user",
            "--dry-run",
            "--purge-cache",
            "--force",
        ])
        .unwrap();
        match cli.command {
            Command::Uninstall(a) => {
                assert_eq!(a.harness, Some(UninstallKind::Kimi));
                assert_eq!(a.scope, Some(ScopeKind::User));
                assert!(a.dry_run && a.purge_cache && a.force && !a.all);
            }
            other => panic!("expected uninstall, got {other:?}"),
        }
        let cli = Cli::try_parse_from(["hookah", "uninstall", "--all"]).unwrap();
        assert!(matches!(cli.command, Command::Uninstall(a) if a.all && a.harness.is_none()));
        let cli = Cli::try_parse_from(["hookah", "uninstall", "--purge-cache"]).unwrap();
        assert!(matches!(cli.command, Command::Uninstall(a) if a.purge_cache));
        let cli = Cli::try_parse_from(["hookah", "uninstall", "orca", "--dir", "d"]).unwrap();
        match cli.command {
            Command::Uninstall(a) => {
                assert_eq!(a.harness, Some(UninstallKind::Orca));
                assert_eq!(a.dir, Some(PathBuf::from("d")));
            }
            other => panic!("expected uninstall, got {other:?}"),
        }
    }

    #[test]
    fn rejects_inconsistent_uninstall_flags() {
        for bad in [
            &["hookah", "uninstall"][..],
            &["hookah", "uninstall", "claude", "--all"],
            &["hookah", "uninstall", "--all", "--dir", "d"],
            &["hookah", "uninstall", "nope"],
        ] {
            assert!(Cli::try_parse_from(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn every_uninstall_kind_but_orca_names_a_setup_harness() {
        for kind in UninstallKind::value_variants() {
            let name = kind.to_possible_value().unwrap().get_name().to_owned();
            match kind.harness() {
                Some(h) => assert_eq!(h.to_possible_value().unwrap().get_name(), name),
                None => assert_eq!(name, "orca"),
            }
        }
    }

    #[test]
    fn parses_config_model_and_hook_diagnostics() {
        let cli = Cli::try_parse_from(["hookah", "config", "sub", "--model", "gpt-5"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Maintenance(MaintenanceCommand::Config {
                ref path,
                model: Some(ref m),
                hook: None
            }) if path == std::path::Path::new("sub") && m == "gpt-5"
        ));
        let cli = Cli::try_parse_from(["hookah", "config", "--hook", "antigravity"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Maintenance(MaintenanceCommand::Config {
                model: None,
                hook: Some(HarnessKind::Antigravity),
                ..
            })
        ));
        assert!(
            Cli::try_parse_from(["hookah", "config", "--model", "gpt-5", "--hook", "claude"])
                .is_err()
        );
    }
}
