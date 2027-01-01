//! Ninja and Ninja Multi-Config snapshot loading, manifest fingerprinting, target validation,
//! and cross-target object-consumer traversal.

mod freshness;
mod manifest;
mod tools;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod unit;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::CheckRunner;

use crate::ecosystems::cpp::compilation::database::canonical_key;

use super::cache::{FileStamp, capture_file_stamp, fingerprint_matches};
use super::freshness::{artifact_matches_abs, resolve_build_artifact, same_target_token};

pub(super) use freshness::verify_ninja_freshness;
pub(super) use manifest::NinjaBuildEdge;

use manifest::{load_ninja_build_edges, ninja_node_key};
use tools::{NinjaDepRecord, query_ninja_compdb};

pub(super) struct NinjaSnapshot {
    pub(super) ninja_path: PathBuf,
    pub(super) edges: Vec<NinjaBuildEdge>,
    producers: HashMap<String, Vec<usize>>,
    deps: Option<HashMap<String, NinjaDepRecord>>,
    compdb: Option<HashMap<String, (PathBuf, String)>>,
    fingerprint: Vec<(PathBuf, Option<FileStamp>)>,
}

impl NinjaSnapshot {
    pub(super) fn load(abs_build: &Path, ninja_path: PathBuf) -> Result<Self, PortError> {
        let (edges, loaded_files) = load_ninja_build_edges(abs_build, &ninja_path)?;
        let fingerprint = capture_ninja_fingerprint(abs_build, &ninja_path, &loaded_files);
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
            fingerprint,
        })
    }

    pub(super) fn fingerprint_matches(&self) -> bool {
        fingerprint_matches(&self.fingerprint)
    }

    pub(super) fn ensure_compdb(
        &mut self,
        abs_build: &Path,
        runner: &impl CheckRunner,
    ) -> Result<&HashMap<String, (PathBuf, String)>, PortError> {
        if self.compdb.is_none() {
            self.compdb = Some(query_ninja_compdb(abs_build, &self.ninja_path, runner)?);
        }
        self.compdb
            .as_ref()
            .ok_or_else(|| PortError::new("failed to cache Ninja compdb"))
    }
}

fn capture_ninja_fingerprint(
    abs_build: &Path,
    ninja_path: &Path,
    loaded_files: &[PathBuf],
) -> Vec<(PathBuf, Option<FileStamp>)> {
    let mut paths = BTreeSet::new();
    paths.insert(abs_build.join("CMakeCache.txt"));
    paths.insert(abs_build.join("build.ninja"));
    paths.insert(ninja_path.to_path_buf());
    paths.insert(abs_build.join("CMakeFiles").join("rules.ninja"));
    paths.insert(abs_build.join(".ninja_deps"));
    for file in loaded_files {
        paths.insert(file.clone());
    }
    paths
        .into_iter()
        .map(|path| {
            let stamp = capture_file_stamp(&path);
            (path, stamp)
        })
        .collect()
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
    let (edges, _) = load_ninja_build_edges(abs_build, ninja_path)?;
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
    let (mut queue, mut visited) = seed_target_alias_queue(target, configuration);
    let mut observed = BTreeSet::new();
    while let Some((node, depth)) = queue.pop_front() {
        let matched = inspect_matching_artifact_edges(
            abs_build,
            edges,
            (&node, depth),
            expected_abs,
            (&mut queue, &mut visited, &mut observed),
        );
        if matched {
            return Ok(());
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

fn seed_target_alias_queue(
    target: &str,
    configuration: Option<&str>,
) -> (VecDeque<(String, usize)>, BTreeSet<String>) {
    let mut queue = VecDeque::new();
    let mut visited = BTreeSet::new();
    visited.insert(ninja_node_key(target));
    queue.push_back((target.to_owned(), 0));
    if let Some(cfg) = configuration {
        let qualified = format!("{target}:{cfg}");
        if visited.insert(ninja_node_key(&qualified)) {
            queue.push_back((qualified, 0));
        }
    }
    (queue, visited)
}

fn inspect_matching_artifact_edges(
    abs_build: &Path,
    edges: &[NinjaBuildEdge],
    current: (&str, usize),
    expected_abs: &Path,
    state: (
        &mut VecDeque<(String, usize)>,
        &mut BTreeSet<String>,
        &mut BTreeSet<String>,
    ),
) -> bool {
    const MAX_ALIAS_DEPTH: usize = 8;
    let (node, depth) = current;
    let (queue, visited, observed) = state;
    for edge in edges {
        if edge.rule.contains("_COMPILER__")
            || !edge
                .outputs
                .iter()
                .any(|out| ninja_edge_output_matches_node(out, node, cfg!(windows)))
        {
            continue;
        }
        if edge.rule == "phony" {
            enqueue_phony_deps(edge, depth, MAX_ALIAS_DEPTH, visited, queue);
            continue;
        }
        if record_concrete_outputs(abs_build, edge, expected_abs, observed) {
            return true;
        }
    }
    false
}

fn enqueue_phony_deps(
    edge: &NinjaBuildEdge,
    depth: usize,
    max_depth: usize,
    visited: &mut BTreeSet<String>,
    queue: &mut VecDeque<(String, usize)>,
) {
    if depth >= max_depth {
        return;
    }
    for dep in &edge.inputs {
        if visited.insert(ninja_node_key(dep)) {
            queue.push_back((dep.clone(), depth + 1));
        }
    }
}

fn record_concrete_outputs(
    abs_build: &Path,
    edge: &NinjaBuildEdge,
    expected_abs: &Path,
    observed: &mut BTreeSet<String>,
) -> bool {
    for out in &edge.outputs {
        if artifact_matches_abs(abs_build, out, expected_abs) {
            return true;
        }
        observed.insert(out.clone());
    }
    false
}

fn ninja_edge_output_matches_node(out: &str, node: &str, match_exe_suffix: bool) -> bool {
    let out_key = ninja_node_key(out);
    let node_key = ninja_node_key(node);
    if out_key == node_key {
        return true;
    }
    if match_exe_suffix && !out_key.starts_with("cfg:") && !node_key.starts_with("cfg:") {
        return out_key == format!("{node_key}.exe") || format!("{out_key}.exe") == node_key;
    }
    false
}

/// Parameters identifying a single CMake target for Ninja consumer traversal.
pub(super) struct NinjaTargetQuery<'a> {
    pub(super) abs_build: &'a Path,
    pub(super) target: &'a str,
    pub(super) configuration: Option<&'a str>,
    pub(super) explicit_exe: Option<&'a Path>,
    pub(super) name: &'a str,
}

/// Returns `true` when `query.target` has a data-flow path (excluding order-only edges) from any
/// object in `ambiguous_objects` to a concrete root output of `query.target`.
pub(super) fn target_consumes_any_object(
    query: &NinjaTargetQuery<'_>,
    snap: &NinjaSnapshot,
    ambiguous_objects: &BTreeSet<PathBuf>,
) -> Result<bool, PortError> {
    let active_edges = collect_active_ninja_edges(query, snap)?;
    let root_outputs = collect_ninja_root_outputs(snap, query.target, query.configuration);
    let (data_flow_consumers, mut queue, mut seen) =
        seed_ninja_object_consumers(query.abs_build, snap, &active_edges, ambiguous_objects);
    while let Some(ei) = queue.pop_front() {
        if visit_consumer_outputs(
            query,
            snap,
            &snap.edges[ei],
            (&data_flow_consumers, &root_outputs),
            (&mut seen, &mut queue),
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn visit_consumer_outputs(
    query: &NinjaTargetQuery<'_>,
    snap: &NinjaSnapshot,
    producer: &NinjaBuildEdge,
    graph: (&HashMap<String, Vec<usize>>, &BTreeSet<String>),
    frontier: (&mut BTreeSet<usize>, &mut VecDeque<usize>),
) -> bool {
    let (data_flow_consumers, root_outputs) = graph;
    let (seen, queue) = frontier;
    for out in producer.outputs.iter().chain(&producer.implicit_outputs) {
        let Some(consumers) = data_flow_consumers.get(&ninja_node_key(out)) else {
            continue;
        };
        for &ci in consumers {
            if !seen.insert(ci) {
                continue;
            }
            if edge_produces_root_output(
                query.abs_build,
                &snap.edges[ci],
                root_outputs,
                query.explicit_exe,
            ) {
                return true;
            }
            queue.push_back(ci);
        }
    }
    false
}

fn collect_ninja_root_outputs(
    snap: &NinjaSnapshot,
    target: &str,
    configuration: Option<&str>,
) -> BTreeSet<String> {
    const MAX_ALIAS_DEPTH: usize = 8;
    let (mut queue, mut visited) = seed_target_alias_key_queue(target, configuration);
    let mut outputs = BTreeSet::new();
    while let Some((node, depth)) = queue.pop_front() {
        let Some(indices) = snap.producers.get(&node) else {
            continue;
        };
        collect_root_outputs_from_edges(
            snap,
            indices,
            (depth, MAX_ALIAS_DEPTH),
            (&mut visited, &mut queue, &mut outputs),
        );
    }
    outputs
}

fn seed_target_alias_key_queue(
    target: &str,
    configuration: Option<&str>,
) -> (VecDeque<(String, usize)>, BTreeSet<String>) {
    let mut queue = VecDeque::new();
    let mut visited = BTreeSet::new();
    let root_key = ninja_node_key(target);
    visited.insert(root_key.clone());
    queue.push_back((root_key, 0usize));
    if let Some(cfg) = configuration {
        let qkey = ninja_node_key(&format!("{target}:{cfg}"));
        if visited.insert(qkey.clone()) {
            queue.push_back((qkey, 0));
        }
    }
    (queue, visited)
}

fn collect_root_outputs_from_edges(
    snap: &NinjaSnapshot,
    indices: &[usize],
    depths: (usize, usize),
    state: (
        &mut BTreeSet<String>,
        &mut VecDeque<(String, usize)>,
        &mut BTreeSet<String>,
    ),
) {
    let (depth, max_depth) = depths;
    let (visited, queue, outputs) = state;
    for &ei in indices {
        let edge = &snap.edges[ei];
        if edge.rule == "phony" {
            enqueue_phony_dep_keys(edge, depth, max_depth, visited, queue);
        } else {
            for out in &edge.outputs {
                outputs.insert(ninja_node_key(out));
            }
        }
    }
}

fn enqueue_phony_dep_keys(
    edge: &NinjaBuildEdge,
    depth: usize,
    max_depth: usize,
    visited: &mut BTreeSet<String>,
    queue: &mut VecDeque<(String, usize)>,
) {
    if depth >= max_depth {
        return;
    }
    for dep in &edge.inputs {
        let dep_key = ninja_node_key(dep);
        if visited.insert(dep_key.clone()) {
            queue.push_back((dep_key, depth + 1));
        }
    }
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
        if edge_produces_ambiguous_object(abs_build, edge, &ambiguous_keys) && seen.insert(ei) {
            queue.push_back(ei);
        }
    }
    (data_flow_consumers, queue, seen)
}

fn edge_produces_ambiguous_object(
    abs_build: &Path,
    edge: &NinjaBuildEdge,
    ambiguous_keys: &BTreeSet<PathBuf>,
) -> bool {
    edge.rule != "phony"
        && edge.outputs.iter().any(|out| {
            ambiguous_keys.contains(&canonical_key(&resolve_build_artifact(abs_build, out)))
        })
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

pub(super) fn collect_active_ninja_edges(
    query: &NinjaTargetQuery<'_>,
    snap: &NinjaSnapshot,
) -> Result<Vec<usize>, PortError> {
    const MAX_ACTIVE_EDGES: usize = 16_384;
    let (mut queue, mut visited_nodes) = seed_active_ninja_nodes(query, snap);
    let mut active_edge_set: BTreeSet<usize> = BTreeSet::new();
    while let Some(node_key) = queue.pop_front() {
        let Some(edge_indices) = snap.producers.get(&node_key) else {
            continue;
        };
        expand_active_producer_edges(
            snap,
            edge_indices,
            (query.name, MAX_ACTIVE_EDGES),
            (&mut active_edge_set, &mut visited_nodes, &mut queue),
        )?;
    }
    Ok(active_edge_set.into_iter().collect())
}

fn seed_active_ninja_nodes(
    query: &NinjaTargetQuery<'_>,
    snap: &NinjaSnapshot,
) -> (VecDeque<String>, BTreeSet<String>) {
    let mut queue = VecDeque::new();
    let mut visited = BTreeSet::new();
    enqueue_unique_key(ninja_node_key(query.target), &mut visited, &mut queue);
    if let Some(cfg) = query.configuration {
        enqueue_unique_key(
            ninja_node_key(&format!("{}:{cfg}", query.target)),
            &mut visited,
            &mut queue,
        );
    }
    if let Some(exe) = query.explicit_exe {
        seed_matching_exe_nodes(query.abs_build, &snap.edges, exe, &mut visited, &mut queue);
    }
    (queue, visited)
}

fn seed_matching_exe_nodes(
    abs_build: &Path,
    edges: &[NinjaBuildEdge],
    exe: &Path,
    visited: &mut BTreeSet<String>,
    queue: &mut VecDeque<String>,
) {
    for edge in edges {
        if edge.rule == "phony" {
            continue;
        }
        for out in edge.outputs.iter().chain(&edge.implicit_outputs) {
            if artifact_matches_abs(abs_build, out, exe) {
                enqueue_unique_key(ninja_node_key(out), visited, queue);
            }
        }
    }
}

fn expand_active_producer_edges(
    snap: &NinjaSnapshot,
    edge_indices: &[usize],
    limits: (&str, usize),
    state: (
        &mut BTreeSet<usize>,
        &mut BTreeSet<String>,
        &mut VecDeque<String>,
    ),
) -> Result<(), PortError> {
    let (name, max_edges) = limits;
    let (active_edge_set, visited_nodes, queue) = state;
    for &ei in edge_indices {
        if !active_edge_set.insert(ei) {
            continue;
        }
        if active_edge_set.len() > max_edges {
            return Err(PortError::new(format!(
                "Ninja dependency graph for ctest {name:?} exceeds {max_edges} edges; cannot prove freshness"
            )));
        }
        let edge = &snap.edges[ei];
        for inp in edge
            .inputs
            .iter()
            .chain(&edge.implicit_inputs)
            .chain(&edge.order_only_inputs)
        {
            enqueue_unique_key(ninja_node_key(inp), visited_nodes, queue);
        }
    }
    Ok(())
}

fn enqueue_unique_key(key: String, visited: &mut BTreeSet<String>, queue: &mut VecDeque<String>) {
    if visited.insert(key.clone()) {
        queue.push_back(key);
    }
}
