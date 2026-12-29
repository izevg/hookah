//! Output parsers for C/C++ tools (`clang-format`, `clang-tidy`, `clang`, `ctest`).

pub(crate) mod clang;
pub(crate) mod ctest;

use hookah_application::error::PortError;
use hookah_application::ports::ProcessOutput;
use hookah_domain::finding::Finding;
use hookah_domain::project::Project;
use hookah_domain::toolchain::Tool;

use crate::ecosystems::output::{first_line, strip_ansi};

/// Parses output from any C/C++ tool into normalized [`Finding`]s.
pub(crate) fn parse(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    match tool.name.as_str() {
        "clang-format" => clang::parse_clang_format(project, tool, output),
        "clang-tidy" | "clang" => clang::parse_clang_diagnostics(project, tool, output),
        "ctest" => ctest::parse_ctest(project, tool, output),
        other => Err(PortError::new(format!("unsupported C/C++ tool: {other}"))),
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
