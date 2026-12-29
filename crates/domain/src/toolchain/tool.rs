//! `Tool` and `CommandSpec` value objects.
//!
//! `MissingTool` names a tool the project lacks. A `Tool` is one configured program (`biome`, `ruff`, `clippy`, `pytest`, ...): its name, the
//! check it serves, and a `CommandSpec` (program, arguments, working directory, timeout). A
//! `CommandSpec` only describes a command; the `CheckRunner` port executes it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::check::CheckKind;
use crate::session::Phase;

/// One command-line argument of a [`CommandSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arg {
    /// Passed as is.
    Literal(String),
    /// Placeholder replaced by every target, each as its own argument.
    Targets,
    /// Placeholder replaced by targets during [`Phase::Edit`] only; omitted at [`Phase::Stop`]
    /// and in whole-project baselines so the tool checks the whole project (catching broken
    /// callers and importers).
    EditTargets,
    /// Placeholder replaced by the targets that are neither one of these paths nor below one of
    /// them (whole path components), each as its own argument. For tools that are handed whole
    /// directories already and reject the same file given twice.
    TargetsOutside(Vec<String>),
    /// Placeholder replaced by one argument: `prefix`, then every target joined with `separator`.
    /// Nothing is added when there are no targets. For tools that take a value list in a single
    /// option, such as `-DspotlessFiles=a,b`.
    TargetsJoined {
        /// Text in front of the first target.
        prefix: String,
        /// Text between two targets.
        separator: String,
    },
}

/// A command to run: program, arguments with target placeholders, directory, and time limit.
///
/// Targets are strings: file paths relative to `cwd` for format and lint, package names or test
/// ids for tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    /// Program name or path.
    pub program: String,
    /// Arguments in order.
    pub args: Vec<Arg>,
    /// Working directory, normally the project root.
    pub cwd: PathBuf,
    /// Hard time limit.
    pub timeout: Duration,
    /// Environment variables set for this command on top of the inherited ones.
    pub env: Vec<(String, String)>,
}

impl CommandSpec {
    /// Builds a spec.
    pub fn new(
        program: impl Into<String>,
        args: Vec<Arg>,
        cwd: impl Into<PathBuf>,
        timeout: Duration,
    ) -> Self {
        Self {
            program: program.into(),
            args,
            cwd: cwd.into(),
            timeout,
            env: Vec::new(),
        }
    }

    /// The same command with the variables `env` set.
    pub fn with_env(mut self, env: Vec<(String, String)>) -> Self {
        self.env = env;
        self
    }

    /// The same command scoped to `phase`: [`Arg::EditTargets`] is kept for [`Phase::Edit`]
    /// and omitted for [`Phase::Stop`].
    #[must_use]
    pub fn for_phase(&self, phase: Phase) -> Self {
        match phase {
            Phase::Edit => self.clone(),
            Phase::Stop => {
                let mut spec = self.clone();
                spec.args.retain(|arg| !matches!(arg, Arg::EditTargets));
                spec
            }
        }
    }

    /// The final argument list with each target placeholder replaced by `targets`.
    pub fn expand_args(&self, targets: &[String]) -> Vec<String> {
        let mut out = Vec::with_capacity(self.args.len() + targets.len());
        for arg in &self.args {
            match arg {
                Arg::Literal(s) => out.push(s.clone()),
                Arg::Targets | Arg::EditTargets => out.extend(targets.iter().cloned()),
                Arg::TargetsJoined { prefix, separator } => {
                    if !targets.is_empty() {
                        out.push(format!("{prefix}{}", targets.join(separator)));
                    }
                }
                Arg::TargetsOutside(covered) => out.extend(
                    targets
                        .iter()
                        .filter(|t| !covered.iter().any(|c| Path::new(t).starts_with(c)))
                        .cloned(),
                ),
            }
        }
        out
    }
}

/// A configured tool serving one kind of check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    /// Display name used in notices, such as `clippy`.
    pub name: String,
    /// The check this tool performs.
    pub kind: CheckKind,
    /// How to run it.
    pub command: CommandSpec,
}

impl Tool {
    /// The same tool with its command scoped to `phase`.
    #[must_use]
    pub fn for_phase(&self, phase: Phase) -> Self {
        Self {
            name: self.name.clone(),
            kind: self.kind,
            command: self.command.for_phase(phase),
        }
    }
}

/// A tool the project should have for a check but does not. `hookah` reports it and never
/// installs anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingTool {
    /// Tool name, such as `cargo-mutants`.
    pub name: String,
    /// The check it would serve.
    pub kind: CheckKind,
    /// How the user can get it, such as `cargo install cargo-mutants`.
    pub hint: String,
}

impl MissingTool {
    /// Builds a missing-tool entry.
    pub fn new(name: impl Into<String>, kind: CheckKind, hint: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind,
            hint: hint.into(),
        }
    }
}

/// One specialized tool command together with the subset of requested targets it actually covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecializedTool {
    /// Concrete command to run.
    pub tool: Tool,
    /// Subset of input targets checked by this command.
    pub covered: Vec<String>,
}

/// A subset of requested targets that a configured tool could not check, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedTargets {
    /// Uncovered input targets.
    pub targets: Vec<String>,
    /// Human-readable reason the targets were not checked.
    pub reason: String,
}

/// Outcome of specializing a tool across input targets, carrying both runnable commands (with
/// their exact covered scopes) and any uncovered targets that had to be skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Specialization {
    /// Commands to run and the targets each command covers.
    pub commands: Vec<SpecializedTool>,
    /// Targets the tool could not check, grouped with their skip reasons.
    pub skipped: Vec<SkippedTargets>,
}

/// A heads-up about how a tool runs, for the agent: for example that part of the project is left
/// out of a check to keep it light. Never blocks in assist mode; when `skipped_tool` is set, the
/// note also represents an incomplete check that strict policy enforces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolNote {
    /// The check the note belongs to.
    pub kind: CheckKind,
    /// The message, one short line.
    pub text: String,
    /// Optional configured tool name that could not run, recorded as a skipped check.
    pub skipped_tool: Option<String>,
    /// When `true`, the note applies whenever `kind` belongs to the active phase even if target
    /// selection for that kind is empty (such as an invalid test configuration).
    pub always_in_phase: bool,
}

impl ToolNote {
    /// Builds an informational note.
    pub fn new(kind: CheckKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            skipped_tool: None,
            always_in_phase: false,
        }
    }

    /// Builds a note representing a configured tool that had to be skipped during detection.
    pub fn skipped_tool(kind: CheckKind, tool: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            skipped_tool: Some(tool.into()),
            always_in_phase: false,
        }
    }

    /// Marks this note to be reported whenever its check kind belongs to the active phase, even
    /// when target selection for that kind is empty.
    #[must_use]
    pub fn always_in_phase(mut self) -> Self {
        self.always_in_phase = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_targets_in_place() {
        let spec = CommandSpec::new(
            "cargo",
            vec![
                Arg::Literal("test".into()),
                Arg::Literal("-p".into()),
                Arg::Targets,
                Arg::Literal("--quiet".into()),
            ],
            "/r",
            Duration::from_secs(1),
        );
        assert_eq!(
            spec.expand_args(&["a".into(), "b".into()]),
            ["test", "-p", "a", "b", "--quiet"]
        );
        assert_eq!(spec.expand_args(&[]), ["test", "-p", "--quiet"]);
    }

    #[test]
    fn joined_targets_make_one_argument_or_none() {
        let spec = CommandSpec::new(
            "mvn",
            vec![
                Arg::Literal("apply".into()),
                Arg::TargetsJoined {
                    prefix: "-Df=.*/".into(),
                    separator: ",.*/".into(),
                },
                Arg::Literal("-q".into()),
            ],
            "/r",
            Duration::from_secs(1),
        );
        assert_eq!(
            spec.expand_args(&["a.java".into(), "b.java".into()]),
            ["apply", "-Df=.*/a.java,.*/b.java", "-q"]
        );
        assert_eq!(
            spec.expand_args(&["a.java".into()]),
            ["apply", "-Df=.*/a.java", "-q"]
        );
        assert_eq!(spec.expand_args(&[]), ["apply", "-q"]);
    }

    #[test]
    fn targets_outside_skip_covered_paths_by_component() {
        let spec = CommandSpec::new(
            "mypy",
            vec![
                Arg::Literal("src/shop".into()),
                Arg::TargetsOutside(vec!["src/shop".into(), "tests".into()]),
            ],
            "/r",
            Duration::from_secs(1),
        );
        let targets: Vec<String> = [
            "src/shop",
            "src/shop/a.py",
            "src/shop2/b.py",
            "tests/t.py",
            "tests",
            "setup.py",
            "src/other/c.py",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            spec.expand_args(&targets),
            ["src/shop", "src/shop2/b.py", "setup.py", "src/other/c.py"]
        );
        assert_eq!(spec.expand_args(&[]), ["src/shop"]);
    }

    #[test]
    fn edit_targets_expand_in_edit_phase_and_are_omitted_at_stop() {
        let tool = Tool {
            name: "ty".into(),
            kind: CheckKind::Typecheck,
            command: CommandSpec::new(
                "ty",
                vec![
                    Arg::Literal("check".into()),
                    Arg::EditTargets,
                    Arg::Literal("--no-progress".into()),
                ],
                "/r",
                Duration::from_secs(60),
            ),
        };
        let targets = ["src/a.py".to_string(), "src/b.py".to_string()];
        assert_eq!(
            tool.for_phase(Phase::Edit).command.expand_args(&targets),
            ["check", "src/a.py", "src/b.py", "--no-progress"]
        );
        assert_eq!(
            tool.for_phase(Phase::Stop).command.expand_args(&targets),
            ["check", "--no-progress"]
        );
        assert_eq!(tool.command.expand_args(&[]), ["check", "--no-progress"]);
    }
}
