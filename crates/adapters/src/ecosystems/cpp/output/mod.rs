//! Output parsers for C/C++ tools (`clang-format`, `clang-tidy`, `clang`, `ctest`).

pub(crate) mod clang;
mod clang_path;
pub(crate) mod ctest;

use hookah_application::error::PortError;
use hookah_application::ports::{ParseOutcome, ProcessOutput};
use hookah_domain::finding::Finding;
use hookah_domain::project::Project;
use hookah_domain::toolchain::Tool;

use crate::config::env::Host;
use crate::ecosystems::cpp::specialize::TargetAliasCache;
use crate::ecosystems::cpp::tests::TestConfigSnapshots;
use crate::ecosystems::output::{first_line, strip_ansi};

/// Parses output from any C/C++ tool into normalized [`Finding`]s using process config.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    parse_with_host(project, tool, output, &Host::from_process(), None, None)
}

/// Parses output from any C/C++ tool into normalized [`Finding`]s using layered `host` config.
pub(crate) fn parse_with_host(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
    host: &Host,
    snapshots: Option<&TestConfigSnapshots>,
    aliases: Option<&TargetAliasCache>,
) -> Result<Vec<Finding>, PortError> {
    match tool.name.as_str() {
        "clang-format" => clang::parse_clang_format(project, tool, output),
        "clang-tidy" | "clang" => clang::parse_clang_diagnostics(project, tool, output, aliases),
        "ctest" => ctest::parse_ctest_with_host(project, tool, output, host, snapshots),
        other => Err(PortError::new(format!("unsupported C/C++ tool: {other}"))),
    }
}

/// Parses output from any C/C++ tool into verified [`Finding`]s plus optional incomplete-coverage
/// detail so real test failures and diagnostics survive sibling disabled/skipped items.
pub(crate) fn parse_with_coverage_and_host(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
    host: &Host,
    snapshots: Option<&TestConfigSnapshots>,
    aliases: Option<&TargetAliasCache>,
) -> Result<ParseOutcome, PortError> {
    match tool.name.as_str() {
        "ctest" => ctest::parse_ctest_with_coverage(project, tool, output, host, snapshots),
        "clang-tidy" | "clang" => {
            clang::parse_clang_diagnostics_with_coverage(project, tool, output, aliases)
        }
        _ => Ok(ParseOutcome {
            findings: parse_with_host(project, tool, output, host, snapshots, aliases)?,
            incomplete: None,
        }),
    }
}

/// Builds a compact single-line error message from `output` when a tool fails without structured
/// findings.
pub(crate) fn compact_tool_error(tool_name: &str, output: &ProcessOutput) -> String {
    let stderr = strip_ansi(&output.stderr).replace('\r', "");
    let stdout = strip_ansi(&output.stdout).replace('\r', "");
    let line = first_line(&stderr);
    if !line.is_empty() {
        return format!("{tool_name}: {line}");
    }
    let out_line = first_line(&stdout);
    if !out_line.is_empty() {
        return format!("{tool_name}: {out_line}");
    }
    match output.exit_code {
        Some(code) => format!("{tool_name} failed with exit code {code}"),
        None => format!("{tool_name} terminated by signal"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use hookah_domain::project::Ecosystem;
    use hookah_domain::toolchain::{CheckKind, CommandSpec};

    use super::*;

    #[test]
    fn parse_rejects_unsupported_cpp_tool_name() {
        let project = Project {
            root: PathBuf::from("/proj"),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let tool = Tool {
            name: "unknown-tool".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new("unknown-tool", vec![], "/proj", Duration::from_secs(5)),
        };

        let err = parse(&project, &tool, &ProcessOutput::default()).unwrap_err();

        assert!(
            err.message()
                .contains("unsupported C/C++ tool: unknown-tool")
        );
    }

    #[test]
    fn compact_tool_error_prefers_stderr_then_stdout_then_exit_code_or_signal() {
        let from_stderr = compact_tool_error(
            "clang",
            &ProcessOutput {
                exit_code: Some(1),
                stderr: "\u{1b}[31merr line\u{1b}[0m\r\nsecond".into(),
                stdout: "out line".into(),
                timed_out: false,
                output_incomplete: false,
            },
        );
        let from_stdout = compact_tool_error(
            "clang",
            &ProcessOutput {
                exit_code: Some(1),
                stderr: "   \n".into(),
                stdout: "out line\r\nmore".into(),
                timed_out: false,
                output_incomplete: false,
            },
        );
        let from_code = compact_tool_error(
            "clang",
            &ProcessOutput {
                exit_code: Some(2),
                stderr: String::new(),
                stdout: String::new(),
                timed_out: false,
                output_incomplete: false,
            },
        );
        let from_signal = compact_tool_error(
            "clang",
            &ProcessOutput {
                exit_code: None,
                stderr: String::new(),
                stdout: String::new(),
                timed_out: false,
                output_incomplete: false,
            },
        );

        assert_eq!(from_stderr, "clang: err line");
        assert_eq!(from_stdout, "clang: out line");
        assert_eq!(from_code, "clang failed with exit code 2");
        assert_eq!(from_signal, "clang terminated by signal");
    }
}
