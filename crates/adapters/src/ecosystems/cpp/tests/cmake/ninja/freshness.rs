//! Ninja post-build freshness checking, compiler `-M` probing (including dual-include
//! symlink checks on direct hits), and downstream consumer relink verification.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use hookah_application::error::PortError;

use crate::ecosystems::cpp::compilation::database::canonical_key;

use super::super::freshness::{
    FreshnessCheck, FreshnessOutcome, RecordedDepTime, artifact_matches_abs,
    effective_recorded_dep_time, input_modified_time, is_safe_removable_object,
    resolve_build_artifact, resolve_existing_executable,
};
use super::super::probe::{
    ObjectDepProbeCache, ObjectProbeRequest, ProbeCommand, ProbeMatch, stale_probe_err,
};
use super::manifest::{NinjaBuildEdge, ninja_node_key};
use super::tools::{query_ninja_deps, resolve_ninja_dep_entry, resolve_ninja_depfile_entry};
use super::{NinjaSnapshot, NinjaTargetQuery, collect_active_ninja_edges};

pub(in crate::ecosystems::cpp::tests::cmake) fn verify_ninja_freshness(
    req: &FreshnessCheck<'_>,
    configuration: Option<&str>,
    resolved_exe: Option<&Path>,
    snap: &mut NinjaSnapshot,
    probe_cache: &mut ObjectDepProbeCache,
) -> Result<FreshnessOutcome, PortError> {
    let exe_mtime = read_optional_exe_mtime(resolved_exe, req.name)?;
    let query = NinjaTargetQuery {
        abs_build: req.abs_build,
        target: req.target,
        configuration,
        explicit_exe: resolved_exe,
        name: req.name,
    };
    let active_edges = collect_active_ninja_edges(&query, snap)?;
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

fn read_optional_exe_mtime(
    resolved_exe: Option<&Path>,
    name: &str,
) -> Result<Option<SystemTime>, PortError> {
    let Some(exe) = resolved_exe else {
        return Ok(None);
    };
    let mtime = fs::metadata(exe)
        .and_then(|meta| meta.modified())
        .map_err(|err| {
            PortError::new(format!(
                "cannot read timestamp of built executable {} for ctest {name:?}: {err}",
                exe.display()
            ))
        })?;
    Ok(Some(mtime))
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
        let deps = collect_edge_recorded_deps(abs_build, snap, edge, name)?;
        edge_dep_keys.insert(ei, deps);
    }
    Ok((edge_dep_keys, data_flow_consumers))
}

fn collect_edge_recorded_deps(
    abs_build: &Path,
    snap: &NinjaSnapshot,
    edge: &NinjaBuildEdge,
    name: &str,
) -> Result<BTreeMap<PathBuf, Vec<PathBuf>>, PortError> {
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
    Ok(deps)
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
            let (existing, mtime) = read_required_artifact_mtime(abs_build, out, name)?;
            required.push((ei, existing, mtime));
        }
    }
    Ok(required)
}

fn read_required_artifact_mtime(
    abs_build: &Path,
    out: &str,
    name: &str,
) -> Result<(PathBuf, SystemTime), PortError> {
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
    Ok((existing, mtime))
}

struct NinjaFreshnessGraph<'a> {
    active_edges: &'a [usize],
    edge_dep_keys: &'a HashMap<usize, BTreeMap<PathBuf, Vec<PathBuf>>>,
    data_flow_consumers: &'a HashMap<String, Vec<usize>>,
    required_artifacts: &'a [(usize, PathBuf, SystemTime)],
    resolved_exe: Option<&'a Path>,
    exe_mtime: Option<SystemTime>,
}

struct NinjaFreshnessCtx<'a> {
    abs_build: &'a Path,
    edges: &'a [NinjaBuildEdge],
    data_flow_consumers: &'a HashMap<String, Vec<usize>>,
    resolved_exe: Option<&'a Path>,
    exe_mtime: Option<SystemTime>,
    name: &'a str,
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
    let mut matched_any_edge = verify_direct_ninja_edges(
        req,
        &snap.edges,
        graph,
        (input, &input_key, input_mtime),
        outcome,
    )?;
    matched_any_edge |= verify_ninja_object_probes(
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

fn verify_direct_ninja_edges(
    req: &FreshnessCheck<'_>,
    edges: &[NinjaBuildEdge],
    graph: &NinjaFreshnessGraph<'_>,
    changed: (&Path, &Path, SystemTime),
    outcome: &mut FreshnessOutcome,
) -> Result<bool, PortError> {
    let (input, input_key, input_mtime) = changed;
    let mut matched_any = false;
    let ctx = NinjaFreshnessCtx {
        abs_build: req.abs_build,
        edges,
        data_flow_consumers: graph.data_flow_consumers,
        resolved_exe: graph.resolved_exe,
        exe_mtime: graph.exe_mtime,
        name: req.name,
    };
    for &ei in graph.active_edges {
        let Some(raw_paths) = graph
            .edge_dep_keys
            .get(&ei)
            .and_then(|deps| deps.get(input_key))
        else {
            continue;
        };
        matched_any = true;
        let dep_time =
            effective_recorded_dep_time(req.project_root, input, input_mtime, raw_paths)?;
        verify_ninja_edge_and_consumers_fresh(&ctx, ei, input, dep_time, outcome)?;
    }
    Ok(matched_any)
}

fn verify_ninja_object_probes(
    req: &FreshnessCheck<'_>,
    snap: &mut NinjaSnapshot,
    graph: &NinjaFreshnessGraph<'_>,
    changed: (&Path, &Path, SystemTime),
    probe_cache: &mut ObjectDepProbeCache,
    outcome: &mut FreshnessOutcome,
) -> Result<bool, PortError> {
    let mut matched_alias = false;
    for &(ei, ref artifact_path, artifact_mtime) in graph.required_artifacts {
        let matched = probe_one_ninja_object(
            req,
            snap,
            graph,
            (ei, artifact_path, artifact_mtime),
            changed,
            (probe_cache, outcome),
        )?;
        matched_alias |= matched;
    }
    Ok(matched_alias)
}

fn probe_one_ninja_object(
    req: &FreshnessCheck<'_>,
    snap: &mut NinjaSnapshot,
    graph: &NinjaFreshnessGraph<'_>,
    artifact: (usize, &Path, SystemTime),
    changed: (&Path, &Path, SystemTime),
    state: (&mut ObjectDepProbeCache, &mut FreshnessOutcome),
) -> Result<bool, PortError> {
    let (ei, artifact_path, artifact_mtime) = artifact;
    let (input, input_key, input_mtime) = changed;
    let (probe_cache, outcome) = state;
    if outcome.ambiguous_objects.contains(artifact_path) {
        return Ok(false);
    }
    let edge = &snap.edges[ei];
    let has_depfile = edge.has_depfile;
    let is_compiler = edge.rule.contains("_COMPILER__");
    let is_linker_or_archive = edge.rule.contains("_LINKER__") || edge.rule.contains("_ARCHIVE");
    if is_linker_or_archive || (!has_depfile && !is_compiler) {
        return Ok(false);
    }
    let historical_deps = graph.edge_dep_keys.get(&ei);
    let direct_hit = historical_deps.is_some_and(|deps| deps.contains_key(input_key));
    if direct_hit {
        let needs_alias = has_depfile
            && historical_deps.is_some_and(|deps| {
                probe_cache.direct_hit_needs_alias_probe(req.project_root, deps, input_key)
            });
        if !needs_alias {
            return Ok(false);
        }
    }
    let primary_out = snap.edges[ei].outputs[0].clone();
    let primary_key = ninja_node_key(&primary_out);
    ensure_depfile_record_present(snap, has_depfile, &primary_out, &primary_key, req.name)?;
    let probe_req = ObjectProbeRequest {
        project_root: req.project_root,
        obj_path: artifact_path,
        obj_mtime: artifact_mtime,
        input,
        input_key,
        input_mtime,
        historical_deps,
        test_name: req.name,
        is_direct_hit: direct_hit,
    };
    let probe_match = probe_cache.verify_object_excludes_input(&probe_req, || {
        lookup_ninja_probe_command(snap, req.abs_build, &primary_key, &primary_out)
    })?;
    if !apply_ninja_probe_match(req, &probe_req, probe_match, outcome)? {
        return Ok(false);
    }
    if !direct_hit {
        let ctx = NinjaFreshnessCtx {
            abs_build: req.abs_build,
            edges: &snap.edges,
            data_flow_consumers: graph.data_flow_consumers,
            resolved_exe: graph.resolved_exe,
            exe_mtime: graph.exe_mtime,
            name: req.name,
        };
        verify_ninja_downstream_fresh(&ctx, ei, artifact_mtime, input)?;
    }
    Ok(true)
}

fn ensure_depfile_record_present(
    snap: &NinjaSnapshot,
    has_depfile: bool,
    primary_out: &str,
    primary_key: &str,
    name: &str,
) -> Result<(), PortError> {
    if has_depfile
        && !snap
            .deps
            .as_ref()
            .is_some_and(|map| map.contains_key(primary_key))
    {
        return Err(PortError::new(format!(
            "Ninja dependency record for {primary_out} (ctest {name:?}) is missing after build; cannot prove freshness"
        )));
    }
    Ok(())
}

fn lookup_ninja_probe_command(
    snap: &mut NinjaSnapshot,
    abs_build: &Path,
    primary_key: &str,
    primary_out: &str,
) -> Result<ProbeCommand, PortError> {
    let compdb = snap.ensure_compdb(abs_build)?;
    let (cwd, command) = compdb.get(primary_key).cloned().ok_or_else(|| {
        PortError::new(format!(
            "ninja -t compdb did not report a compile command for {primary_out}"
        ))
    })?;
    Ok(ProbeCommand::Raw { cwd, command })
}

fn apply_ninja_probe_match(
    req: &FreshnessCheck<'_>,
    probe_req: &ObjectProbeRequest<'_>,
    probe_match: ProbeMatch,
    outcome: &mut FreshnessOutcome,
) -> Result<bool, PortError> {
    match probe_match {
        ProbeMatch::NoMatch => Ok(false),
        ProbeMatch::FreshAlias => Ok(true),
        ProbeMatch::AmbiguousAlias => {
            if !is_safe_removable_object(req.abs_build, probe_req.obj_path) {
                return Err(PortError::new(format!(
                    "built artifact {} for ctest {:?} has ambiguous ancestor change for {} and cannot be safely refreshed",
                    probe_req.obj_path.display(),
                    req.name,
                    probe_req.input.display()
                )));
            }
            outcome
                .ambiguous_objects
                .insert(probe_req.obj_path.to_path_buf());
            Ok(true)
        }
        ProbeMatch::RepairableLeaf => {
            if !req.allow_repair || !is_safe_removable_object(req.abs_build, probe_req.obj_path) {
                return Err(stale_probe_err(probe_req));
            }
            outcome
                .ambiguous_objects
                .insert(probe_req.obj_path.to_path_buf());
            Ok(true)
        }
    }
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
    verify_ninja_artifact_mtime_with_path(ctx.abs_build, ctx.name, c_out, input, producer_mtime)
        .map(|(_, mtime)| mtime)
}
