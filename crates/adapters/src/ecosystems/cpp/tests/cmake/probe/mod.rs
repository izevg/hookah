//! Real compiler dependency verification for compiled objects.
//!
//! When an object file predates a changed input and its recorded dependency list does not directly
//! match that input (or when a direct-hit object has a plausible collapsed symlink/parent alias),
//! the object is verified directly by running its actual compile command with `-M -MT probe -MF -`.
//! Any probe failure, missing compile command, or unmatched budget exhaustion fails closed.

mod alias;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use hookah_application::error::PortError;
use hookah_domain::toolchain::{Arg, CommandSpec};

use crate::ecosystems::cpp::compilation::database::{canonical_key, canonical_key_from_canonical};
use crate::ecosystems::cpp::compilation::driver::has_unsafe_flags;
use crate::ecosystems::cpp::compilation::parse_command_string;
use crate::ecosystems::output::normalize;
use crate::process::ProcessRunner;

use super::{
    effective_recorded_dep_time, has_drive_prefix, is_make_ascii_whitespace,
    join_make_continuations, split_make_dep_words,
};

const MAX_SUSPECT_PROBES: usize = 32;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const TOTAL_PROBE_BUDGET: Duration = Duration::from_secs(15);

/// Outcome of evaluating a compiler `-M` dependency probe for an unmatched compiled object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProbeMatch {
    /// Object does not depend on the changed input.
    NoMatch,
    /// Object depends on the changed input via a lexically collapsed symlink alias and is fresh.
    FreshAlias,
    /// Object depends on the changed input via a collapsed symlink alias and predates an
    /// ambiguous ancestor directory mutation requiring targeted rebuild.
    AmbiguousAlias,
    /// Object depends on the changed input via a collapsed symlink alias whose leaf file was
    /// replaced inside its directory (`ctime`/`mtime` newer alongside parent directory `ctime`,
    /// with no symlink retargeting), repairable once during pre-inspection planning.
    RepairableLeaf,
}

/// Command specification supplied to [`ObjectDepProbeCache`] for running a real `-M` probe.
pub(super) enum ProbeCommand {
    Raw { cwd: PathBuf, command: String },
    Argv { cwd: PathBuf, argv: Vec<String> },
}

struct ProbeDepEntry {
    lexical_key: PathBuf,
    raw_path: PathBuf,
}

/// Request context for verifying a compiled object against a changed input.
pub(super) struct ObjectProbeRequest<'a> {
    pub(super) project_root: &'a Path,
    pub(super) obj_path: &'a Path,
    pub(super) obj_mtime: SystemTime,
    pub(super) input: &'a Path,
    pub(super) input_key: &'a Path,
    pub(super) input_mtime: SystemTime,
    pub(super) historical_deps: Option<&'a BTreeMap<PathBuf, Vec<PathBuf>>>,
    pub(super) test_name: &'a str,
    pub(super) is_direct_hit: bool,
}

/// Per-verification bounded cache of real compiler `-M` dependency probes keyed by canonical
/// compiled object path.
#[derive(Default)]
pub(super) struct ObjectDepProbeCache {
    results: HashMap<PathBuf, Result<BTreeMap<PathBuf, Vec<ProbeDepEntry>>, String>>,
    include_scan: HashMap<PathBuf, bool>,
    probes_run: usize,
    deadline: Option<Instant>,
    project_env: Vec<(String, String)>,
}

impl ObjectDepProbeCache {
    pub(super) fn with_env(project_env: Vec<(String, String)>) -> Self {
        Self {
            project_env,
            ..Self::default()
        }
    }

    pub(super) fn direct_hit_needs_alias_probe(
        &mut self,
        project_root: &Path,
        historical_deps: &BTreeMap<PathBuf, Vec<PathBuf>>,
        input_key: &Path,
    ) -> bool {
        alias::direct_hit_needs_alias_probe(
            &mut self.include_scan,
            project_root,
            historical_deps,
            input_key,
        )
    }

    /// Verifies that `req.obj_path` does NOT depend on `req.input_key` under its current real
    /// compile command, or (when a symlink traversal was lexically collapsed into
    /// `req.historical_deps`) evaluates the shared leaf, symlink, and ancestor freshness metadata.
    pub(super) fn verify_object_excludes_input(
        &mut self,
        req: &ObjectProbeRequest<'_>,
        command_lookup: impl FnOnce() -> Result<ProbeCommand, PortError>,
    ) -> Result<ProbeMatch, PortError> {
        let obj_key = canonical_key(req.obj_path);
        if !self.results.contains_key(&obj_key) {
            let outcome = self.run_probe_for_object(
                req.obj_path,
                req.test_name,
                !req.is_direct_hit,
                command_lookup,
            );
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
        count_against_budget: bool,
        command_lookup: impl FnOnce() -> Result<ProbeCommand, PortError>,
    ) -> Result<BTreeMap<PathBuf, Vec<ProbeDepEntry>>, String> {
        if count_against_budget && self.probes_run >= MAX_SUSPECT_PROBES {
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
        let (cwd, spec) =
            build_probe_command_spec(cmd, remaining.min(PROBE_TIMEOUT), &self.project_env)?;
        if count_against_budget {
            self.probes_run += 1;
        }
        execute_probe_command(&cwd, &spec, deadline)
    }
}

fn build_probe_command_spec(
    cmd: ProbeCommand,
    timeout: Duration,
    project_env: &[(String, String)],
) -> Result<(PathBuf, CommandSpec), String> {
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
    let spec = if project_env.is_empty() {
        spec
    } else {
        spec.with_env(project_env.to_vec())
    };
    Ok((cwd, spec))
}

fn execute_probe_command(
    cwd: &Path,
    spec: &CommandSpec,
    deadline: Instant,
) -> Result<BTreeMap<PathBuf, Vec<ProbeDepEntry>>, String> {
    let output = ProcessRunner
        .run_until(spec, &[], deadline)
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
    parse_dep_probe_output(cwd, &output.stdout)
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
    let mut args = rest.iter();
    while let Some(value) = args.next() {
        let arg = value.as_str();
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
            continue;
        }
        if matches!(arg, "-o" | "-MF" | "-MT" | "-MQ" | "-MJ") {
            if args.next().is_none() {
                return Err(format!(
                    "compile command flag {arg} is missing its argument"
                ));
            }
            continue;
        }
        if !has_joined_output_prefix(arg) {
            out.push(value.clone());
        }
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
) -> Result<ProbeMatch, PortError> {
    let Some(entries) = deps.get(req.input_key) else {
        return Ok(ProbeMatch::NoMatch);
    };
    let collapsed_alias = req.historical_deps.is_some_and(|hist| {
        entries
            .iter()
            .any(|entry| hist.contains_key(&entry.lexical_key))
    });
    if !collapsed_alias {
        return Err(stale_probe_err(req));
    }
    let raw_paths: Vec<PathBuf> = entries.iter().map(|entry| entry.raw_path.clone()).collect();
    let dep_time =
        effective_recorded_dep_time(req.project_root, req.input, req.input_mtime, &raw_paths)?;
    classify_alias_freshness(req, dep_time)
}

fn classify_alias_freshness(
    req: &ObjectProbeRequest<'_>,
    dep_time: super::RecordedDepTime,
) -> Result<ProbeMatch, PortError> {
    let ancestor_changed = dep_time.ancestor_ctime.is_some_and(|ct| ct > req.obj_mtime);
    let symlink_changed = dep_time.symlink_time.is_some_and(|st| st > req.obj_mtime);
    if dep_time.definite_time > req.obj_mtime {
        return if !symlink_changed && ancestor_changed {
            Ok(ProbeMatch::RepairableLeaf)
        } else {
            Err(stale_probe_err(req))
        };
    }
    if ancestor_changed {
        return Ok(ProbeMatch::AmbiguousAlias);
    }
    Ok(ProbeMatch::FreshAlias)
}

pub(super) fn stale_probe_err(req: &ObjectProbeRequest<'_>) -> PortError {
    PortError::new(format!(
        "built artifact {} for ctest {:?} predates changed input {}; compiler dependency verification proved the older object depends on it",
        req.obj_path.display(),
        req.test_name,
        req.input.display()
    ))
}

fn parse_dep_probe_output(
    cwd: &Path,
    stdout: &str,
) -> Result<BTreeMap<PathBuf, Vec<ProbeDepEntry>>, String> {
    let mut deps: BTreeMap<PathBuf, Vec<ProbeDepEntry>> = BTreeMap::new();
    for line in join_make_continuations(stdout) {
        let trimmed = line.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        parse_probe_rule_line(cwd, trimmed, &mut deps)?;
    }
    if deps.is_empty() {
        return Err("compiler -M output produced no resolved dependencies".into());
    }
    Ok(deps)
}

fn parse_probe_rule_line(
    cwd: &Path,
    trimmed: &str,
    deps: &mut BTreeMap<PathBuf, Vec<ProbeDepEntry>>,
) -> Result<(), String> {
    let Some((lhs, rhs)) = split_probe_colon(trimmed) else {
        return Err("compiler -M output did not contain a valid dependency rule".into());
    };
    if split_make_dep_words(lhs).as_slice() != ["probe"] {
        return Err("compiler -M output target did not match expected probe rule".into());
    }
    for raw_dep in split_make_dep_words(rhs) {
        let (key, entry) = resolve_probe_dep_entry(cwd, &raw_dep)?;
        deps.entry(key).or_default().push(entry);
    }
    Ok(())
}

fn resolve_probe_dep_entry(cwd: &Path, raw_dep: &str) -> Result<(PathBuf, ProbeDepEntry), String> {
    let candidate = if Path::new(raw_dep).is_absolute() || has_drive_prefix(raw_dep) {
        PathBuf::from(raw_dep)
    } else {
        cwd.join(raw_dep)
    };
    let canon = dunce::canonicalize(&candidate).map_err(|err| {
        format!(
            "cannot resolve compiler dependency {raw_dep:?} against {}: {err}",
            cwd.display()
        )
    })?;
    let entry = ProbeDepEntry {
        lexical_key: canonical_key(&normalize(&candidate)),
        raw_path: candidate,
    };
    Ok((canonical_key_from_canonical(canon), entry))
}

fn split_probe_colon(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut chars = line.char_indices();
    while let Some((i, ch)) = chars.next() {
        if ch == '\\' {
            chars.next();
            continue;
        }
        if ch == ':' {
            let is_win_drive = i >= 1
                && bytes[i - 1].is_ascii_alphabetic()
                && (i == 1 || bytes[i - 2].is_ascii_whitespace())
                && bytes.get(i + 1).is_some_and(|b| matches!(b, b'/' | b'\\'));
            if is_win_drive {
                continue;
            }
            return Some((&line[..i], chars.as_str()));
        }
    }
    None
}
