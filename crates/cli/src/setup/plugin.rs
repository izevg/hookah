//! Export bundled plugin sources or install a multi-file extension.
use crate::{absolute_dir, args::PluginKind, print_out, ui};
use hookah_domain::path::display_path;
use hookah_harness::opencode::PLUGIN_SOURCE;
use hookah_harness::orca::PLUGIN_FILES;
use hookah_harness::plugins::{hermes, openclaw, pi};
use std::io::Write;
use std::path::Path;

pub(crate) fn plugin(harness: PluginKind, out: Option<&Path>) -> i32 {
    match harness {
        PluginKind::Opencode => single_file(
            out,
            PLUGIN_SOURCE,
            "hookah: the opencode plugin is one file: `hookah plugin opencode > .opencode/plugins/hookah.ts`",
        ),
        PluginKind::Hermes => single_file(
            out,
            hermes::PLUGIN_SOURCE,
            "hookah: the Hermes plugin is installed by `hookah setup hermes`",
        ),
        PluginKind::Openclaw => single_file(
            out,
            openclaw::PLUGIN_SOURCE,
            "hookah: the OpenClaw plugin is installed by `hookah setup openclaw`",
        ),
        PluginKind::Pi => single_file(
            out,
            pi::PLUGIN_SOURCE,
            "hookah: the Pi extension is one file: `hookah plugin pi > .pi/extensions/hookah.ts`",
        ),
        PluginKind::Orca => out.map_or_else(
            || usage_error("hookah: the Orca plugin has several files: pass --out <dir>"),
            install_orca_plugin,
        ),
        PluginKind::Vscode => out.map_or_else(
            || usage_error("hookah: the VS Code extension has several files: pass --out <dir>"),
            ui::export_vscode,
        ),
    }
}

fn single_file(out: Option<&Path>, source: &str, error: &str) -> i32 {
    if out.is_some() {
        return usage_error(error);
    }
    print_out(source);
    0
}

fn usage_error(message: &str) -> i32 {
    let _ = writeln!(std::io::stderr(), "{message}");
    1
}

fn install_orca_plugin(dir: &Path) -> i32 {
    match hookah_setup::write_plugin(dir, PLUGIN_FILES) {
        Ok(done) => {
            let shown = |p: &Path| display_path(p, &absolute_dir(None)).display().to_string();
            for file in &done {
                let verb = if file.wrote { "wrote" } else { "unchanged" };
                print_out(&format!("{verb} {}\n", shown(&file.path)));
            }
            print_out(&format!(
                "next: load it in Orca with `orca plugin dev load {}` (development) or `orca plugin install {}`; see docs/setup/plugins/orca.md\n",
                shown(dir),
                shown(dir)
            ));
            0
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "hookah: plugin: {e}");
            1
        }
    }
}
