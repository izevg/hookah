//! Node output parsing.
//!
//! [`parse`] sends the output of one tool to the parser that knows its format. Every parser
//! prefers the tool's machine-readable output and returns findings with paths relative to the
//! project root (or to the tool's own directory, see [`parse`]):
//!
//! - [`lint`]: Biome and ESLint JSON, Prettier syntax errors (format and lint tools);
//! - [`graph`]: `tsc` diagnostics, the dependency-cruiser JSON, and the knip JSON (whole-program
//!   checks);
//! - [`runs`]: Vitest and Jest reports and the Stryker mutation report (test runs).
//!
//! A tool that fails and leaves nothing readable becomes a [`PortError`] with a short tail of its
//! output, never a silent pass.

pub mod graph;
pub mod lint;
pub mod runs;

use std::path::Path;

use hookah_application::error::PortError;
use hookah_application::ports::ProcessOutput;
use hookah_domain::finding::Finding;
use hookah_domain::project::Project;
use hookah_domain::toolchain::{CheckKind, Tool};

use super::detect;
use crate::ecosystems::output::{cap, first_line, json_in, normalize, relative, strip_ansi};
use crate::ecosystems::rust::parse::tail;

/// Turns the output of `tool` into findings with paths relative to the project root. A tool that
/// ran in another directory (a workspace package that depends on the project) reports paths
/// relative to that directory; they are re-based onto the project root, so they read `../app/x.ts`.
pub fn parse(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    let cwd = tool.command.cwd.as_path();
    let mut found = parse_in(cwd, tool, output)?;
    if cwd != project.root {
        for finding in &mut found {
            let abs = normalize(&cwd.join(&finding.location.path));
            finding.location.path = relative(&project.root, &abs.to_string_lossy());
        }
    }
    Ok(found)
}

/// Parses with paths relative to `root`, the directory the tool ran in.
fn parse_in(root: &Path, tool: &Tool, output: &ProcessOutput) -> Result<Vec<Finding>, PortError> {
    type Parser = fn(&Path, &ProcessOutput) -> Result<Vec<Finding>, PortError>;
    let parsers: &[(&str, Parser)] = &[
        (detect::BIOME, lint::biome_lint),
        (detect::PRETTIER, lint::prettier),
        (detect::ESLINT, lint::eslint),
        (detect::TSC, graph::tsc),
        (detect::DEPCRUISE, graph::depcruise),
        (detect::KNIP, graph::knip),
        (detect::VITEST, runs::vitest),
        (detect::JEST, runs::jest),
        (detect::STRYKER, runs::stryker),
    ];
    let name = tool.name.as_str();
    let parser = if name == detect::BIOME && tool.kind == CheckKind::Format {
        lint::biome_format
    } else {
        let Some((_, parser)) = parsers.iter().find(|(candidate, _)| *candidate == name) else {
            return Err(PortError::new(format!("unknown Node tool `{name}`")));
        };
        *parser
    };
    parser(root, output)
}

/// The error for a tool that failed without readable output: its name and the tail of what it
/// printed.
pub(crate) fn unreadable(tool: &str, output: &ProcessOutput) -> PortError {
    let text = if output.stderr.trim().is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    PortError::new(format!(
        "{tool} failed (exit {}): {}",
        output
            .exit_code
            .map_or_else(|| "none".to_owned(), |c| c.to_string()),
        tail(&strip_ansi(text))
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::ecosystems::testing::{abs, rooted};

    fn tsc_tool(cwd: &str) -> Tool {
        use hookah_domain::toolchain::CommandSpec;
        Tool {
            name: detect::TSC.into(),
            kind: CheckKind::Typecheck,
            command: CommandSpec::new("tsc", vec![], cwd, std::time::Duration::from_secs(1)),
        }
    }

    #[test]
    fn findings_of_a_tool_in_another_directory_are_rebased_onto_the_project() {
        use hookah_domain::project::Ecosystem;
        let project = Project {
            root: abs("/ws/packages/lib"),
            ecosystem: Ecosystem::Node,
            manifests: vec![],
        };
        let output = ProcessOutput {
            exit_code: Some(2),
            stdout: "src/main.ts(4,24): error TS2353: bad.\n".into(),
            ..ProcessOutput::default()
        };
        let in_dependent =
            parse(&project, &tsc_tool(&rooted("/ws/packages/app")), &output).unwrap();
        assert_eq!(
            in_dependent[0].location.path,
            Path::new("../app/src/main.ts")
        );
        let in_workspace = parse(&project, &tsc_tool(&rooted("/ws")), &output).unwrap();
        assert_eq!(
            in_workspace[0].location.path,
            Path::new("../../src/main.ts")
        );
        let in_project = parse(&project, &tsc_tool(&rooted("/ws/packages/lib")), &output).unwrap();
        assert_eq!(in_project[0].location.path, Path::new("src/main.ts"));
    }

    #[test]
    fn biome_dispatches_format_and_lint_to_their_own_parser() {
        let cwd = rooted("/ws/app");
        let mut biome = tsc_tool(&cwd);
        biome.name = detect::BIOME.into();
        biome.kind = CheckKind::Format;
        let mut lint = biome.clone();
        lint.kind = CheckKind::Lint;
        let output = ProcessOutput {
            exit_code: Some(1),
            stdout: r#"{"diagnostics":[{"category":"parse","severity":"error","description":"Unexpected token","location":{"path":{"file":"src/bad.js"}}}]}"#.into(),
            ..ProcessOutput::default()
        };

        let formatted = parse_in(&abs("/ws/app"), &biome, &output).unwrap();
        let linted = parse_in(&abs("/ws/app"), &lint, &output).unwrap();

        assert!(formatted.is_empty());
        assert_eq!(
            linted,
            [Finding::new(
                CheckKind::Lint,
                hookah_domain::finding::Severity::Error,
                hookah_domain::finding::Location::file(Path::new("src").join("bad.js")),
                "Unexpected token",
            )
            .with_rule("parse")]
        );
    }

    #[test]
    fn strips_ansi_sequences() {
        assert_eq!(
            strip_ansi("\u{1b}[32m15:00 INFO\u{1b}[39m x"),
            "15:00 INFO x"
        );
        assert_eq!(strip_ansi("plain"), "plain");
    }

    #[test]
    fn finds_json_among_noise() {
        let text = "warming up\n[error] not json\n{\"a\": [1, 2]}\ntrailing text\n";
        assert_eq!(json_in(text).unwrap()["a"][1], 2);
        assert_eq!(json_in("[{\"x\":1}]\n").unwrap()[0]["x"], 1);
        assert!(json_in("no json here\n[still not\n").is_none());
        assert!(json_in("").is_none());
    }

    #[test]
    fn relative_paths() {
        let root = &abs("/ws/app");
        assert_eq!(relative(root, "src/a.ts"), Path::new("src/a.ts"));
        assert_eq!(relative(root, "./src/../src/a.ts"), Path::new("src/a.ts"));
        assert_eq!(
            relative(root, &rooted("/ws/app/src/a.ts")),
            Path::new("src/a.ts")
        );
        assert_eq!(relative(root, "../lib/x.ts"), Path::new("../lib/x.ts"));
        assert_eq!(
            relative(root, &rooted("/ws/lib/x.ts")),
            Path::new("../lib/x.ts")
        );
    }

    #[cfg(unix)]
    #[test]
    fn relative_follows_symlinked_roots() {
        let dir = std::env::temp_dir().join(format!("hookah-rel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real/src")).unwrap();
        std::fs::write(dir.join("real/src/a.ts"), "").unwrap();
        std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
        let root = dir.join("link");
        let real_file = dunce::canonicalize(dir.join("real/src/a.ts")).unwrap();
        assert_eq!(
            relative(&root, &real_file.to_string_lossy()),
            Path::new("src/a.ts")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn caps_and_collapses_text() {
        assert_eq!(first_line("\n  hello   \nworld"), "hello");
        assert_eq!(cap("a\n  b", 10), "a b");
        assert_eq!(cap("abcdefghij", 8), "abcde...");
    }

    #[test]
    fn unreadable_output_names_the_tool_and_the_tail() {
        let out = ProcessOutput {
            exit_code: Some(2),
            stderr: "\u{1b}[31mboom\u{1b}[39m\n".into(),
            ..ProcessOutput::default()
        };
        assert_eq!(
            unreadable("eslint", &out).message(),
            "eslint failed (exit 2): boom"
        );
        let killed = ProcessOutput::default();
        assert_eq!(
            unreadable("tsc", &killed).message(),
            "tsc failed (exit none): no output"
        );
    }
}
