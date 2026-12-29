//! Real compiler dependency verification for older compiled objects.
//!
//! When an object file predates a changed input and its recorded dependency list does not directly
//! match that input, the object is verified directly by running its actual compile command with
//! `-M -MT probe -MF -`. Any probe failure, missing compile command, or budget exhaustion fails
//! closed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use hookah_application::error::PortError;
use hookah_domain::toolchain::{Arg, CommandSpec};

use crate::ecosystems::cpp::compilation::database::{canonical_key, canonical_key_from_canonical};
use crate::ecosystems::cpp::compilation::driver::has_unsafe_flags;
use crate::ecosystems::cpp::compilation::parse_command_string;
use crate::ecosystems::output::normalize;
use crate::process::ProcessRunner;

use super::{
    has_drive_prefix, is_make_ascii_whitespace, join_make_continuations, split_make_dep_words,
};

const MAX_SUSPECT_PROBES: usize = 32;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const TOTAL_PROBE_BUDGET: Duration = Duration::from_secs(15);

/// Command specification supplied to [`ObjectDepProbeCache`] for running a real `-M` probe.
pub(super) enum ProbeCommand {
    Raw { cwd: PathBuf, command: String },
    Argv { cwd: PathBuf, argv: Vec<String> },
}

struct ProbeDepEntry {
    lexical_key: PathBuf,
    symlink_mtime: Option<SystemTime>,
}

/// Request context for verifying an unmatched compiled object against a changed input.
pub(super) struct ObjectProbeRequest<'a> {
    pub(super) obj_path: &'a Path,
    pub(super) obj_mtime: SystemTime,
    pub(super) input: &'a Path,
    pub(super) input_key: &'a Path,
    pub(super) input_mtime: SystemTime,
    pub(super) historical_deps: Option<&'a BTreeSet<PathBuf>>,
    pub(super) test_name: &'a str,
}

/// Per-verification bounded cache of real compiler `-M` dependency probes keyed by canonical
/// compiled object path.
#[derive(Default)]
pub(super) struct ObjectDepProbeCache {
    results: HashMap<PathBuf, Result<BTreeMap<PathBuf, Vec<ProbeDepEntry>>, String>>,
    probes_run: usize,
    deadline: Option<Instant>,
}

impl ObjectDepProbeCache {
    /// Verifies that `req.obj_path` does NOT depend on `req.input_key` under its current real
    /// compile command, or (when a symlink traversal was lexically collapsed into
    /// `req.historical_deps`) proves that `req.obj_mtime` is fresh relative to both `req.input_mtime`
    /// and any traversed symlink. Returns `Ok(true)` when a symlink-alias match was proven fresh
    /// (so the caller can verify downstream link artifacts), `Ok(false)` when `obj_path` does not
    /// depend on `input_key`, and `Err` otherwise.
    pub(super) fn verify_object_excludes_input(
        &mut self,
        req: &ObjectProbeRequest<'_>,
        command_lookup: impl FnOnce() -> Result<ProbeCommand, PortError>,
    ) -> Result<bool, PortError> {
        let obj_key = canonical_key(req.obj_path);
        if !self.results.contains_key(&obj_key) {
            let outcome = self.run_probe_for_object(req.obj_path, req.test_name, command_lookup);
            self.results.insert(obj_key.clone(), outcome);
        }
        match self.results.get(&obj_key) {
            Some(Ok(deps)) => evaluate_probe_match(req, deps),
            Some(Err(reason)) => Err(PortError::new(format!(
                "built artifact {} for ctest {:?} predates changed input {}; cannot prove freshness: {reason}",
                req.obj_path.display(),
                req.test_name,
                req.input.display()
            ))),
            None => Err(PortError::new(format!(
                "built artifact {} for ctest {:?} predates changed input {}; compiler dependency probe result unavailable",
                req.obj_path.display(),
                req.test_name,
                req.input.display()
            ))),
        }
    }

    fn run_probe_for_object(
        &mut self,
        obj_path: &Path,
        test_name: &str,
        command_lookup: impl FnOnce() -> Result<ProbeCommand, PortError>,
    ) -> Result<BTreeMap<PathBuf, Vec<ProbeDepEntry>>, String> {
        if self.probes_run >= MAX_SUSPECT_PROBES {
            return Err(format!(
                "older object dependency probe budget ({MAX_SUSPECT_PROBES}) exhausted for ctest {test_name:?}"
            ));
        }
        let deadline = *self
            .deadline
            .get_or_insert_with(|| Instant::now() + TOTAL_PROBE_BUDGET);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "older object dependency probe time budget exhausted for {}",
                obj_path.display()
            ));
        }
        let cmd = command_lookup().map_err(|err| err.message().to_owned())?;
        let timeout = remaining.min(PROBE_TIMEOUT);
        let (cwd, spec) = match cmd {
            ProbeCommand::Raw { cwd, command } => {
                let spec = build_dep_probe_spec(&cwd, &command, timeout)?;
                (cwd, spec)
            }
            ProbeCommand::Argv { cwd, argv } => {
                let spec = build_dep_probe_spec_from_argv(&cwd, &argv, timeout)?;
                (cwd, spec)
            }
        };
        self.probes_run += 1;
        let output = ProcessRunner
            .run_until(&spec, &[], deadline)
            .map_err(|err| format!("compiler dependency probe failed to start: {err}"))?;
        if output.timed_out || output.output_incomplete {
            return Err("compiler dependency probe timed out or returned incomplete output".into());
        }
        if output.exit_code != Some(0) {
            return Err(format!(
                "compiler dependency probe exited with {:?}",
                output.exit_code
            ));
        }
        parse_dep_probe_output(&cwd, &output.stdout)
    }
}

fn build_dep_probe_spec(
    cwd: &Path,
    raw_command: &str,
    timeout: Duration,
) -> Result<CommandSpec, String> {
    let argv = parse_command_string(raw_command)
        .map_err(|err| format!("cannot parse compile command: {err}"))?;
    build_dep_probe_spec_from_argv(cwd, &argv, timeout)
}

fn build_dep_probe_spec_from_argv(
    cwd: &Path,
    argv: &[String],
    timeout: Duration,
) -> Result<CommandSpec, String> {
    let Some((program, rest)) = argv.split_first() else {
        return Err("compile command is empty".into());
    };
    if contains_shell_op(argv) || has_unsafe_flags(argv) {
        return Err("compile command contains unsupported shell or compiler flags".into());
    }
    let mut args = strip_compile_output_flags(rest)?;
    args.push("-M".into());
    args.push("-MT".into());
    args.push("probe".into());
    args.push("-MF".into());
    args.push("-".into());
    Ok(CommandSpec::new(
        program.clone(),
        args.into_iter().map(Arg::Literal).collect(),
        cwd,
        timeout,
    ))
}

fn contains_shell_op(argv: &[String]) -> bool {
    argv.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "&&" | "||" | ";" | "|" | ">" | "<" | ">>" | "&"
        ) || arg.contains("$(")
            || arg.contains('`')
    })
}

fn strip_compile_output_flags(rest: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(rest.len() + 5);
    let mut idx = 0usize;
    while idx < rest.len() {
        let arg = rest[idx].as_str();
        if matches!(
            arg,
            "-c" | "-S"
                | "-E"
                | "-H"
                | "-M"
                | "-MM"
                | "-MD"
                | "-MMD"
                | "-MP"
                | "-MG"
                | "-MV"
                | "-fsyntax-only"
        ) {
            idx += 1;
            continue;
        }
        if matches!(arg, "-o" | "-MF" | "-MT" | "-MQ" | "-MJ") {
            if idx + 1 >= rest.len() {
                return Err(format!(
                    "compile command flag {arg} is missing its argument"
                ));
            }
            idx += 2;
            continue;
        }
        if has_joined_output_prefix(arg) {
            idx += 1;
            continue;
        }
        out.push(rest[idx].clone());
        idx += 1;
    }
    Ok(out)
}

fn has_joined_output_prefix(arg: &str) -> bool {
    ["-o", "-MF", "-MT", "-MQ", "-MJ"]
        .iter()
        .any(|prefix| arg.starts_with(prefix) && arg.len() > prefix.len())
}

fn evaluate_probe_match(
    req: &ObjectProbeRequest<'_>,
    deps: &BTreeMap<PathBuf, Vec<ProbeDepEntry>>,
) -> Result<bool, PortError> {
    let Some(entries) = deps.get(req.input_key) else {
        return Ok(false);
    };
    let collapsed_alias = req.historical_deps.is_some_and(|hist| {
        entries
            .iter()
            .any(|entry| hist.contains(&entry.lexical_key))
    });
    let effective_time = entries
        .iter()
        .filter_map(|entry| entry.symlink_mtime)
        .fold(req.input_mtime, SystemTime::max);
    if !collapsed_alias || effective_time > req.obj_mtime {
        return Err(PortError::new(format!(
            "built artifact {} for ctest {:?} predates changed input {}; compiler dependency verification proved the older object depends on it",
            req.obj_path.display(),
            req.test_name,
            req.input.display()
        )));
    }
    Ok(true)
}

fn parse_dep_probe_output(
    cwd: &Path,
    stdout: &str,
) -> Result<BTreeMap<PathBuf, Vec<ProbeDepEntry>>, String> {
    let mut deps: BTreeMap<PathBuf, Vec<ProbeDepEntry>> = BTreeMap::new();
    let mut saw_probe = false;
    for line in join_make_continuations(stdout) {
        let trimmed = line.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((lhs, rhs)) = split_probe_colon(trimmed) else {
            return Err("compiler -M output did not contain a valid dependency rule".into());
        };
        if split_make_dep_words(lhs).as_slice() != ["probe"] {
            return Err("compiler -M output target did not match expected probe rule".into());
        }
        saw_probe = true;
        for raw_dep in split_make_dep_words(rhs) {
            let candidate = if Path::new(&raw_dep).is_absolute() || has_drive_prefix(&raw_dep) {
                PathBuf::from(&raw_dep)
            } else {
                cwd.join(&raw_dep)
            };
            let canon = dunce::canonicalize(&candidate).map_err(|err| {
                format!(
                    "cannot resolve compiler dependency {raw_dep:?} against {}: {err}",
                    cwd.display()
                )
            })?;
            let entry = ProbeDepEntry {
                lexical_key: canonical_key(&normalize(&candidate)),
                symlink_mtime: latest_symlink_mtime_along(&candidate),
            };
            deps.entry(canonical_key_from_canonical(canon))
                .or_default()
                .push(entry);
        }
    }
    if !saw_probe || deps.is_empty() {
        return Err("compiler -M output produced no resolved dependencies".into());
    }
    Ok(deps)
}

fn latest_symlink_mtime_along(path: &Path) -> Option<SystemTime> {
    let mut cur = PathBuf::new();
    let mut latest: Option<SystemTime> = None;
    for comp in path.components() {
        cur.push(comp);
        if !matches!(comp, Component::Normal(_)) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&cur)
            && meta.file_type().is_symlink()
            && let Ok(mt) = meta.modified()
        {
            latest = Some(latest.map_or(mt, |prev| prev.max(mt)));
        }
    }
    latest
}

fn split_probe_colon(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b':' {
            let is_win_drive = i >= 1
                && bytes[i - 1].is_ascii_alphabetic()
                && (i == 1 || bytes[i - 2].is_ascii_whitespace())
                && bytes.get(i + 1).is_some_and(|b| matches!(b, b'/' | b'\\'));
            if is_win_drive {
                i += 1;
                continue;
            }
            return Some((&line[..i], &line[i + 1..]));
        }
        i += 1;
    }
    None
}
