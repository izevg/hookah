//! Ninja and Ninja Multi-Config build-graph validation, dependency queries, and post-build
//! freshness checking with compiler dependency verification for older compiled objects.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use hookah_application::error::PortError;
use hookah_application::ports::CheckRunner;
use hookah_domain::toolchain::{Arg, CommandSpec};
use serde::Deserialize;

use crate::ecosystems::cpp::compilation::database::{canonical_key, canonical_key_from_canonical};
use crate::ecosystems::output::normalize;
use crate::process::ProcessRunner;

use super::probe::{ObjectDepProbeCache, ObjectProbeRequest, ProbeCommand, ProbeMatch};
use super::{
    FreshnessCheck, FreshnessOutcome, INSPECT_TIMEOUT, RecordedDepTime, artifact_matches_abs,
    effective_recorded_dep_time, has_drive_prefix, input_modified_time, is_make_ascii_whitespace,
    is_safe_removable_object, parse_cmake_cache_value, resolve_build_artifact,
    resolve_existing_executable, same_target_token,
};

pub(super) struct NinjaBuildEdge {
    pub(super) outputs: Vec<String>,
    pub(super) implicit_outputs: Vec<String>,
    pub(super) rule: String,
    pub(super) inputs: Vec<String>,
    pub(super) implicit_inputs: Vec<String>,
    pub(super) order_only_inputs: Vec<String>,
    pub(super) has_depfile: bool,
}

pub(super) struct NinjaDepRecord {
    pub(super) valid: bool,
    pub(super) raw_deps: Vec<String>,
}

pub(super) struct NinjaSnapshot {
    pub(super) ninja_path: PathBuf,
    pub(super) edges: Vec<NinjaBuildEdge>,
    pub(super) producers: HashMap<String, Vec<usize>>,
    pub(super) deps: Option<HashMap<String, NinjaDepRecord>>,
    pub(super) compdb: Option<HashMap<String, (PathBuf, String)>>,
}

impl NinjaSnapshot {
    pub(super) fn load(abs_build: &Path, ninja_path: PathBuf) -> Result<Self, PortError> {
        let edges = load_ninja_build_edges(abs_build, &ninja_path)?;
        let mut producers: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, edge) in edges.iter().enumerate() {
            for out in edge.outputs.iter().chain(&edge.implicit_outputs) {
                producers.entry(ninja_node_key(out)).or_default().push(idx);
            }
        }
        Ok(Self {
            ninja_path,
            edges,
            producers,
            deps: None,
            compdb: None,
        })
    }

    fn ensure_compdb(
        &mut self,
        abs_build: &Path,
    ) -> Result<&HashMap<String, (PathBuf, String)>, PortError> {
        if self.compdb.is_none() {
            self.compdb = Some(query_ninja_compdb(abs_build, &self.ninja_path)?);
        }
        self.compdb
            .as_ref()
            .ok_or_else(|| PortError::new("failed to cache Ninja compdb"))
    }
}

pub(super) fn ninja_multi_config_manifest_path(
    abs_build: &Path,
    configuration: Option<&str>,
) -> Result<PathBuf, PortError> {
    if let Some(cfg) = configuration {
        let multi = abs_build.join(format!("build-{cfg}.ninja"));
        if multi.is_file() {
            return Ok(multi);
        }
        return Err(PortError::new(format!(
            "active Ninja Multi-Config generator is missing {} for configuration {cfg:?}",
            multi.display()
        )));
    }
    let single = abs_build.join("build.ninja");
    if single.is_file() {
        return Ok(single);
    }
    Err(PortError::new(format!(
        "active Ninja Multi-Config generator is missing {}",
        single.display()
    )))
}

pub(super) fn verify_ninja_target(
    abs_build: &Path,
    ninja_path: &Path,
    target: &str,
    expected_abs: Option<&Path>,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    let edges = load_ninja_build_edges(abs_build, ninja_path)?;
    verify_ninja_target_in_edges(
        abs_build,
        ninja_path,
        &edges,
        target,
        expected_abs,
        configuration,
    )
}

pub(super) fn verify_ninja_target_in_edges(
    abs_build: &Path,
    ninja_path: &Path,
    edges: &[NinjaBuildEdge],
    target: &str,
    expected_abs: Option<&Path>,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    let has_edge = edges.iter().any(|edge| {
        !edge.rule.contains("_COMPILER__")
            && edge
                .outputs
                .iter()
                .any(|out| ninja_output_names_target(out, target, configuration))
    });
    if !has_edge {
        return Err(PortError::new(format!(
            "CMake target {target:?} is not defined in {}",
            ninja_path.display()
        )));
    }
    if let Some(expected_exe) = expected_abs {
        verify_ninja_artifact_edges(abs_build, edges, target, expected_exe, configuration)?;
    }
    Ok(())
}

fn load_ninja_build_edges(
    abs_build: &Path,
    ninja_path: &Path,
) -> Result<Vec<NinjaBuildEdge>, PortError> {
    const MAX_NINJA_FILES: usize = 4_096;
    let build_key = canonical_key(abs_build);
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(canonical_key(ninja_path));
    queue.push_back(ninja_path.to_path_buf());
    let mut edges = Vec::new();
    while let Some(path) = queue.pop_front() {
        let text = fs::read_to_string(&path)
            .map_err(|err| PortError::new(format!("cannot read {}: {err}", path.display())))?;
        let includes = parse_ninja_manifest_into(&text, &mut edges);
        for inc in includes {
            let resolved = resolve_build_artifact(abs_build, &inc);
            let key = canonical_key(&resolved);
            if key.starts_with(&build_key) && resolved.is_file() && visited.insert(key) {
                if visited.len() > MAX_NINJA_FILES {
                    return Err(PortError::new(format!(
                        "Ninja build manifest include graph exceeds {MAX_NINJA_FILES} files; cannot verify build graph"
                    )));
                }
                queue.push_back(resolved);
            }
        }
    }
    Ok(edges)
}

fn parse_ninja_manifest_into(ninja_text: &str, edges: &mut Vec<NinjaBuildEdge>) -> Vec<String> {
    let mut includes = Vec::new();
    let mut lines = ninja_text.lines().peekable();
    let mut in_build_edge = false;
    while let Some(raw_line) = lines.next() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if in_build_edge && (line.starts_with(' ') || line.starts_with('\t')) {
            let trimmed = line.trim_start_matches([' ', '\t']);
            if let Some(rest) = trimmed.strip_prefix("DEP_FILE")
                && rest.trim_start_matches([' ', '\t']).starts_with('=')
                && let Some(last) = edges.last_mut()
            {
                last.has_depfile = true;
            }
            continue;
        }
        let is_build = line.starts_with("build ");
        let is_include = line.starts_with("include ") || line.starts_with("subninja ");
        if !is_build && !is_include {
            in_build_edge = false;
            continue;
        }
        let mut stmt = line.to_owned();
        while ends_with_unescaped_dollar(&stmt) {
            stmt.pop();
            let Some(next) = lines.next() else {
                break;
            };
            let next_clean = next
                .strip_suffix('\r')
                .unwrap_or(next)
                .trim_start_matches([' ', '\t']);
            stmt.push_str(next_clean);
        }
        if is_build {
            if let Some(edge) = parse_one_ninja_edge(&stmt) {
                edges.push(edge);
                in_build_edge = true;
            } else {
                in_build_edge = false;
            }
        } else {
            in_build_edge = false;
            if let Some(rest) = stmt
                .strip_prefix("include ")
                .or_else(|| stmt.strip_prefix("subninja "))
                && let Some(path) = split_ninja_words(rest).into_iter().next()
            {
                includes.push(path);
            }
        }
    }
    includes
}

fn ends_with_unescaped_dollar(line: &str) -> bool {
    let trailing_dollars = line.bytes().rev().take_while(|&b| b == b'$').count();
    trailing_dollars % 2 == 1
}

fn parse_one_ninja_edge(stmt: &str) -> Option<NinjaBuildEdge> {
    let rest = stmt.strip_prefix("build ")?;
    let (lhs, rhs) = split_first_unescaped(rest, ':')?;
    let (explicit_lhs, implicit_lhs) = split_first_unescaped(lhs, '|').unwrap_or((lhs, ""));
    let outputs = split_ninja_words(explicit_lhs);
    if outputs.is_empty() {
        return None;
    }
    let implicit_outputs = split_ninja_words(implicit_lhs);
    let (before_order, order_only_str) =
        split_first_unescaped_pair(rhs, '|', '|').unwrap_or((rhs, ""));
    let (explicit_rhs, implicit_rhs) =
        split_first_unescaped(before_order, '|').unwrap_or((before_order, ""));
    let mut rhs_words = split_ninja_words(explicit_rhs).into_iter();
    let rule = rhs_words.next()?;
    let inputs = rhs_words.collect();
    let implicit_inputs = split_ninja_words(implicit_rhs);
    let order_only_inputs = split_ninja_words(order_only_str);
    Some(NinjaBuildEdge {
        outputs,
        implicit_outputs,
        rule,
        inputs,
        implicit_inputs,
        order_only_inputs,
        has_depfile: false,
    })
}

fn split_first_unescaped_pair(input: &str, first: char, second: char) -> Option<(&str, &str)> {
    let mut iter = input.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if ch == '$' {
            iter.next();
        } else if ch == first
            && let Some(&(next_idx, next_ch)) = iter.peek()
            && next_ch == second
        {
            return Some((&input[..idx], &input[next_idx + next_ch.len_utf8()..]));
        }
    }
    None
}

fn split_first_unescaped(input: &str, needle: char) -> Option<(&str, &str)> {
    let mut iter = input.char_indices();
    while let Some((idx, ch)) = iter.next() {
        if ch == '$' {
            iter.next();
        } else if ch == needle {
            return Some((&input[..idx], &input[idx + ch.len_utf8()..]));
        }
    }
    None
}

fn split_ninja_words(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '$' {
            if let Some(escaped) = chars.next() {
                cur.push(escaped);
            }
        } else if is_make_ascii_whitespace(ch) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn ninja_output_names_target(out: &str, target: &str, configuration: Option<&str>) -> bool {
    let norm = out.replace('\\', "/");
    if same_target_token(&norm, target) || norm.ends_with(&format!("/{target}")) {
        return true;
    }
    if let Some(cfg) = configuration {
        let qualified = format!("{target}:{cfg}");
        if same_target_token(&norm, &qualified) {
            return true;
        }
    }
    false
}

fn verify_ninja_artifact_edges(
    abs_build: &Path,
    edges: &[NinjaBuildEdge],
    target: &str,
    expected_abs: &Path,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    const MAX_ALIAS_DEPTH: usize = 8;
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut visited = BTreeSet::new();
    visited.insert(ninja_node_key(target));
    queue.push_back((target.to_owned(), 0));
    if let Some(cfg) = configuration {
        let qualified = format!("{target}:{cfg}");
        if visited.insert(ninja_node_key(&qualified)) {
            queue.push_back((qualified, 0));
        }
    }
    let mut observed = BTreeSet::new();
    while let Some((node, depth)) = queue.pop_front() {
        for edge in edges {
            if edge.rule.contains("_COMPILER__")
                || !edge
                    .outputs
                    .iter()
                    .any(|out| ninja_edge_output_matches_node(out, &node))
            {
                continue;
            }
            if edge.rule == "phony" {
                for dep in &edge.inputs {
                    if depth < MAX_ALIAS_DEPTH && visited.insert(ninja_node_key(dep)) {
                        queue.push_back((dep.clone(), depth + 1));
                    }
                }
            } else {
                for out in &edge.outputs {
                    if artifact_matches_abs(abs_build, out, expected_abs) {
                        return Ok(());
                    }
                    observed.insert(out.clone());
                }
            }
        }
    }
    if observed.is_empty() {
        return Err(PortError::new(format!(
            "CMake target {target:?} has no concrete Ninja producing rule matching mapped executable {}",
            expected_abs.display()
        )));
    }
    let list: Vec<String> = observed.into_iter().collect();
    Err(PortError::new(format!(
        "CMake target {target:?} produces {} instead of mapped executable {}",
        list.join(", "),
        expected_abs.display()
    )))
}

fn ninja_edge_output_matches_node(out: &str, node: &str) -> bool {
    let out_key = ninja_node_key(out);
    let node_key = ninja_node_key(node);
    if out_key == node_key {
        return true;
    }
    if cfg!(windows) && !out_key.starts_with("cfg:") && !node_key.starts_with("cfg:") {
        return out_key == format!("{node_key}.exe") || format!("{out_key}.exe") == node_key;
    }
    false
}

/// Computes Ninja's own lexical node identity, keeping relative nodes (`rel:...`), absolute
/// nodes (`abs:...`), and config-qualified targets (`cfg:...`) strictly disjoint.
pub(super) fn ninja_node_key(raw: &str) -> String {
    let norm = if cfg!(windows) {
        raw.replace('\\', "/")
    } else {
        raw.to_owned()
    };
    if is_config_qualified_node(&norm) {
        let body = if cfg!(windows) {
            norm.to_ascii_lowercase()
        } else {
            norm
        };
        return format!("cfg:{body}");
    }
    let is_abs = norm.starts_with('/') || (cfg!(windows) && has_drive_prefix(&norm));
    let collapsed = ninja_canonicalize_lexical(&norm, is_abs);
    let body = if cfg!(windows) {
        collapsed.to_ascii_lowercase()
    } else {
        collapsed
    };
    if is_abs {
        format!("abs:{body}")
    } else {
        format!("rel:{body}")
    }
}

fn ninja_canonicalize_lexical(norm: &str, is_abs: bool) -> String {
    if is_abs {
        let (prefix, rest) = if has_drive_prefix(norm) {
            (&norm[..2], &norm[2..])
        } else {
            ("", norm)
        };
        let mut parts: Vec<&str> = Vec::new();
        for seg in rest.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        return format!("{prefix}/{}", parts.join("/"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in norm.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|&last| last != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

fn is_config_qualified_node(norm: &str) -> bool {
    norm.contains(':') && !Path::new(norm).is_absolute() && !has_drive_prefix(norm)
}

pub(super) fn verify_ninja_freshness(
    req: &FreshnessCheck<'_>,
    configuration: Option<&str>,
    resolved_exe: Option<&Path>,
    snap: &mut NinjaSnapshot,
    probe_cache: &mut ObjectDepProbeCache,
) -> Result<FreshnessOutcome, PortError> {
    let exe_mtime =
        match resolved_exe {
            Some(exe) => Some(fs::metadata(exe).and_then(|meta| meta.modified()).map_err(
                |err| {
                    PortError::new(format!(
                        "cannot read timestamp of built executable {} for ctest {:?}: {err}",
                        exe.display(),
                        req.name
                    ))
                },
            )?),
            None => None,
        };
    let active_edges = collect_active_ninja_edges(
        req.abs_build,
        snap,
        req.target,
        configuration,
        resolved_exe,
        req.name,
    )?;
    let needs_dep_query = active_edges
        .iter()
        .any(|&ei| snap.edges[ei].rule != "phony" && snap.edges[ei].has_depfile);
    if needs_dep_query && snap.deps.is_none() {
        snap.deps = Some(query_ninja_deps(req.abs_build, &snap.ninja_path)?);
    }
    let (edge_dep_keys, data_flow_consumers) =
        build_ninja_dep_index(req.abs_build, snap, &active_edges, req.name)?;
    let required_artifacts = collect_required_ninja_artifacts(
        req.abs_build,
        &snap.edges,
        &active_edges,
        resolved_exe,
        req.name,
    )?;
    let graph = NinjaFreshnessGraph {
        active_edges: &active_edges,
        edge_dep_keys: &edge_dep_keys,
        data_flow_consumers: &data_flow_consumers,
        required_artifacts: &required_artifacts,
        resolved_exe,
        exe_mtime,
    };

    let mut outcome = FreshnessOutcome::default();
    for input in req.matched_inputs {
        verify_ninja_input_freshness(req, snap, &graph, input, probe_cache, &mut outcome)?;
    }
    Ok(outcome)
}

/// Returns `true` when `target` has a data-flow path (excluding order-only edges) from any object
/// in `ambiguous_objects` to a concrete root output of `target`.
pub(super) fn target_consumes_any_object(
    abs_build: &Path,
    snap: &NinjaSnapshot,
    target: &str,
    configuration: Option<&str>,
    explicit_exe: Option<&Path>,
    ambiguous_objects: &BTreeSet<PathBuf>,
    name: &str,
) -> Result<bool, PortError> {
    let active_edges =
        collect_active_ninja_edges(abs_build, snap, target, configuration, explicit_exe, name)?;
    let root_outputs = collect_ninja_root_outputs(snap, target, configuration);
    let (data_flow_consumers, mut queue, mut seen) =
        seed_ninja_object_consumers(abs_build, snap, &active_edges, ambiguous_objects);
    while let Some(ei) = queue.pop_front() {
        let producer = &snap.edges[ei];
        for out in producer.outputs.iter().chain(&producer.implicit_outputs) {
            let Some(consumers) = data_flow_consumers.get(&ninja_node_key(out)) else {
                continue;
            };
            for &ci in consumers {
                if seen.insert(ci) {
                    if edge_produces_root_output(
                        abs_build,
                        &snap.edges[ci],
                        &root_outputs,
                        explicit_exe,
                    ) {
                        return Ok(true);
                    }
                    queue.push_back(ci);
                }
            }
        }
    }
    Ok(false)
}

fn collect_ninja_root_outputs(
    snap: &NinjaSnapshot,
    target: &str,
    configuration: Option<&str>,
) -> BTreeSet<String> {
    const MAX_ALIAS_DEPTH: usize = 8;
    let mut queue = VecDeque::new();
    let mut visited = BTreeSet::new();
    let mut outputs = BTreeSet::new();
    let root_key = ninja_node_key(target);
    visited.insert(root_key.clone());
    queue.push_back((root_key, 0usize));
    if let Some(cfg) = configuration {
        let qkey = ninja_node_key(&format!("{target}:{cfg}"));
        if visited.insert(qkey.clone()) {
            queue.push_back((qkey, 0));
        }
    }
    while let Some((node, depth)) = queue.pop_front() {
        let Some(indices) = snap.producers.get(&node) else {
            continue;
        };
        for &ei in indices {
            let edge = &snap.edges[ei];
            if edge.rule == "phony" {
                for dep in &edge.inputs {
                    let dep_key = ninja_node_key(dep);
                    if depth < MAX_ALIAS_DEPTH && visited.insert(dep_key.clone()) {
                        queue.push_back((dep_key, depth + 1));
                    }
                }
            } else {
                for out in &edge.outputs {
                    outputs.insert(ninja_node_key(out));
                }
            }
        }
    }
    outputs
}

fn seed_ninja_object_consumers(
    abs_build: &Path,
    snap: &NinjaSnapshot,
    active_edges: &[usize],
    ambiguous_objects: &BTreeSet<PathBuf>,
) -> (
    HashMap<String, Vec<usize>>,
    VecDeque<usize>,
    BTreeSet<usize>,
) {
    let mut data_flow_consumers: HashMap<String, Vec<usize>> = HashMap::new();
    let mut queue = VecDeque::new();
    let mut seen = BTreeSet::new();
    let ambiguous_keys: BTreeSet<PathBuf> =
        ambiguous_objects.iter().map(|p| canonical_key(p)).collect();
    for &ei in active_edges {
        let edge = &snap.edges[ei];
        for inp in edge.inputs.iter().chain(&edge.implicit_inputs) {
            data_flow_consumers
                .entry(ninja_node_key(inp))
                .or_default()
                .push(ei);
        }
        if edge.rule != "phony"
            && edge.outputs.iter().any(|out| {
                ambiguous_keys.contains(&canonical_key(&resolve_build_artifact(abs_build, out)))
            })
            && seen.insert(ei)
        {
            queue.push_back(ei);
        }
    }
    (data_flow_consumers, queue, seen)
}

fn edge_produces_root_output(
    abs_build: &Path,
    edge: &NinjaBuildEdge,
    root_outputs: &BTreeSet<String>,
    explicit_exe: Option<&Path>,
) -> bool {
    edge.rule != "phony"
        && edge.outputs.iter().any(|out| {
            root_outputs.contains(&ninja_node_key(out))
                || explicit_exe.is_some_and(|exe| artifact_matches_abs(abs_build, out, exe))
        })
}

fn collect_active_ninja_edges(
    abs_build: &Path,
    snap: &NinjaSnapshot,
    target: &str,
    configuration: Option<&str>,
    resolved_exe: Option<&Path>,
    name: &str,
) -> Result<Vec<usize>, PortError> {
    const MAX_ACTIVE_EDGES: usize = 16_384;
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut visited_nodes: BTreeSet<String> = BTreeSet::new();
    let mut enqueue = |key: String| {
        if visited_nodes.insert(key.clone()) {
            queue.push_back(key);
        }
    };
    enqueue(ninja_node_key(target));
    if let Some(cfg) = configuration {
        enqueue(ninja_node_key(&format!("{target}:{cfg}")));
    }
    if let Some(exe) = resolved_exe {
        for edge in &snap.edges {
            if edge.rule == "phony" {
                continue;
            }
            for out in edge.outputs.iter().chain(&edge.implicit_outputs) {
                if artifact_matches_abs(abs_build, out, exe) {
                    enqueue(ninja_node_key(out));
                }
            }
        }
    }
    let mut active_edge_set: BTreeSet<usize> = BTreeSet::new();
    while let Some(node_key) = queue.pop_front() {
        let Some(edge_indices) = snap.producers.get(&node_key) else {
            continue;
        };
        for &ei in edge_indices {
            if !active_edge_set.insert(ei) {
                continue;
            }
            if active_edge_set.len() > MAX_ACTIVE_EDGES {
                return Err(PortError::new(format!(
                    "Ninja dependency graph for ctest {name:?} exceeds {MAX_ACTIVE_EDGES} edges; cannot prove freshness"
                )));
            }
            let edge = &snap.edges[ei];
            for inp in edge
                .inputs
                .iter()
                .chain(&edge.implicit_inputs)
                .chain(&edge.order_only_inputs)
            {
                let key = ninja_node_key(inp);
                if visited_nodes.insert(key.clone()) {
                    queue.push_back(key);
                }
            }
        }
    }
    Ok(active_edge_set.into_iter().collect())
}

type NinjaDepIndex = (
    HashMap<usize, BTreeMap<PathBuf, Vec<PathBuf>>>,
    HashMap<String, Vec<usize>>,
);

fn build_ninja_dep_index(
    abs_build: &Path,
    snap: &NinjaSnapshot,
    active_edges: &[usize],
    name: &str,
) -> Result<NinjaDepIndex, PortError> {
    let mut edge_dep_keys: HashMap<usize, BTreeMap<PathBuf, Vec<PathBuf>>> = HashMap::new();
    let mut data_flow_consumers: HashMap<String, Vec<usize>> = HashMap::new();
    for &ei in active_edges {
        let edge = &snap.edges[ei];
        for inp in edge.inputs.iter().chain(&edge.implicit_inputs) {
            data_flow_consumers
                .entry(ninja_node_key(inp))
                .or_default()
                .push(ei);
        }
        if edge.rule == "phony" {
            continue;
        }
        let mut deps: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        for inp in edge.inputs.iter().chain(&edge.implicit_inputs) {
            let (key, raw) = resolve_ninja_dep_entry(abs_build, inp)?;
            deps.entry(key).or_default().push(raw);
        }
        if edge.has_depfile {
            let primary_key = ninja_node_key(&edge.outputs[0]);
            let Some(record) = snap.deps.as_ref().and_then(|map| map.get(&primary_key)) else {
                return Err(PortError::new(format!(
                    "Ninja dependency record for {} (ctest {name:?}) is missing after build; cannot prove freshness",
                    edge.outputs[0]
                )));
            };
            if !record.valid {
                return Err(PortError::new(format!(
                    "Ninja dependency record for {} (ctest {name:?}) is stale after build; cannot prove freshness",
                    edge.outputs[0]
                )));
            }
            for raw_dep in &record.raw_deps {
                let (key, raw) = resolve_ninja_depfile_entry(abs_build, raw_dep)?;
                deps.entry(key).or_default().push(raw);
            }
        }
        edge_dep_keys.insert(ei, deps);
    }
    Ok((edge_dep_keys, data_flow_consumers))
}

fn collect_required_ninja_artifacts(
    abs_build: &Path,
    edges: &[NinjaBuildEdge],
    active_edges: &[usize],
    resolved_exe: Option<&Path>,
    name: &str,
) -> Result<Vec<(usize, PathBuf, SystemTime)>, PortError> {
    let mut required = Vec::new();
    for &ei in active_edges {
        let edge = &edges[ei];
        if edge.rule == "phony" || !is_required_ninja_artifact_edge(abs_build, edge, resolved_exe) {
            continue;
        }
        for out in &edge.outputs {
            let out_path = resolve_build_artifact(abs_build, out);
            let existing = resolve_existing_executable(&out_path).ok_or_else(|| {
                PortError::new(format!(
                    "built artifact {} for ctest {name:?} is missing after build",
                    out_path.display()
                ))
            })?;
            let mtime = fs::metadata(&existing)
                .and_then(|meta| meta.modified())
                .map_err(|err| {
                    PortError::new(format!(
                        "cannot read timestamp of built artifact {} for ctest {name:?}: {err}",
                        existing.display()
                    ))
                })?;
            required.push((ei, existing, mtime));
        }
    }
    Ok(required)
}

struct NinjaFreshnessGraph<'a> {
    active_edges: &'a [usize],
    edge_dep_keys: &'a HashMap<usize, BTreeMap<PathBuf, Vec<PathBuf>>>,
    data_flow_consumers: &'a HashMap<String, Vec<usize>>,
    required_artifacts: &'a [(usize, PathBuf, SystemTime)],
    resolved_exe: Option<&'a Path>,
    exe_mtime: Option<SystemTime>,
}

fn verify_ninja_input_freshness(
    req: &FreshnessCheck<'_>,
    snap: &mut NinjaSnapshot,
    graph: &NinjaFreshnessGraph<'_>,
    input: &Path,
    probe_cache: &mut ObjectDepProbeCache,
    outcome: &mut FreshnessOutcome,
) -> Result<(), PortError> {
    let Some(input_mtime) = input_modified_time(input) else {
        return Ok(());
    };
    let input_key = canonical_key(input);
    let mut matched_any_edge = false;
    {
        let ctx = NinjaFreshnessCtx {
            abs_build: req.abs_build,
            edges: &snap.edges,
            data_flow_consumers: graph.data_flow_consumers,
            resolved_exe: graph.resolved_exe,
            exe_mtime: graph.exe_mtime,
            name: req.name,
        };
        for &ei in graph.active_edges {
            let Some(raw_paths) = graph
                .edge_dep_keys
                .get(&ei)
                .and_then(|deps| deps.get(&input_key))
            else {
                continue;
            };
            matched_any_edge = true;
            let dep_time =
                effective_recorded_dep_time(req.project_root, input, input_mtime, raw_paths)?;
            verify_ninja_edge_and_consumers_fresh(&ctx, ei, input, dep_time, outcome)?;
        }
    }
    matched_any_edge |= verify_unmatched_ninja_objects(
        req,
        snap,
        graph,
        (input, &input_key, input_mtime),
        probe_cache,
        outcome,
    )?;
    if !matched_any_edge {
        verify_unmatched_ninja_artifacts(req, &snap.edges, graph, input, input_mtime)?;
    }
    Ok(())
}

fn verify_unmatched_ninja_objects(
    req: &FreshnessCheck<'_>,
    snap: &mut NinjaSnapshot,
    graph: &NinjaFreshnessGraph<'_>,
    changed: (&Path, &Path, SystemTime),
    probe_cache: &mut ObjectDepProbeCache,
    outcome: &mut FreshnessOutcome,
) -> Result<bool, PortError> {
    let (input, input_key, input_mtime) = changed;
    let name = req.name;
    let mut matched_alias = false;
    for &(ei, ref artifact_path, artifact_mtime) in graph.required_artifacts {
        let historical_deps = graph.edge_dep_keys.get(&ei);
        if historical_deps.is_some_and(|deps| deps.contains_key(input_key)) {
            continue;
        }
        let has_depfile = snap.edges[ei].has_depfile;
        let is_compiler = snap.edges[ei].rule.contains("_COMPILER__");
        if !has_depfile && !is_compiler {
            continue;
        }
        let primary_out = snap.edges[ei].outputs[0].clone();
        let primary_key = ninja_node_key(&primary_out);
        if has_depfile
            && !snap
                .deps
                .as_ref()
                .is_some_and(|map| map.contains_key(&primary_key))
        {
            return Err(PortError::new(format!(
                "Ninja dependency record for {primary_out} (ctest {name:?}) is missing after build; cannot prove freshness"
            )));
        }
        let probe_req = ObjectProbeRequest {
            project_root: req.project_root,
            obj_path: artifact_path,
            obj_mtime: artifact_mtime,
            input,
            input_key,
            input_mtime,
            historical_deps,
            test_name: name,
        };
        let probe_match = probe_cache.verify_object_excludes_input(&probe_req, || {
            let compdb = snap.ensure_compdb(req.abs_build)?;
            let (cwd, command) = compdb.get(&primary_key).cloned().ok_or_else(|| {
                PortError::new(format!(
                    "ninja -t compdb did not report a compile command for {primary_out}"
                ))
            })?;
            Ok(ProbeCommand::Raw { cwd, command })
        })?;
        match probe_match {
            ProbeMatch::NoMatch => continue,
            ProbeMatch::AmbiguousAlias => {
                if !is_safe_removable_object(req.abs_build, artifact_path) {
                    return Err(PortError::new(format!(
                        "built artifact {} for ctest {name:?} has ambiguous ancestor change for {} and cannot be safely refreshed",
                        artifact_path.display(),
                        input.display()
                    )));
                }
                outcome.ambiguous_objects.insert(artifact_path.clone());
            }
            ProbeMatch::FreshAlias => {}
        }
        matched_alias = true;
        let ctx = NinjaFreshnessCtx {
            abs_build: req.abs_build,
            edges: &snap.edges,
            data_flow_consumers: graph.data_flow_consumers,
            resolved_exe: graph.resolved_exe,
            exe_mtime: graph.exe_mtime,
            name,
        };
        verify_ninja_downstream_fresh(&ctx, ei, artifact_mtime, input)?;
    }
    Ok(matched_alias)
}

fn verify_unmatched_ninja_artifacts(
    req: &FreshnessCheck<'_>,
    edges: &[NinjaBuildEdge],
    graph: &NinjaFreshnessGraph<'_>,
    input: &Path,
    input_mtime: SystemTime,
) -> Result<(), PortError> {
    let name = req.name;
    if let (Some(resolved_exe), Some(exe_mtime)) = (graph.resolved_exe, graph.exe_mtime)
        && input_mtime > exe_mtime
    {
        return Err(PortError::new(format!(
            "built executable {} for ctest {name:?} predates changed input {}; cannot prove freshness",
            resolved_exe.display(),
            input.display()
        )));
    }
    for &(_, ref artifact_path, artifact_mtime) in graph.required_artifacts {
        if input_mtime > artifact_mtime {
            return Err(PortError::new(format!(
                "built artifact {} for ctest {name:?} predates changed input {}; cannot prove freshness because Ninja dependency tracking does not cover the changed input",
                artifact_path.display(),
                input.display()
            )));
        }
    }
    let ctx = NinjaFreshnessCtx {
        abs_build: req.abs_build,
        edges,
        data_flow_consumers: graph.data_flow_consumers,
        resolved_exe: graph.resolved_exe,
        exe_mtime: graph.exe_mtime,
        name,
    };
    for &(ei, _, artifact_mtime) in graph.required_artifacts {
        verify_ninja_downstream_fresh(&ctx, ei, artifact_mtime, input)?;
    }
    Ok(())
}

fn resolve_ninja_depfile_entry(
    abs_build: &Path,
    raw: &str,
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
    Err(PortError::new(format!(
        "Ninja dependency path {raw:?} does not resolve on disk against {}; cannot prove freshness",
        abs_build.display()
    )))
}

struct NinjaFreshnessCtx<'a> {
    abs_build: &'a Path,
    edges: &'a [NinjaBuildEdge],
    data_flow_consumers: &'a HashMap<String, Vec<usize>>,
    resolved_exe: Option<&'a Path>,
    exe_mtime: Option<SystemTime>,
    name: &'a str,
}

fn is_required_ninja_artifact_edge(
    abs_build: &Path,
    edge: &NinjaBuildEdge,
    resolved_exe: Option<&Path>,
) -> bool {
    edge.has_depfile
        || edge.rule.contains("_COMPILER__")
        || edge.rule.contains("_LINKER__")
        || edge.rule.contains("_ARCHIVE")
        || resolved_exe.is_some_and(|exe| {
            edge.outputs
                .iter()
                .any(|out| artifact_matches_abs(abs_build, out, exe))
        })
}

fn verify_ninja_edge_and_consumers_fresh(
    ctx: &NinjaFreshnessCtx<'_>,
    ei: usize,
    input: &Path,
    dep_time: RecordedDepTime,
    outcome: &mut FreshnessOutcome,
) -> Result<(), PortError> {
    let edge = &ctx.edges[ei];
    let mut latest_out_mtime: Option<SystemTime> = None;
    for out in &edge.outputs {
        let (existing, out_mtime) = verify_ninja_artifact_mtime_with_path(
            ctx.abs_build,
            ctx.name,
            out,
            input,
            dep_time.definite_time,
        )?;
        if dep_time.ancestor_ctime.is_some_and(|ct| ct > out_mtime) {
            if !is_safe_removable_object(ctx.abs_build, &existing) {
                return Err(PortError::new(format!(
                    "built artifact {} for ctest {:?} has ambiguous ancestor change for {} and cannot be safely refreshed",
                    existing.display(),
                    ctx.name,
                    input.display()
                )));
            }
            outcome.ambiguous_objects.insert(existing);
        }
        latest_out_mtime = Some(latest_out_mtime.map_or(out_mtime, |prev| prev.max(out_mtime)));
    }
    if let Some(out_mtime) = latest_out_mtime {
        verify_ninja_downstream_fresh(ctx, ei, out_mtime, input)?;
    }
    Ok(())
}

fn verify_ninja_artifact_mtime(
    abs_build: &Path,
    name: &str,
    rel_out: &str,
    input: &Path,
    min_mtime: SystemTime,
) -> Result<SystemTime, PortError> {
    verify_ninja_artifact_mtime_with_path(abs_build, name, rel_out, input, min_mtime)
        .map(|(_, mtime)| mtime)
}

fn verify_ninja_artifact_mtime_with_path(
    abs_build: &Path,
    name: &str,
    rel_out: &str,
    input: &Path,
    min_mtime: SystemTime,
) -> Result<(PathBuf, SystemTime), PortError> {
    let out_path = resolve_build_artifact(abs_build, rel_out);
    let existing = resolve_existing_executable(&out_path).ok_or_else(|| {
        PortError::new(format!(
            "built artifact {} for ctest {:?} predates changed input {}; artifact is missing after build",
            out_path.display(),
            name,
            input.display()
        ))
    })?;
    let out_mtime = fs::metadata(&existing)
        .and_then(|meta| meta.modified())
        .map_err(|err| {
            PortError::new(format!(
                "cannot read timestamp of built artifact {} for ctest {:?}: {err}",
                existing.display(),
                name
            ))
        })?;
    if min_mtime > out_mtime {
        return Err(PortError::new(format!(
            "built artifact {} for ctest {:?} predates changed input {}; rebuild did not refresh the artifact",
            existing.display(),
            name,
            input.display()
        )));
    }
    Ok((existing, out_mtime))
}

fn verify_ninja_downstream_fresh(
    ctx: &NinjaFreshnessCtx<'_>,
    start_edge: usize,
    start_mtime: SystemTime,
    input: &Path,
) -> Result<(), PortError> {
    let mut queue: VecDeque<(usize, SystemTime)> = VecDeque::new();
    let mut best_seen: HashMap<usize, SystemTime> = HashMap::new();
    queue.push_back((start_edge, start_mtime));
    best_seen.insert(start_edge, start_mtime);
    while let Some((producer_idx, producer_mtime)) = queue.pop_front() {
        let producer = &ctx.edges[producer_idx];
        for out in producer.outputs.iter().chain(&producer.implicit_outputs) {
            let out_key = ninja_node_key(out);
            let Some(consumers) = ctx.data_flow_consumers.get(&out_key) else {
                continue;
            };
            for &consumer_idx in consumers {
                visit_ninja_consumer(
                    ctx,
                    consumer_idx,
                    producer_mtime,
                    input,
                    &mut best_seen,
                    &mut queue,
                )?;
            }
        }
    }
    Ok(())
}

fn visit_ninja_consumer(
    ctx: &NinjaFreshnessCtx<'_>,
    consumer_idx: usize,
    producer_mtime: SystemTime,
    input: &Path,
    best_seen: &mut HashMap<usize, SystemTime>,
    queue: &mut VecDeque<(usize, SystemTime)>,
) -> Result<(), PortError> {
    let consumer = &ctx.edges[consumer_idx];
    if consumer.rule == "phony" {
        if best_seen
            .get(&consumer_idx)
            .is_none_or(|prev| producer_mtime > *prev)
        {
            best_seen.insert(consumer_idx, producer_mtime);
            queue.push_back((consumer_idx, producer_mtime));
        }
        return Ok(());
    }
    let mut consumer_max: Option<SystemTime> = None;
    for c_out in &consumer.outputs {
        let c_mtime = verify_ninja_consumer_output(ctx, c_out, producer_mtime, input)?;
        consumer_max = Some(consumer_max.map_or(c_mtime, |prev| prev.max(c_mtime)));
    }
    if let Some(c_mtime) = consumer_max
        && best_seen
            .get(&consumer_idx)
            .is_none_or(|prev| c_mtime > *prev)
    {
        best_seen.insert(consumer_idx, c_mtime);
        queue.push_back((consumer_idx, c_mtime));
    }
    Ok(())
}

fn verify_ninja_consumer_output(
    ctx: &NinjaFreshnessCtx<'_>,
    c_out: &str,
    producer_mtime: SystemTime,
    input: &Path,
) -> Result<SystemTime, PortError> {
    if let (Some(resolved_exe), Some(exe_mtime)) = (ctx.resolved_exe, ctx.exe_mtime)
        && artifact_matches_abs(ctx.abs_build, c_out, resolved_exe)
    {
        if producer_mtime > exe_mtime {
            return Err(PortError::new(format!(
                "built executable {} for ctest {:?} predates changed input {}; rebuild did not relink the binary",
                resolved_exe.display(),
                ctx.name,
                input.display()
            )));
        }
        return Ok(exe_mtime);
    }
    verify_ninja_artifact_mtime(ctx.abs_build, ctx.name, c_out, input, producer_mtime)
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

fn query_ninja_deps(
    abs_build: &Path,
    ninja_path: &Path,
) -> Result<HashMap<String, NinjaDepRecord>, PortError> {
    let ninja_program = resolve_ninja_program(abs_build);
    let args = ninja_tool_args(abs_build, ninja_path, "deps");
    let spec = CommandSpec::new(ninja_program, args, abs_build, INSPECT_TIMEOUT);
    let output = ProcessRunner.run(&spec, &[]).map_err(|err| {
        PortError::new(format!(
            "cannot query Ninja dependencies in {}: {err}",
            abs_build.display()
        ))
    })?;
    if output.timed_out || output.output_incomplete || output.exit_code != Some(0) {
        return Err(PortError::new(format!(
            "ninja -t deps failed or returned incomplete output in {}; cannot prove freshness",
            abs_build.display()
        )));
    }
    Ok(parse_ninja_deps_output(&output.stdout))
}

#[derive(Deserialize)]
struct NinjaCompdbRow {
    directory: String,
    command: String,
    #[serde(default)]
    output: Option<String>,
}

fn query_ninja_compdb(
    abs_build: &Path,
    ninja_path: &Path,
) -> Result<HashMap<String, (PathBuf, String)>, PortError> {
    let ninja_program = resolve_ninja_program(abs_build);
    let args = ninja_tool_args(abs_build, ninja_path, "compdb");
    let spec = CommandSpec::new(ninja_program, args, abs_build, INSPECT_TIMEOUT);
    let output = ProcessRunner.run(&spec, &[]).map_err(|err| {
        PortError::new(format!(
            "cannot query Ninja compdb in {}: {err}",
            abs_build.display()
        ))
    })?;
    if output.timed_out || output.output_incomplete || output.exit_code != Some(0) {
        return Err(PortError::new(format!(
            "ninja -t compdb failed or returned incomplete output in {}; cannot prove freshness",
            abs_build.display()
        )));
    }
    let rows: Vec<NinjaCompdbRow> = serde_json::from_str(&output.stdout).map_err(|err| {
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

fn resolve_ninja_dep_entry(abs_build: &Path, raw: &str) -> Result<(PathBuf, PathBuf), PortError> {
    let path = Path::new(raw);
    let candidate = if path.is_absolute() || has_drive_prefix(raw) {
        path.to_path_buf()
    } else {
        abs_build.join(path)
    };
    if let Ok(canon) = dunce::canonicalize(&candidate) {
        return Ok((canonical_key_from_canonical(canon), candidate));
    }
    if candidate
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
