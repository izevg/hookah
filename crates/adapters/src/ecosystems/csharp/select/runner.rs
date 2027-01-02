use super::CsProject;
use crate::ecosystems::csharp::{
    commands::{literal, report},
    graph::{json, nearest},
};
use hookah_domain::toolchain::Tool;

pub(super) fn command(project: &CsProject, template: &Tool, names: &[&str]) -> Option<Tool> {
    let mut tool = template.clone();
    let native = nearest(project.dir(), "global.json")
        .and_then(|p| json(&p))
        .is_some_and(|v| v["test"]["runner"] == "Microsoft.Testing.Platform");
    let mut args = vec![literal("test")];
    if native {
        args.push(literal("--project"));
    }
    args.extend([
        literal(project.path.to_string_lossy()),
        literal("--no-restore"),
    ]);
    if native || project.mtp() {
        if !names.is_empty() {
            if !native {
                args.push(literal("--"));
            }
            let classes = match names {
                [one] => one.to_string(),
                _ => format!("({})", names.join("|")),
            };
            args.extend([
                literal("--treenode-filter"),
                literal(format!("/*/*/{classes}/*")),
            ]);
        }
    } else {
        let mut filter="Category!=Integration&Category!=E2E&Category!=EndToEnd&Category!=Functional&Category!=Acceptance".to_owned();
        if !names.is_empty() {
            let classes = names
                .iter()
                .map(|n| format!("FullyQualifiedName~{n}."))
                .collect::<Vec<_>>()
                .join("|");
            filter.push_str(&format!("&({classes})"));
        }
        args.extend([literal("--filter"), literal(filter)]);
        let path = report(&tool.command.cwd, "trx")?;
        args.extend([
            literal("--results-directory"),
            literal(path.parent()?.to_string_lossy()),
            literal("--logger"),
            literal(format!(
                "trx;LogFileName={}",
                path.file_name()?.to_string_lossy()
            )),
        ]);
    }
    tool.command.cwd = project.dir().to_owned();
    tool.command.args = args;
    Some(tool)
}
