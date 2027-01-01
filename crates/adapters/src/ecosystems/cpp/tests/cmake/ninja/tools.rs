//! Ninja `-t deps` and `-t compdb` invocations, output parsers, and dependency path resolution.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::CheckRunner;
use hookah_domain::toolchain::{Arg, CommandSpec};
use serde::Deserialize;

use crate::ecosystems::cpp::compilation::database::canonical_key_from_canonical;
use crate::ecosystems::output::normalize;

use super::super::INSPECT_TIMEOUT;
use super::super::cache::has_drive_prefix;
use super::super::freshness::parse_cmake_cache_value;
use super::manifest::ninja_node_key;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "unit/tools.rs"]
mod unit;

pub(super) struct NinjaDepRecord {
    pub(super) valid: bool,
    pub(super) raw_deps: Vec<String>,
}

fn ninja_tool_args(abs_build: &Path, ninja_path: &Path, tool: &str) -> Vec<Arg> {
    let mut args = vec![
        Arg::Literal("-C".into()),
        Arg::Literal(abs_build.to_string_lossy().into_owned()),
    ];
    if let Some(file_name) = ninja_path.file_name().and_then(|n| n.to_str())
        && file_name != "build.ninja"
    {
        args.push(Arg::Literal("-f".into()));
        args.push(Arg::Literal(file_name.to_owned()));
    }
    args.push(Arg::Literal("-t".into()));
    args.push(Arg::Literal(tool.into()));
    args
}

fn run_ninja_tool(
    abs_build: &Path,
    ninja_path: &Path,
    tool: &str,
    runner: &impl CheckRunner,
) -> Result<String, PortError> {
    let ninja_program = resolve_ninja_program(abs_build);
    let args = ninja_tool_args(abs_build, ninja_path, tool);
    let spec = CommandSpec::new(ninja_program, args, abs_build, INSPECT_TIMEOUT);
    let output = runner.run(&spec, &[]).map_err(|err| {
        PortError::new(format!(
            "cannot query Ninja {tool} in {}: {err}",
            abs_build.display()
        ))
    })?;
    if output.timed_out || output.output_incomplete || output.exit_code != Some(0) {
        return Err(PortError::new(format!(
            "ninja -t {tool} failed or returned incomplete output in {}; cannot prove freshness",
            abs_build.display()
        )));
    }
    Ok(output.stdout)
}

pub(super) fn query_ninja_deps(
    abs_build: &Path,
    ninja_path: &Path,
    runner: &impl CheckRunner,
) -> Result<HashMap<String, NinjaDepRecord>, PortError> {
    let stdout = run_ninja_tool(abs_build, ninja_path, "deps", runner)?;
    Ok(parse_ninja_deps_output(&stdout))
}

#[derive(Deserialize)]
struct NinjaCompdbRow {
    directory: String,
    command: String,
    #[serde(default)]
    output: Option<String>,
}

pub(super) fn query_ninja_compdb(
    abs_build: &Path,
    ninja_path: &Path,
    runner: &impl CheckRunner,
) -> Result<HashMap<String, (PathBuf, String)>, PortError> {
    let stdout = run_ninja_tool(abs_build, ninja_path, "compdb", runner)?;
    let rows: Vec<NinjaCompdbRow> = serde_json::from_str(&stdout).map_err(|err| {
        PortError::new(format!(
            "cannot parse ninja -t compdb JSON in {}: {err}",
            abs_build.display()
        ))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        if row.command.trim().is_empty() {
            continue;
        }
        let Some(out) = row.output else {
            continue;
        };
        let cwd = if row.directory.is_empty() {
            abs_build.to_path_buf()
        } else {
            PathBuf::from(row.directory)
        };
        map.insert(ninja_node_key(&out), (cwd, row.command));
    }
    Ok(map)
}

fn resolve_ninja_program(abs_build: &Path) -> String {
    if let Ok(cache_text) = fs::read_to_string(abs_build.join("CMakeCache.txt"))
        && let Some(prog) = parse_cmake_cache_value(&cache_text, "CMAKE_MAKE_PROGRAM")
        && !prog.is_empty()
        && Path::new(&prog).is_file()
    {
        return prog;
    }
    "ninja".into()
}

fn parse_ninja_deps_output(stdout: &str) -> HashMap<String, NinjaDepRecord> {
    let mut records: HashMap<String, NinjaDepRecord> = HashMap::new();
    let mut current_key: Option<String> = None;
    for raw_line in stdout.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            current_key = None;
            continue;
        }
        if let Some(dep_path) = line.strip_prefix("    ") {
            if let Some(ref key) = current_key
                && let Some(rec) = records.get_mut(key)
            {
                rec.raw_deps.push(dep_path.to_owned());
            }
            continue;
        }
        if let Some((target_raw, meta)) = line.split_once(": #deps ") {
            let key = ninja_node_key(target_raw);
            let valid = meta.trim_end().ends_with("(VALID)");
            records.insert(
                key.clone(),
                NinjaDepRecord {
                    valid,
                    raw_deps: Vec::new(),
                },
            );
            current_key = Some(key);
        } else {
            current_key = None;
        }
    }
    records
}

fn resolve_ninja_dep_path(
    abs_build: &Path,
    raw: &str,
    require_on_disk: bool,
) -> Result<(PathBuf, PathBuf), PortError> {
    let path = Path::new(raw);
    let candidate = if path.is_absolute() || has_drive_prefix(raw) {
        path.to_path_buf()
    } else {
        abs_build.join(path)
    };
    if let Ok(canon) = dunce::canonicalize(&candidate) {
        return Ok((canonical_key_from_canonical(canon), candidate));
    }
    if require_on_disk
        || candidate
            .components()
            .any(|comp| matches!(comp, Component::ParentDir))
    {
        return Err(PortError::new(format!(
            "cannot resolve Ninja dependency path {raw:?} against {}; cannot prove freshness",
            abs_build.display()
        )));
    }
    Ok((
        canonical_key_from_canonical(normalize(&candidate)),
        candidate,
    ))
}

pub(super) fn resolve_ninja_depfile_entry(
    abs_build: &Path,
    raw: &str,
) -> Result<(PathBuf, PathBuf), PortError> {
    resolve_ninja_dep_path(abs_build, raw, true)
}

pub(super) fn resolve_ninja_dep_entry(
    abs_build: &Path,
    raw: &str,
) -> Result<(PathBuf, PathBuf), PortError> {
    resolve_ninja_dep_path(abs_build, raw, false)
}
