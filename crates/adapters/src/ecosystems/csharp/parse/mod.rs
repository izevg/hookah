//! Reports are preferred over console output. Unknown failures become port
//! errors so the application can warn and keep the hook non-blocking.
mod roslyn;
mod stryker;
mod tests;

use super::commands::report_path;
use crate::ecosystems::output::{first_line, relative, strip_ansi};
use hookah_application::{error::PortError, ports::ProcessOutput};
use hookah_domain::{
    finding::Finding,
    toolchain::{CheckKind, Tool},
};
use std::path::{Path, PathBuf};

fn path(root: &Path, file: &str) -> PathBuf {
    let file = file.trim().replace('\\', "/");
    let root_name = root.to_string_lossy().replace('\\', "/");
    if let Ok(rel) = Path::new(&file).strip_prefix(&root_name) {
        return rel.to_owned();
    }
    relative(root, &file)
}

pub(super) fn parse(
    root: &Path,
    tool: &Tool,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    let report = report_path(tool);
    let console = strip_ansi(&format!("{}\n{}", output.stdout, output.stderr));
    let found = match tool.kind {
        CheckKind::Lint => roslyn::parse(root, report.as_deref(), &console),
        CheckKind::Test => tests::parse(root, tool, report.as_deref(), &console),
        CheckKind::Mutation => return stryker::parse(root, tool, report.as_deref()),
        _ => vec![],
    };
    if found.is_empty() && !output.success() {
        return Err(PortError::new(format!(
            "{} failed: {}",
            tool.name,
            first_line(&console)
        )));
    }
    Ok(found)
}
