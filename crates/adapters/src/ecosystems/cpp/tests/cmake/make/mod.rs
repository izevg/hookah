//! Unix Makefiles build-graph validation, `Makefile2` dispatch verification, and post-build
//! freshness checking with compiler dependency verification for older compiled objects.

mod graph;
mod makefile2;
mod vars;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use hookah_application::error::PortError;

use crate::ecosystems::cpp::compilation::database::canonical_key;

use super::probe::{ObjectDepProbeCache, ObjectProbeRequest, ProbeMatch, stale_probe_err};
use super::{
    FreshnessCheck, FreshnessOutcome, effective_recorded_dep_time, input_modified_time,
    is_safe_removable_object, resolve_existing_executable,
};

pub(super) use makefile2::{Makefile2, parse_makefile2};

use graph::{MakeTargetGraph, parse_make_probe_command, parse_make_target_graph};
use makefile2::{collect_makefile2_closure, resolve_makefile2_target_dir};

pub(super) fn verify_unix_makefiles_target(
    abs_build: &Path,
    target: &str,
    expected_abs: Option<&Path>,
) -> Result<(), PortError> {
    let mf2 = parse_makefile2(abs_build)?;
    verify_unix_makefiles_target_with_mf2(abs_build, &mf2, target, expected_abs)
}

pub(super) fn verify_unix_makefiles_target_with_mf2(
    abs_build: &Path,
    mf2: &Makefile2,
    target: &str,
    expected_abs: Option<&Path>,
) -> Result<(), PortError> {
    let (_, target_dir) = resolve_makefile2_target_dir(abs_build, mf2, target)?;
    if let Some(expected_exe) = expected_abs {
        let build_make = target_dir.join("build.make");
        if !build_make.is_file() {
            return Err(PortError::new(format!(
                "missing {} for CMake target {target:?}; cannot verify mapped executable {}",
                build_make.display(),
                expected_exe.display()
            )));
        }
        let make_text = fs::read_to_string(&build_make).map_err(|err| {
            PortError::new(format!("cannot read {}: {err}", build_make.display()))
        })?;
        graph::verify_build_make_artifact(
            abs_build,
            &target_dir,
            &make_text,
            target,
            expected_exe,
        )?;
    }
    Ok(())
}

struct MakeFreshnessCtx<'a> {
    project_root: &'a Path,
    abs_build: &'a Path,
    graphs: &'a [MakeTargetGraph],
    resolved_exe: Option<&'a Path>,
    exe_mtime: Option<SystemTime>,
    name: &'a str,
    allow_repair: bool,
}

pub(super) fn verify_unix_makefiles_freshness(
    req: &FreshnessCheck<'_>,
    mf2: &Makefile2,
    resolved_exe: Option<&Path>,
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
    let (root_dir_token, _) = resolve_makefile2_target_dir(req.abs_build, mf2, req.target)?;
    let closure = collect_makefile2_closure(req.abs_build, mf2, &root_dir_token)?;
    let mut graphs = Vec::with_capacity(closure.len());
    for dir_token in closure {
        let is_root = dir_token == root_dir_token;
        graphs.push(parse_make_target_graph(
            req.abs_build,
            &dir_token,
            is_root,
            resolved_exe,
        )?);
    }
    let ctx = MakeFreshnessCtx {
        project_root: req.project_root,
        abs_build: req.abs_build,
        graphs: &graphs,
        resolved_exe,
        exe_mtime,
        name: req.name,
        allow_repair: req.allow_repair,
    };

    let mut outcome = FreshnessOutcome::default();
    for input in req.matched_inputs {
        verify_make_input_freshness(&ctx, input, probe_cache, &mut outcome)?;
    }
    verify_make_object_build_prereqs(&ctx)?;
    Ok(outcome)
}

fn verify_make_object_build_prereqs(ctx: &MakeFreshnessCtx<'_>) -> Result<(), PortError> {
    for graph in ctx.graphs {
        for obj in &graph.objects {
            let obj_mtime = fs::metadata(&obj.path)
                .and_then(|meta| meta.modified())
                .map_err(|_| {
                    PortError::new(format!(
                        "built object {} for ctest {:?} is missing after build; cannot prove freshness",
                        obj.path.display(),
                        ctx.name
                    ))
                })?;
            check_object_build_prereqs(&obj.path, obj_mtime, &obj.build_prereqs, ctx.name)?;
        }
    }
    Ok(())
}

fn check_object_build_prereqs(
    obj_path: &Path,
    obj_mtime: SystemTime,
    build_prereqs: &[PathBuf],
    name: &str,
) -> Result<(), PortError> {
    for prereq in build_prereqs {
        let prereq_mtime = fs::metadata(prereq)
            .and_then(|meta| meta.modified())
            .map_err(|err| {
                PortError::new(format!(
                    "cannot read timestamp of build prerequisite {} for object {} (ctest {name:?}): {err}",
                    prereq.display(),
                    obj_path.display()
                ))
            })?;
        if prereq_mtime > obj_mtime {
            return Err(PortError::new(format!(
                "built object {} for ctest {name:?} predates build prerequisite {}; rebuild did not refresh the object",
                obj_path.display(),
                prereq.display()
            )));
        }
    }
    Ok(())
}

/// Traces downstream data-flow `link_deps` consumers of `ambiguous_objects` across ALL selected
/// Make targets so shared static libraries relink every selected consumer together without
/// touching unrelated `MODULE` plugin harnesses.
pub(super) fn expand_make_consumers_across_targets(
    abs_build: &Path,
    mf2: &Makefile2,
    targets: &[(&str, Option<&Path>)],
    ambiguous_objects: &BTreeSet<PathBuf>,
    affected_targets: &mut BTreeSet<String>,
    make_consumers: &mut BTreeSet<PathBuf>,
) -> Result<(), PortError> {
    let (graphs_by_dir, root_dir_by_target) =
        collect_selection_make_graphs(abs_build, mf2, targets)?;
    let reached_dirs = propagate_make_consumers(&graphs_by_dir, ambiguous_objects, make_consumers);
    for (target, root_dir) in root_dir_by_target {
        if reached_dirs.contains(&root_dir) {
            affected_targets.insert(target.to_owned());
        }
    }
    Ok(())
}

type SelectionMakeGraphs<'a> = (HashMap<String, MakeTargetGraph>, Vec<(&'a str, String)>);

fn collect_selection_make_graphs<'a>(
    abs_build: &Path,
    mf2: &Makefile2,
    targets: &[(&'a str, Option<&Path>)],
) -> Result<SelectionMakeGraphs<'a>, PortError> {
    let mut graphs_by_dir: HashMap<String, MakeTargetGraph> = HashMap::new();
    let mut root_dir_by_target: Vec<(&'a str, String)> = Vec::with_capacity(targets.len());
    for &(target, explicit_exe) in targets {
        let (root_dir_token, _) = resolve_makefile2_target_dir(abs_build, mf2, target)?;
        root_dir_by_target.push((target, root_dir_token.clone()));
        for dir_token in collect_makefile2_closure(abs_build, mf2, &root_dir_token)? {
            if let std::collections::hash_map::Entry::Vacant(vac) = graphs_by_dir.entry(dir_token) {
                let is_root = vac.key() == &root_dir_token;
                let g = parse_make_target_graph(abs_build, vac.key(), is_root, explicit_exe)?;
                vac.insert(g);
            }
        }
    }
    Ok((graphs_by_dir, root_dir_by_target))
}

fn propagate_make_consumers(
    graphs_by_dir: &HashMap<String, MakeTargetGraph>,
    ambiguous_objects: &BTreeSet<PathBuf>,
    make_consumers: &mut BTreeSet<PathBuf>,
) -> BTreeSet<String> {
    let ambig_keys: BTreeSet<PathBuf> =
        ambiguous_objects.iter().map(|p| canonical_key(p)).collect();
    let mut queue: VecDeque<PathBuf> = ambig_keys.iter().cloned().collect();
    let mut seen: BTreeSet<PathBuf> = ambig_keys.clone();
    let mut reached_dirs = BTreeSet::new();
    for (dir_token, graph) in graphs_by_dir {
        if graph
            .objects
            .iter()
            .any(|obj| ambig_keys.contains(&canonical_key(&obj.path)))
        {
            reached_dirs.insert(dir_token.clone());
            enqueue_concrete_outputs(
                &graph.concrete_outputs,
                &mut seen,
                &mut queue,
                make_consumers,
            );
        }
    }
    while let Some(dep_key) = queue.pop_front() {
        for (dir_token, consumer) in graphs_by_dir {
            if consumer.link_deps.contains(&dep_key) {
                reached_dirs.insert(dir_token.clone());
                enqueue_concrete_outputs(
                    &consumer.concrete_outputs,
                    &mut seen,
                    &mut queue,
                    make_consumers,
                );
            }
        }
    }
    reached_dirs
}

fn verify_make_input_freshness(
    ctx: &MakeFreshnessCtx<'_>,
    input: &Path,
    probe_cache: &mut ObjectDepProbeCache,
    outcome: &mut FreshnessOutcome,
) -> Result<(), PortError> {
    let Some(input_mtime) = input_modified_time(input) else {
        return Ok(());
    };
    let input_key = canonical_key(input);
    let (mut matched_any_object, refreshed_deps) =
        verify_make_direct_objects(ctx, input, &input_key, input_mtime, outcome)?;
    verify_make_consumer_link_freshness(ctx, refreshed_deps, input)?;
    matched_any_object |=
        verify_unmatched_make_objects(ctx, input, &input_key, input_mtime, probe_cache, outcome)?;
    if !matched_any_object {
        verify_unmatched_make_artifacts(
            ctx.graphs,
            ctx.resolved_exe,
            ctx.exe_mtime,
            input,
            input_mtime,
            ctx.name,
        )?;
    }
    Ok(())
}

fn verify_make_direct_objects(
    ctx: &MakeFreshnessCtx<'_>,
    input: &Path,
    input_key: &Path,
    input_mtime: SystemTime,
    outcome: &mut FreshnessOutcome,
) -> Result<(bool, VecDeque<(PathBuf, SystemTime)>), PortError> {
    let mut matched_any = false;
    let mut refreshed_deps = VecDeque::new();
    for graph in ctx.graphs {
        for obj in &graph.objects {
            let Some(raw_paths) = obj.deps.get(input_key) else {
                continue;
            };
            matched_any = true;
            let obj_mtime = read_object_mtime(&obj.path, input, ctx.name)?;
            let dep_time =
                effective_recorded_dep_time(ctx.project_root, input, input_mtime, raw_paths)?;
            check_make_object_dep_time(
                ctx,
                graph,
                (&obj.path, obj_mtime),
                (input, dep_time),
                outcome,
            )?;
            refreshed_deps.push_back((canonical_key(&obj.path), obj_mtime));
            verify_graph_outputs_after_object(
                graph,
                obj_mtime,
                input,
                ctx.name,
                &mut refreshed_deps,
            )?;
        }
    }
    Ok((matched_any, refreshed_deps))
}

fn check_make_object_dep_time(
    ctx: &MakeFreshnessCtx<'_>,
    owner_graph: &MakeTargetGraph,
    obj: (&Path, SystemTime),
    changed: (&Path, super::RecordedDepTime),
    outcome: &mut FreshnessOutcome,
) -> Result<(), PortError> {
    let (obj_path, obj_mtime) = obj;
    let (input, dep_time) = changed;
    if dep_time.definite_time > obj_mtime {
        return Err(PortError::new(format!(
            "built object {} for ctest {:?} predates changed input {}; rebuild did not refresh the object",
            obj_path.display(),
            ctx.name,
            input.display()
        )));
    }
    if dep_time.ancestor_ctime.is_some_and(|ct| ct > obj_mtime) {
        if !is_safe_removable_object(ctx.abs_build, obj_path) {
            return Err(PortError::new(format!(
                "built object {} for ctest {:?} has ambiguous ancestor change for {} and cannot be safely refreshed",
                obj_path.display(),
                ctx.name,
                input.display()
            )));
        }
        outcome.ambiguous_objects.insert(obj_path.to_path_buf());
        collect_make_consumer_artifacts(
            ctx,
            owner_graph,
            obj_path,
            &mut outcome.ambiguous_make_consumers,
        );
    }
    Ok(())
}

fn collect_make_consumer_artifacts(
    ctx: &MakeFreshnessCtx<'_>,
    owner_graph: &MakeTargetGraph,
    obj_path: &Path,
    out: &mut BTreeSet<PathBuf>,
) {
    let mut queue = VecDeque::new();
    let mut seen = BTreeSet::new();
    let obj_key = canonical_key(obj_path);
    seen.insert(obj_key.clone());
    queue.push_back(obj_key);
    enqueue_concrete_outputs(&owner_graph.concrete_outputs, &mut seen, &mut queue, out);
    while let Some(dep_key) = queue.pop_front() {
        for consumer in ctx.graphs {
            if consumer.link_deps.contains(&dep_key) {
                enqueue_concrete_outputs(&consumer.concrete_outputs, &mut seen, &mut queue, out);
            }
        }
    }
}

fn enqueue_concrete_outputs(
    outputs: &[PathBuf],
    seen: &mut BTreeSet<PathBuf>,
    queue: &mut VecDeque<PathBuf>,
    out: &mut BTreeSet<PathBuf>,
) {
    for artifact in outputs {
        let Some(existing) = resolve_existing_executable(artifact) else {
            continue;
        };
        let key = canonical_key(&existing);
        if seen.insert(key.clone()) {
            queue.push_back(key);
        }
        out.insert(existing);
    }
}

fn verify_graph_outputs_after_object(
    graph: &MakeTargetGraph,
    obj_mtime: SystemTime,
    input: &Path,
    name: &str,
    refreshed_deps: &mut VecDeque<(PathBuf, SystemTime)>,
) -> Result<(), PortError> {
    for artifact in &graph.concrete_outputs {
        let existing = resolve_existing_executable(artifact).ok_or_else(|| {
            PortError::new(format!(
                "built artifact {} for ctest {name:?} predates changed input {}; artifact is missing after build",
                artifact.display(),
                input.display()
            ))
        })?;
        let artifact_mtime = fs::metadata(&existing)
            .and_then(|meta| meta.modified())
            .map_err(|err| {
                PortError::new(format!(
                    "cannot read timestamp of built artifact {} for ctest {name:?}: {err}",
                    existing.display()
                ))
            })?;
        if obj_mtime > artifact_mtime {
            return Err(PortError::new(format!(
                "built artifact {} for ctest {name:?} predates changed input {}; rebuild did not refresh the artifact",
                existing.display(),
                input.display()
            )));
        }
        refreshed_deps.push_back((canonical_key(&existing), artifact_mtime));
    }
    Ok(())
}

fn verify_unmatched_make_objects(
    ctx: &MakeFreshnessCtx<'_>,
    input: &Path,
    input_key: &Path,
    input_mtime: SystemTime,
    probe_cache: &mut ObjectDepProbeCache,
    outcome: &mut FreshnessOutcome,
) -> Result<bool, PortError> {
    let mut matched_alias = false;
    for graph in ctx.graphs {
        for obj in &graph.objects {
            if probe_one_make_object(
                ctx,
                graph,
                obj,
                (input, input_key, input_mtime),
                (probe_cache, outcome),
            )? {
                matched_alias = true;
            }
        }
    }
    Ok(matched_alias)
}

fn probe_one_make_object(
    ctx: &MakeFreshnessCtx<'_>,
    graph: &MakeTargetGraph,
    obj: &graph::MakeObjectNode,
    changed: (&Path, &Path, SystemTime),
    state: (&mut ObjectDepProbeCache, &mut FreshnessOutcome),
) -> Result<bool, PortError> {
    let (input, input_key, input_mtime) = changed;
    let (probe_cache, outcome) = state;
    if outcome.ambiguous_objects.contains(&obj.path) {
        return Ok(false);
    }
    let direct_hit = obj.deps.contains_key(input_key);
    if direct_hit
        && (!obj.has_scanner_deps
            || !probe_cache.direct_hit_needs_alias_probe(ctx.project_root, &obj.deps, input_key))
    {
        return Ok(false);
    }
    let obj_mtime = read_object_mtime(&obj.path, input, ctx.name)?;
    let probe_req = ObjectProbeRequest {
        project_root: ctx.project_root,
        obj_path: &obj.path,
        obj_mtime,
        input,
        input_key,
        input_mtime,
        historical_deps: Some(&obj.deps),
        test_name: ctx.name,
        is_direct_hit: direct_hit,
    };
    let probe_match = probe_cache.verify_object_excludes_input(&probe_req, || {
        let raw = obj.compile_command.as_deref().ok_or_else(|| {
            PortError::new(format!(
                "cannot locate compile command in build.make for {}",
                obj.path.display()
            ))
        })?;
        parse_make_probe_command(ctx.abs_build, raw)
    })?;
    if !apply_make_probe_match(ctx, graph, &probe_req, probe_match, outcome)? {
        return Ok(false);
    }
    if !direct_hit {
        let mut refreshed = VecDeque::new();
        refreshed.push_back((canonical_key(&obj.path), obj_mtime));
        verify_graph_outputs_after_object(graph, obj_mtime, input, ctx.name, &mut refreshed)?;
        verify_make_consumer_link_freshness(ctx, refreshed, input)?;
    }
    Ok(true)
}

fn apply_make_probe_match(
    ctx: &MakeFreshnessCtx<'_>,
    graph: &MakeTargetGraph,
    probe_req: &ObjectProbeRequest<'_>,
    probe_match: ProbeMatch,
    outcome: &mut FreshnessOutcome,
) -> Result<bool, PortError> {
    match probe_match {
        ProbeMatch::NoMatch => Ok(false),
        ProbeMatch::FreshAlias => Ok(true),
        ProbeMatch::AmbiguousAlias => {
            if !is_safe_removable_object(ctx.abs_build, probe_req.obj_path) {
                return Err(PortError::new(format!(
                    "built object {} for ctest {:?} has ambiguous ancestor change for {} and cannot be safely refreshed",
                    probe_req.obj_path.display(),
                    ctx.name,
                    probe_req.input.display()
                )));
            }
            record_make_repair_object(ctx, graph, probe_req.obj_path, outcome);
            Ok(true)
        }
        ProbeMatch::RepairableLeaf => {
            if !ctx.allow_repair || !is_safe_removable_object(ctx.abs_build, probe_req.obj_path) {
                return Err(stale_probe_err(probe_req));
            }
            record_make_repair_object(ctx, graph, probe_req.obj_path, outcome);
            Ok(true)
        }
    }
}

fn record_make_repair_object(
    ctx: &MakeFreshnessCtx<'_>,
    graph: &MakeTargetGraph,
    obj_path: &Path,
    outcome: &mut FreshnessOutcome,
) {
    outcome.ambiguous_objects.insert(obj_path.to_path_buf());
    collect_make_consumer_artifacts(ctx, graph, obj_path, &mut outcome.ambiguous_make_consumers);
}

fn verify_unmatched_make_artifacts(
    graphs: &[MakeTargetGraph],
    resolved_exe: Option<&Path>,
    exe_mtime: Option<SystemTime>,
    input: &Path,
    input_mtime: SystemTime,
    name: &str,
) -> Result<(), PortError> {
    if let (Some(exe), Some(mtime)) = (resolved_exe, exe_mtime)
        && input_mtime > mtime
    {
        return Err(PortError::new(format!(
            "built executable {} for ctest {name:?} predates changed input {}; rebuild did not refresh the binary",
            exe.display(),
            input.display()
        )));
    }
    for graph in graphs {
        for obj in &graph.objects {
            let obj_mtime = read_object_mtime(&obj.path, input, name)?;
            if input_mtime > obj_mtime {
                return Err(PortError::new(format!(
                    "built object {} for ctest {name:?} predates changed input {}; cannot prove freshness",
                    obj.path.display(),
                    input.display()
                )));
            }
        }
    }
    Ok(())
}

fn read_object_mtime(obj_path: &Path, input: &Path, name: &str) -> Result<SystemTime, PortError> {
    fs::metadata(obj_path)
        .and_then(|meta| meta.modified())
        .map_err(|_| {
            PortError::new(format!(
                "built object {} for ctest {name:?} is missing after build; cannot prove freshness for {}",
                obj_path.display(),
                input.display()
            ))
        })
}

fn verify_make_consumer_link_freshness(
    ctx: &MakeFreshnessCtx<'_>,
    mut queue: VecDeque<(PathBuf, SystemTime)>,
    input: &Path,
) -> Result<(), PortError> {
    let mut best_seen: HashMap<PathBuf, SystemTime> = HashMap::new();
    while let Some((dep_key, dep_mtime)) = queue.pop_front() {
        if best_seen
            .get(&dep_key)
            .is_some_and(|prev| *prev >= dep_mtime)
        {
            continue;
        }
        best_seen.insert(dep_key.clone(), dep_mtime);
        for consumer in ctx.graphs {
            if !consumer.link_deps.contains(&dep_key) {
                continue;
            }
            verify_single_consumer_fresh(ctx, consumer, dep_mtime, input, &mut queue)?;
        }
    }
    Ok(())
}

fn verify_single_consumer_fresh(
    ctx: &MakeFreshnessCtx<'_>,
    consumer: &MakeTargetGraph,
    dep_mtime: SystemTime,
    input: &Path,
    queue: &mut VecDeque<(PathBuf, SystemTime)>,
) -> Result<(), PortError> {
    if consumer.is_root
        && let (Some(resolved_exe), Some(exe_mtime)) = (ctx.resolved_exe, ctx.exe_mtime)
        && dep_mtime > exe_mtime
    {
        return Err(PortError::new(format!(
            "built executable {} for ctest {:?} predates changed input {}; rebuild did not relink the binary",
            resolved_exe.display(),
            ctx.name,
            input.display()
        )));
    }
    for artifact in &consumer.concrete_outputs {
        let existing = resolve_existing_executable(artifact).ok_or_else(|| {
            PortError::new(format!(
                "built artifact {} for ctest {:?} predates changed input {}; artifact is missing after build",
                artifact.display(),
                ctx.name,
                input.display()
            ))
        })?;
        let artifact_mtime = fs::metadata(&existing)
            .and_then(|meta| meta.modified())
            .map_err(|err| {
                PortError::new(format!(
                    "cannot read timestamp of built artifact {} for ctest {:?}: {err}",
                    existing.display(),
                    ctx.name
                ))
            })?;
        if dep_mtime > artifact_mtime {
            return Err(PortError::new(format!(
                "built artifact {} for ctest {:?} predates changed input {}; rebuild did not relink the artifact",
                existing.display(),
                ctx.name,
                input.display()
            )));
        }
        queue.push_back((canonical_key(&existing), artifact_mtime));
    }
    Ok(())
}
