use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use hookah_application::ports::ProcessOutput;
use hookah_domain::toolchain::{Arg, CommandSpec};

use crate::ecosystems::cpp::compilation::database::{
    canonical_key_from_canonical, join_entry_path,
};
use crate::ecosystems::cpp::tests::cmake::{is_make_ascii_whitespace, split_make_dep_words};
use crate::process::ProcessRunner;
use crate::store::cache_dir::project_cache_dir;

use super::super::trace::{DiParseResult, parse_di_entered_paths};
use super::{CompileEntry, CompilerDepProbe, HeaderProbeContext};

pub(in super::super) struct TempDepfileGuard(pub(in super::super) PathBuf);

impl Drop for TempDepfileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn allocate_probe_depfile(project_root: &Path) -> Option<TempDepfileGuard> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let base = project_cache_dir(project_root).ok()?;
    fs::create_dir_all(&base).ok()?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    Some(TempDepfileGuard(base.join(format!(
        "header-probe-{}-{nanos}-{seq}.d",
        std::process::id()
    ))))
}

pub(in super::super) fn inject_depfile_flags(dep_args: Vec<String>, depfile: &Path) -> Vec<String> {
    let mut out = Vec::with_capacity(dep_args.len().saturating_add(9));
    let mut inserted = false;
    for arg in dep_args {
        if !inserted && arg == "-w" {
            // Strip `-w` during discovery probes so `-Wgnu-line-marker` is never silenced by
            // command-line warning suppression.
            continue;
        }
        let is_h = !inserted && arg == "-H";
        out.push(arg);
        if is_h {
            out.push("-dI".into());
            out.push("-fshow-skipped-includes".into());
            out.push("-MD".into());
            out.push("-MF".into());
            out.push(depfile.to_string_lossy().into_owned());
            out.push("-MT".into());
            out.push("probe".into());
            out.push("-Wgnu-line-marker".into());
            out.push("-Wno-error=gnu-line-marker".into());
            inserted = true;
        }
    }
    out
}

pub(in super::super) fn run_compiler_dep_probe(
    entry: &CompileEntry,
    driver: &Path,
    dep_args: Vec<String>,
    effective_env: Vec<(String, String)>,
    probe: &HeaderProbeContext<'_>,
) -> CompilerDepProbe {
    let budget = probe.budget();
    let deadline = budget.deadline();
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return CompilerDepProbe::Inconclusive;
    }
    let Some(depfile_guard) = allocate_probe_depfile(&probe.project_root) else {
        return CompilerDepProbe::Inconclusive;
    };
    let run_args = inject_depfile_flags(dep_args, &depfile_guard.0);
    let timeout = remaining.min(probe.per_probe_timeout);
    let spec = CommandSpec::new(
        driver.to_string_lossy(),
        run_args.into_iter().map(Arg::Literal).collect(),
        &entry.directory,
        timeout,
    )
    .with_env(effective_env);
    let run_result = match probe.runner {
        Some(custom) => custom.run(&spec, &[]),
        None => ProcessRunner.run_until(&spec, &[], deadline),
    };
    let Ok(output) = run_result else {
        return CompilerDepProbe::Inconclusive;
    };
    interpret_probe_output(entry, &output, &depfile_guard.0)
}

fn interpret_probe_output(
    entry: &CompileEntry,
    output: &ProcessOutput,
    depfile: &Path,
) -> CompilerDepProbe {
    if output.timed_out
        || output.output_incomplete
        || stderr_has_gnu_line_marker_warning(&output.stderr)
    {
        return CompilerDepProbe::Inconclusive;
    }
    let opened_keys = fs::read_to_string(depfile)
        .ok()
        .and_then(|text| parse_make_depfile_keys(&entry.directory, &text));
    if output.exit_code == Some(0) && opened_keys.is_none() {
        return CompilerDepProbe::Inconclusive;
    }
    let di_parsed = parse_di_entered_paths(&output.stdout);
    if di_parsed.has_conflict {
        return CompilerDepProbe::Inconclusive;
    }
    if output.exit_code == Some(0) {
        reconcile_complete_probe(entry, &di_parsed, &output.stderr, opened_keys.as_ref())
    } else {
        reconcile_partial_probe(entry, &di_parsed, opened_keys.as_ref())
    }
}

fn canonicalize_probe_path(directory: &Path, raw: &str) -> Option<PathBuf> {
    let joined = join_entry_path(directory, raw);
    dunce::canonicalize(&joined)
        .ok()
        .map(canonical_key_from_canonical)
}

fn record_spelling(deps: &mut BTreeMap<PathBuf, Vec<String>>, key: PathBuf, raw: String) {
    let spellings = deps.entry(key).or_default();
    if !spellings.contains(&raw) {
        spellings.push(raw);
    }
}

pub(in super::super) fn reconcile_complete_probe(
    entry: &CompileEntry,
    di_parsed: &DiParseResult,
    stderr: &str,
    opened_keys: Option<&BTreeSet<PathBuf>>,
) -> CompilerDepProbe {
    let h_entries = parse_include_trace_entries(stderr);
    if h_entries.len() != di_parsed.source_events.len() {
        return CompilerDepProbe::Inconclusive;
    }
    let mut deps: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for cmd_path in &di_parsed.cmd_entered {
        let Some(key) = canonicalize_probe_path(&entry.directory, cmd_path) else {
            return CompilerDepProbe::Inconclusive;
        };
        if opened_keys.is_some_and(|opened| !opened.contains(&key)) {
            return CompilerDepProbe::Inconclusive;
        }
        record_spelling(&mut deps, key, cmd_path.clone());
    }
    for (event, (h_depth, h_path)) in di_parsed.source_events.iter().zip(h_entries) {
        if h_depth != event.depth {
            return CompilerDepProbe::Inconclusive;
        }
        let Some(h_key) = canonicalize_probe_path(&entry.directory, &h_path) else {
            return CompilerDepProbe::Inconclusive;
        };
        if let Some(ref di_path) = event.entered_path {
            let Some(di_key) = canonicalize_probe_path(&entry.directory, di_path) else {
                return CompilerDepProbe::Inconclusive;
            };
            if di_key != h_key || opened_keys.is_some_and(|opened| !opened.contains(&di_key)) {
                return CompilerDepProbe::Inconclusive;
            }
            record_spelling(&mut deps, di_key.clone(), di_path.clone());
            record_spelling(&mut deps, di_key, h_path);
        }
    }
    CompilerDepProbe::Complete {
        deps,
        inconclusive: BTreeSet::new(),
    }
}

pub(in super::super) fn reconcile_partial_probe(
    entry: &CompileEntry,
    di_parsed: &DiParseResult,
    opened_keys: Option<&BTreeSet<PathBuf>>,
) -> CompilerDepProbe {
    let mut deps: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    let all_entered = di_parsed.cmd_entered.iter().chain(
        di_parsed
            .source_events
            .iter()
            .filter_map(|e| e.entered_path.as_ref()),
    );
    for raw in all_entered {
        let Some(key) = canonicalize_probe_path(&entry.directory, raw) else {
            return CompilerDepProbe::Inconclusive;
        };
        if opened_keys.is_some_and(|opened| !opened.contains(&key)) {
            return CompilerDepProbe::Inconclusive;
        }
        record_spelling(&mut deps, key, raw.clone());
    }
    CompilerDepProbe::Partial(deps)
}

fn stderr_has_gnu_line_marker_warning(stderr: &str) -> bool {
    stderr
        .lines()
        .any(|line| line.contains("[-Wgnu-line-marker]"))
}

pub(in super::super) fn parse_make_depfile_keys(
    directory: &Path,
    dep_text: &str,
) -> Option<BTreeSet<PathBuf>> {
    let mut joined = String::with_capacity(dep_text.len());
    for raw_line in dep_text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(prefix) = line.strip_suffix('\\') {
            joined.push_str(prefix);
            joined.push(' ');
        } else {
            joined.push_str(line);
            joined.push('\n');
        }
    }
    let mut keys = BTreeSet::new();
    let mut saw_probe_rule = false;
    for line in joined.lines() {
        let trimmed = line.trim_matches(is_make_ascii_whitespace);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (lhs, rhs) = split_depfile_colon(trimmed)?;
        let lhs_words = split_make_dep_words(lhs);
        if lhs_words.as_slice() != ["probe"] {
            return None;
        }
        saw_probe_rule = true;
        for word in split_make_dep_words(rhs) {
            let path = join_entry_path(directory, &word);
            let canon = dunce::canonicalize(&path).ok()?;
            keys.insert(canonical_key_from_canonical(canon));
        }
    }
    saw_probe_rule.then_some(keys)
}

pub(in super::super) fn split_depfile_colon(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut chars = line.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if ch == '\\' {
            chars.next();
        } else if ch == ':' {
            let drive = match &bytes[..i] {
                [letter] => letter.is_ascii_alphabetic(),
                [.., space, letter] => space.is_ascii_whitespace() && letter.is_ascii_alphabetic(),
                _ => false,
            };
            if drive && matches!(chars.peek(), Some((_, '/' | '\\'))) {
                continue;
            }
            return Some((&line[..i], &line[i + 1..]));
        }
    }
    None
}

/// Parses Clang `-H` include trace lines (`^(\.+) (<raw_path>)$`) from stderr without any Make
/// unescaping, preserving `(depth, raw_path)` verbatim while skipping macOS SDK `SDKSettings.json`
/// metadata entries.
pub(in super::super) fn parse_include_trace_entries(stderr: &str) -> Vec<(usize, String)> {
    let mut entries = Vec::new();
    for raw_line in stderr.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let dot_count = line.bytes().take_while(|&b| b == b'.').count();
        if dot_count == 0 {
            continue;
        }
        if let Some(path) = line[dot_count..].strip_prefix(' ')
            && !path.is_empty()
            && !is_sdk_metadata_trace_entry(path)
        {
            entries.push((dot_count, path.to_owned()));
        }
    }
    entries
}

fn is_sdk_metadata_trace_entry(raw: &str) -> bool {
    Path::new(raw)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "SDKSettings.json")
}
