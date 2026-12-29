//! CMake build directory ownership checks, generator target validation, command builders, regex
//! escaping, and filtered CTest registration verification for the ordered barrier.

mod make;
mod ninja;
mod probe;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hookah_application::error::PortError;
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool};

use crate::config::cpp::{CppConfig, is_safe_build_target, is_safe_relative_path};
use crate::ecosystems::cpp::compilation::database::{canonical_key, canonical_key_from_canonical};
use crate::ecosystems::cpp::compilation::headers::escape_regex;
use crate::ecosystems::cpp::output::ctest::{JUNIT_FLAG, RegisteredTest};
use crate::ecosystems::output::normalize;
use crate::store::cache_dir::project_cache_dir;

use super::mapping::mapping_for_test_name;

use make::{
    Makefile2, expand_make_consumers_across_targets, parse_makefile2,
    verify_unix_makefiles_freshness, verify_unix_makefiles_target,
    verify_unix_makefiles_target_with_mf2,
};
use ninja::{
    NinjaSnapshot, ninja_multi_config_manifest_path, target_consumes_any_object,
    verify_ninja_freshness, verify_ninja_target, verify_ninja_target_in_edges,
};
use probe::ObjectDepProbeCache;

const BUILD_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const INSPECT_TIMEOUT: Duration = Duration::from_secs(10);
const RUN_TIMEOUT: Duration = Duration::from_secs(120);

/// Validates that the configured CMake build directory exists inside `project_root` and that any
/// `CMakeCache.txt` in it belongs to `project_root`. Returns the project-relative build dir.
pub(crate) fn validated_build_dir(
    project_root: &Path,
    cfg: &CppConfig,
) -> Result<PathBuf, PortError> {
    let rel = cfg
        .build_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("build"));
    if !is_safe_relative_path(&rel) {
        return Err(PortError::new(format!(
            "invalid CMake build_dir {:?}",
            rel.display()
        )));
    }
    let abs_build = project_root.join(&rel);
    if !abs_build.is_dir() {
        return Err(PortError::new(format!(
            "CMake build directory {} does not exist",
            rel.display()
        )));
    }
    let root_key = canonical_key(project_root);
    let build_key = canonical_key(&abs_build);
    if !build_key.starts_with(&root_key) {
        return Err(PortError::new(format!(
            "CMake build directory {} resolves outside project root",
            rel.display()
        )));
    }
    verify_cmake_cache_owner(&abs_build, &root_key)?;
    Ok(rel)
}

/// Verifies `target` has affirmative evidence of being a concrete CMake project target (never a
/// housekeeping rule or intermediate object target) capable of producing `expected_executable`
/// when configured in the build tree at `abs_build`.
pub(crate) fn verify_configured_build_target(
    project_root: &Path,
    abs_build: &Path,
    target: &str,
    expected_executable: Option<&Path>,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    let expected_abs = expected_executable.map(|rel| normalize(&project_root.join(rel)));
    verify_configured_build_target_abs(abs_build, target, expected_abs.as_deref(), configuration)
}

/// Active CMake generator parsed from `<abs_build>/CMakeCache.txt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveGenerator {
    UnixMakefiles,
    Ninja,
    NinjaMultiConfig,
}

fn read_active_generator(abs_build: &Path) -> Result<ActiveGenerator, PortError> {
    let cache_path = abs_build.join("CMakeCache.txt");
    let text = fs::read_to_string(&cache_path).map_err(|err| {
        PortError::new(format!(
            "cannot read {} to verify active CMake generator: {err}",
            cache_path.display()
        ))
    })?;
    let generator = parse_cmake_cache_value(&text, "CMAKE_GENERATOR").ok_or_else(|| {
        PortError::new(format!(
            "{} does not specify CMAKE_GENERATOR; cannot verify build graph",
            cache_path.display()
        ))
    })?;
    match generator.as_str() {
        "Unix Makefiles" => Ok(ActiveGenerator::UnixMakefiles),
        "Ninja" => Ok(ActiveGenerator::Ninja),
        "Ninja Multi-Config" => Ok(ActiveGenerator::NinjaMultiConfig),
        other => Err(PortError::new(format!(
            "unsupported CMake generator {other:?}; cannot verify build graph for target"
        ))),
    }
}

/// Verifies `target` in `abs_build` is a concrete CMake project target and, when `expected_abs`
/// is supplied, proves a non-phony build rule produces that exact artifact under the active
/// `CMAKE_GENERATOR` recorded in `CMakeCache.txt`.
pub(crate) fn verify_configured_build_target_abs(
    abs_build: &Path,
    target: &str,
    expected_abs: Option<&Path>,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    if !is_safe_build_target(target) {
        return Err(PortError::new(format!(
            "CMake target {target:?} is a housekeeping rule or intermediate artifact, not a buildable project target"
        )));
    }
    match read_active_generator(abs_build)? {
        ActiveGenerator::UnixMakefiles => {
            verify_unix_makefiles_target(abs_build, target, expected_abs)
        }
        ActiveGenerator::Ninja => {
            let ninja_path = abs_build.join("build.ninja");
            if !ninja_path.is_file() {
                return Err(PortError::new(format!(
                    "active Ninja generator is missing {}; cannot verify target {target:?}",
                    ninja_path.display()
                )));
            }
            verify_ninja_target(abs_build, &ninja_path, target, expected_abs, None)
        }
        ActiveGenerator::NinjaMultiConfig => {
            let ninja_path = ninja_multi_config_manifest_path(abs_build, configuration)?;
            verify_ninja_target(abs_build, &ninja_path, target, expected_abs, configuration)
        }
    }
}

pub(super) fn same_target_token(actual: &str, expected: &str) -> bool {
    if cfg!(windows) {
        actual.eq_ignore_ascii_case(expected)
            || actual.eq_ignore_ascii_case(&format!("{expected}.exe"))
    } else {
        actual == expected
    }
}

pub(super) fn resolve_build_artifact(abs_build: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&abs_build.join(path))
    }
}

pub(super) fn join_make_continuations(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for raw in text.lines() {
        let trimmed_cr = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(prefix) = trimmed_cr.strip_suffix('\\') {
            current.push_str(prefix);
            current.push(' ');
        } else {
            current.push_str(trimmed_cr);
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

pub(crate) fn is_make_ascii_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

pub(super) fn has_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(super) fn artifact_matches_abs(
    abs_build: &Path,
    raw_output: &str,
    expected_abs: &Path,
) -> bool {
    let out_path = Path::new(raw_output);
    let actual_abs = if out_path.is_absolute() {
        normalize(out_path)
    } else {
        normalize(&abs_build.join(out_path))
    };
    if paths_match_executable(&actual_abs, expected_abs) {
        return true;
    }
    let actual_key = canonical_key(&actual_abs);
    let expected_key = canonical_key(expected_abs);
    paths_match_executable(&actual_key, &expected_key)
}

pub(super) fn paths_match_executable(actual: &Path, expected: &Path) -> bool {
    let a = actual.to_string_lossy().replace('\\', "/");
    let e = expected.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        a.eq_ignore_ascii_case(&e)
            || a.eq_ignore_ascii_case(&format!("{e}.exe"))
            || format!("{a}.exe").eq_ignore_ascii_case(&e)
    } else {
        a == e
    }
}

fn verify_cmake_cache_owner(abs_build: &Path, root_key: &Path) -> Result<(), PortError> {
    let cache_path = abs_build.join("CMakeCache.txt");
    if !cache_path.is_file() {
        return Ok(());
    }
    let text = fs::read_to_string(&cache_path)
        .map_err(|err| PortError::new(format!("cannot read CMakeCache.txt: {err}")))?;
    let Some(home_dir) = parse_cmake_cache_value(&text, "CMAKE_HOME_DIRECTORY") else {
        return Ok(());
    };
    let home_key = canonical_key(Path::new(&home_dir));
    if home_key != root_key {
        return Err(PortError::new(format!(
            "CMakeCache.txt CMAKE_HOME_DIRECTORY ({home_dir}) does not match project root"
        )));
    }
    Ok(())
}

pub(super) fn parse_cmake_cache_value(cache_text: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    for line in cache_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix)
            && let Some((_, value)) = rest.split_once('=')
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

/// Builds a `cmake --build <build_dir> [--config <cfg>] --target <target>` command.
pub(crate) fn build_command(
    cmake_program: &str,
    project_root: &Path,
    build_dir: &Path,
    configuration: Option<&str>,
    target: &str,
) -> Tool {
    build_command_for_targets(
        cmake_program,
        project_root,
        build_dir,
        configuration,
        &[target.to_owned()],
    )
}

/// Builds a coordinated `cmake --build <build_dir> [--config <cfg>] --target <targets...>` command.
pub(crate) fn build_command_for_targets(
    cmake_program: &str,
    project_root: &Path,
    build_dir: &Path,
    configuration: Option<&str>,
    targets: &[String],
) -> Tool {
    let mut args = vec![
        Arg::Literal("--build".into()),
        Arg::Literal(build_dir.to_string_lossy().into_owned()),
    ];
    if let Some(cfg) = configuration {
        args.push(Arg::Literal("--config".into()));
        args.push(Arg::Literal(cfg.into()));
    }
    args.push(Arg::Literal("--target".into()));
    for target in targets {
        args.push(Arg::Literal(target.clone()));
    }
    Tool {
        name: "cmake-build".into(),
        kind: CheckKind::Test,
        command: CommandSpec::new(cmake_program, args, project_root, BUILD_TIMEOUT),
    }
}

fn ctest_base_args(
    build_dir: &Path,
    configuration: Option<&str>,
    anchored_regex: &str,
) -> Vec<Arg> {
    let mut args = vec![
        Arg::Literal("--test-dir".into()),
        Arg::Literal(build_dir.to_string_lossy().into_owned()),
    ];
    if let Some(cfg) = configuration {
        args.push(Arg::Literal("-C".into()));
        args.push(Arg::Literal(cfg.into()));
    }
    args.push(Arg::Literal("-R".into()));
    args.push(Arg::Literal(anchored_regex.into()));
    args
}

/// Builds a filtered `ctest --test-dir <build_dir> [-C <cfg>] -R <regex> --show-only=json-v1`
/// inspection command so CTest itself reveals the exact plan including any fixture dependencies.
pub(crate) fn inspect_command(
    ctest_program: &str,
    project_root: &Path,
    build_dir: &Path,
    configuration: Option<&str>,
    anchored_regex: &str,
) -> Tool {
    let mut args = ctest_base_args(build_dir, configuration, anchored_regex);
    args.push(Arg::Literal("--show-only=json-v1".into()));
    Tool {
        name: "ctest-inspect".into(),
        kind: CheckKind::Test,
        command: CommandSpec::new(ctest_program, args, project_root, INSPECT_TIMEOUT),
    }
}

/// Builds the finalized `ctest` invocation writing JUnit XML to `junit_path`.
pub(crate) fn run_command(
    ctest_program: &str,
    project_root: &Path,
    build_dir: &Path,
    configuration: Option<&str>,
    anchored_regex: &str,
    junit_path: &Path,
) -> Tool {
    let mut args = ctest_base_args(build_dir, configuration, anchored_regex);
    args.extend([
        Arg::Literal("--output-on-failure".into()),
        Arg::Literal("--no-tests=error".into()),
        Arg::Literal(JUNIT_FLAG.into()),
        Arg::Literal(junit_path.to_string_lossy().into_owned()),
    ]);
    Tool {
        name: "ctest".into(),
        kind: CheckKind::Test,
        command: CommandSpec::new(ctest_program, args, project_root, RUN_TIMEOUT),
    }
}

/// Builds an anchored exact alternation regex `^(name1|name2)$` with every metacharacter escaped.
pub(crate) fn anchored_exact_regex(names: &[String]) -> String {
    let escaped: Vec<String> = names.iter().map(|name| escape_regex(name)).collect();
    format!("^({})$", escaped.join("|"))
}

/// Decodes an anchored exact alternation regex produced by [`anchored_exact_regex`] back into the
/// exact list of unescaped test names.
pub(crate) fn parse_anchored_exact_regex(pattern: &str) -> Option<Vec<String>> {
    let inner = pattern
        .strip_prefix("^(")
        .and_then(|p| p.strip_suffix(")$"))?;
    if inner.is_empty() {
        return None;
    }
    let names: Vec<String> = split_unescaped_alternates(inner)
        .into_iter()
        .map(|alt| unescape_regex_literal(&alt))
        .collect();
    (!names.is_empty() && names.iter().all(|name| !name.is_empty())).then_some(names)
}

/// Deduplicates non-empty selected CTest target names in stable order.
pub(crate) fn deduplicate_targets(targets: &[String]) -> Result<Vec<String>, PortError> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for target in targets {
        if !target.is_empty() && seen.insert(target.clone()) {
            out.push(target.clone());
        }
    }
    if out.is_empty() {
        return Err(PortError::new("no ctest targets selected"));
    }
    Ok(out)
}

#[derive(Default)]
pub(crate) struct PostBuildVerificationCache {
    generator: Option<ActiveGenerator>,
    makefile2: Option<Makefile2>,
    ninja_snapshots: HashMap<(PathBuf, Option<String>), NinjaSnapshot>,
    probe_cache: ObjectDepProbeCache,
}

impl PostBuildVerificationCache {
    fn with_env(project_env: Vec<(String, String)>) -> Self {
        Self {
            probe_cache: ObjectDepProbeCache::with_env(project_env),
            ..Self::default()
        }
    }

    fn generator(&mut self, abs_build: &Path) -> Result<ActiveGenerator, PortError> {
        if let Some(active) = self.generator {
            return Ok(active);
        }
        let active = read_active_generator(abs_build)?;
        self.generator = Some(active);
        Ok(active)
    }

    fn ensure_makefile2(&mut self, abs_build: &Path) -> Result<(), PortError> {
        if self.makefile2.is_none() {
            self.makefile2 = Some(parse_makefile2(abs_build)?);
        }
        Ok(())
    }

    fn ensure_ninja_snapshot(
        &mut self,
        abs_build: &Path,
        configuration: Option<&str>,
    ) -> Result<(PathBuf, Option<String>), PortError> {
        let key = (canonical_key(abs_build), configuration.map(str::to_owned));
        if !self.ninja_snapshots.contains_key(&key) {
            let ninja_path = match self.generator(abs_build)? {
                ActiveGenerator::Ninja => {
                    let path = abs_build.join("build.ninja");
                    if !path.is_file() {
                        return Err(PortError::new(format!(
                            "active Ninja generator is missing {}; cannot verify build graph",
                            path.display()
                        )));
                    }
                    path
                }
                ActiveGenerator::NinjaMultiConfig => {
                    ninja_multi_config_manifest_path(abs_build, configuration)?
                }
                ActiveGenerator::UnixMakefiles => {
                    return Err(PortError::new(
                        "unexpected Ninja snapshot request for Unix Makefiles build",
                    ));
                }
            };
            let snap = NinjaSnapshot::load(abs_build, ninja_path)?;
            self.ninja_snapshots.insert(key.clone(), snap);
        }
        Ok(key)
    }
}

fn verify_configured_build_target_abs_cached(
    abs_build: &Path,
    target: &str,
    expected_abs: Option<&Path>,
    configuration: Option<&str>,
    cache: &mut PostBuildVerificationCache,
) -> Result<(), PortError> {
    if !is_safe_build_target(target) {
        return Err(PortError::new(format!(
            "CMake target {target:?} is a housekeeping rule or intermediate artifact, not a buildable project target"
        )));
    }
    match cache.generator(abs_build)? {
        ActiveGenerator::UnixMakefiles => {
            cache.ensure_makefile2(abs_build)?;
            let mf2 = cache
                .makefile2
                .as_ref()
                .ok_or_else(|| PortError::new("failed to cache CMakeFiles/Makefile2"))?;
            verify_unix_makefiles_target_with_mf2(abs_build, mf2, target, expected_abs)
        }
        ActiveGenerator::Ninja | ActiveGenerator::NinjaMultiConfig => {
            let active_cfg = match cache.generator(abs_build)? {
                ActiveGenerator::NinjaMultiConfig => configuration,
                _ => None,
            };
            let key = cache.ensure_ninja_snapshot(abs_build, active_cfg)?;
            let snap = cache
                .ninja_snapshots
                .get(&key)
                .ok_or_else(|| PortError::new("failed to cache Ninja build snapshot"))?;
            verify_ninja_target_in_edges(
                abs_build,
                &snap.ninja_path,
                &snap.edges,
                target,
                expected_abs,
                active_cfg,
            )
        }
    }
}

pub(crate) struct RepairScan<'a> {
    pub(crate) project_root: &'a Path,
    pub(crate) abs_build: &'a Path,
    pub(crate) build_dir: &'a Path,
    pub(crate) cmake_program: &'a str,
    pub(crate) cfg: &'a CppConfig,
    pub(crate) configuration: Option<&'a str>,
    pub(crate) targets: &'a [String],
    pub(crate) matched_inputs: &'a BTreeMap<String, Vec<PathBuf>>,
    pub(crate) project_env: &'a [(String, String)],
}

pub(crate) struct RegistrationCheck<'a> {
    pub(crate) project_root: &'a Path,
    pub(crate) abs_build: &'a Path,
    pub(crate) cfg: &'a CppConfig,
    pub(crate) configuration: Option<&'a str>,
    pub(crate) targets: &'a [String],
    pub(crate) planned: &'a [RegisteredTest],
    pub(crate) matched_inputs: &'a BTreeMap<String, Vec<PathBuf>>,
    pub(crate) project_env: &'a [(String, String)],
}

struct RepairGroup {
    target: String,
    explicit_exe: Option<PathBuf>,
    rep_name: String,
    matched_inputs: Vec<PathBuf>,
}

/// Scans all selected targets together after the initial build pass to find ambiguous ancestor
/// directory mutations, traces affected data-flow link consumers across the entire selection,
/// invalidates only those safe artifacts strictly inside `abs_build`, and returns a single
/// coordinated `cmake --build` command to execute through the application runner BEFORE
/// `ctest --show-only=json-v1` runs. When no repair build is scheduled, also returns the
/// populated verification cache so `finalize_tests` avoids repeating unchanged graph/deps queries.
pub(crate) fn plan_post_build_repairs(
    req: &RepairScan<'_>,
) -> Result<(Vec<Tool>, Option<PostBuildVerificationCache>), PortError> {
    let unique = deduplicate_targets(req.targets)?;
    let groups = collect_repair_groups(req, &unique)?;
    let mut cache = PostBuildVerificationCache::with_env(req.project_env.to_vec());
    let mut ambiguous_objects = BTreeSet::new();
    let mut make_consumers = BTreeSet::new();
    let mut affected_targets = BTreeSet::new();
    let mut sample_name = String::new();
    for group in &groups {
        if group.matched_inputs.is_empty() {
            continue;
        }
        let fresh_req = FreshnessCheck {
            project_root: req.project_root,
            abs_build: req.abs_build,
            target: &group.target,
            configuration: req.configuration,
            name: &group.rep_name,
            exe_path: group.explicit_exe.as_deref(),
            matched_inputs: &group.matched_inputs,
        };
        let Ok(outcome) = verify_post_build_freshness_cached(&fresh_req, &mut cache) else {
            return Ok((Vec::new(), Some(cache)));
        };
        if !outcome.ambiguous_objects.is_empty() {
            if sample_name.is_empty() {
                sample_name = group.rep_name.clone();
            }
            affected_targets.insert(group.target.clone());
            ambiguous_objects.extend(outcome.ambiguous_objects);
            make_consumers.extend(outcome.ambiguous_make_consumers);
        }
    }
    if ambiguous_objects.is_empty() {
        return Ok((Vec::new(), Some(cache)));
    }
    expand_cross_target_consumers(
        req,
        &groups,
        &ambiguous_objects,
        &mut affected_targets,
        &mut make_consumers,
        &mut cache,
    )?;
    invalidate_ambiguous_artifacts(
        req.abs_build,
        &ambiguous_objects,
        &make_consumers,
        &sample_name,
    )?;
    let ordered_targets: Vec<String> = groups
        .iter()
        .filter(|g| affected_targets.contains(&g.target))
        .map(|g| g.target.clone())
        .collect();
    if ordered_targets.is_empty() {
        return Ok((Vec::new(), Some(cache)));
    }
    Ok((
        vec![build_command_for_targets(
            req.cmake_program,
            req.project_root,
            req.build_dir,
            req.configuration,
            &ordered_targets,
        )],
        None,
    ))
}

fn collect_repair_groups(
    req: &RepairScan<'_>,
    unique: &[String],
) -> Result<Vec<RepairGroup>, PortError> {
    let mut order: Vec<String> = Vec::new();
    let mut by_target: BTreeMap<String, (Option<PathBuf>, String, BTreeSet<PathBuf>)> =
        BTreeMap::new();
    for name in unique {
        let mapping = mapping_for_test_name(req.cfg, name)?;
        let explicit_exe = mapping
            .executable
            .as_deref()
            .map(|rel| normalize(&req.project_root.join(rel)));
        if !by_target.contains_key(&mapping.target) {
            order.push(mapping.target.clone());
        }
        let entry = by_target
            .entry(mapping.target.clone())
            .or_insert_with(|| (explicit_exe.clone(), name.clone(), BTreeSet::new()));
        if entry.0.is_none() && explicit_exe.is_some() {
            entry.0 = explicit_exe;
        }
        if let Some(inputs) = req.matched_inputs.get(name) {
            entry.2.extend(inputs.iter().cloned());
        }
    }
    Ok(order
        .into_iter()
        .filter_map(|target| {
            let (explicit_exe, rep_name, inputs) = by_target.remove(&target)?;
            Some(RepairGroup {
                target,
                explicit_exe,
                rep_name,
                matched_inputs: inputs.into_iter().collect(),
            })
        })
        .collect())
}

fn expand_cross_target_consumers(
    req: &RepairScan<'_>,
    groups: &[RepairGroup],
    ambiguous_objects: &BTreeSet<PathBuf>,
    affected_targets: &mut BTreeSet<String>,
    make_consumers: &mut BTreeSet<PathBuf>,
    cache: &mut PostBuildVerificationCache,
) -> Result<(), PortError> {
    match cache.generator(req.abs_build)? {
        ActiveGenerator::UnixMakefiles => {
            cache.ensure_makefile2(req.abs_build)?;
            let mf2 = cache
                .makefile2
                .as_ref()
                .ok_or_else(|| PortError::new("failed to cache CMakeFiles/Makefile2"))?;
            let target_pairs: Vec<(&str, Option<&Path>)> = groups
                .iter()
                .map(|g| (g.target.as_str(), g.explicit_exe.as_deref()))
                .collect();
            expand_make_consumers_across_targets(
                req.abs_build,
                mf2,
                &target_pairs,
                ambiguous_objects,
                affected_targets,
                make_consumers,
            )
        }
        ActiveGenerator::Ninja | ActiveGenerator::NinjaMultiConfig => {
            let active_cfg = match cache.generator(req.abs_build)? {
                ActiveGenerator::NinjaMultiConfig => req.configuration,
                _ => None,
            };
            let key = cache.ensure_ninja_snapshot(req.abs_build, active_cfg)?;
            let snap = cache
                .ninja_snapshots
                .get(&key)
                .ok_or_else(|| PortError::new("failed to cache Ninja build snapshot"))?;
            for group in groups {
                if affected_targets.contains(&group.target) {
                    continue;
                }
                if target_consumes_any_object(
                    req.abs_build,
                    snap,
                    &group.target,
                    active_cfg,
                    group.explicit_exe.as_deref(),
                    ambiguous_objects,
                    &group.rep_name,
                )? {
                    affected_targets.insert(group.target.clone());
                }
            }
            Ok(())
        }
    }
}

/// Verifies every selected test is present in the filtered CTest plan with a non-empty command,
/// proves the mapped build target produces the registered executable (both when `executable` is
/// explicitly configured and when omitted), verifies the built executable and active compilation
/// graph are not stale relative to any matched changed input file at full filesystem timestamp
/// precision (failing closed on any remaining ambiguity after the final build), and ensures
/// CTest's filtered plan adds no unmapped extra tests.
#[cfg(test)]
pub(crate) fn verify_registrations_checked(
    req: &RegistrationCheck<'_>,
) -> Result<Vec<String>, PortError> {
    verify_registrations_checked_with_cache(req, None)
}

pub(crate) fn verify_registrations_checked_with_cache(
    req: &RegistrationCheck<'_>,
    cached: Option<PostBuildVerificationCache>,
) -> Result<Vec<String>, PortError> {
    let unique = deduplicate_targets(req.targets)?;
    reject_unmapped_planned_tests(&unique, req.planned)?;
    let mut verifier = RegistrationVerifier {
        project_root: req.project_root,
        abs_build: req.abs_build,
        configuration: req.configuration,
        verified_omitted_targets: BTreeSet::new(),
        cache: cached
            .unwrap_or_else(|| PostBuildVerificationCache::with_env(req.project_env.to_vec())),
    };
    let mut freshness_groups: BTreeMap<(String, PathBuf), (PathBuf, String, BTreeSet<PathBuf>)> =
        BTreeMap::new();
    for name in &unique {
        let reg = find_unique_registration(req.planned, name)?;
        let exe = reg
            .command
            .first()
            .filter(|cmd| !cmd.trim().is_empty())
            .ok_or_else(|| {
                PortError::new(format!(
                    "ctest registration {name:?} has no executable command"
                ))
            })?;
        let mapping = mapping_for_test_name(req.cfg, name)?;
        let verified_exe = verifier.resolve_mapping_exe(reg, name, exe, mapping)?;
        if let Some(inputs) = req.matched_inputs.get(name)
            && !inputs.is_empty()
        {
            let group_key = (mapping.target.clone(), canonical_key(&verified_exe));
            let entry = freshness_groups
                .entry(group_key)
                .or_insert_with(|| (verified_exe.clone(), name.clone(), BTreeSet::new()));
            entry.2.extend(inputs.iter().cloned());
        }
    }
    for ((target, _), (verified_exe, rep_name, inputs_set)) in freshness_groups {
        let inputs: Vec<PathBuf> = inputs_set.into_iter().collect();
        let fresh_req = FreshnessCheck {
            project_root: req.project_root,
            abs_build: req.abs_build,
            target: &target,
            configuration: req.configuration,
            name: &rep_name,
            exe_path: Some(&verified_exe),
            matched_inputs: &inputs,
        };
        let outcome = verify_post_build_freshness_cached(&fresh_req, &mut verifier.cache)?;
        if !outcome.ambiguous_objects.is_empty() {
            return Err(ambiguous_unresolved_err(&outcome, &rep_name));
        }
    }
    Ok(unique)
}

fn ambiguous_unresolved_err(outcome: &FreshnessOutcome, name: &str) -> PortError {
    let sample = outcome
        .ambiguous_objects
        .iter()
        .next()
        .map_or_else(|| "<object>".to_owned(), |p| p.display().to_string());
    PortError::new(format!(
        "built object {sample} for ctest {name:?} predates an ancestor directory mutation and could not be refreshed"
    ))
}

fn invalidate_ambiguous_artifacts(
    abs_build: &Path,
    ambiguous_objects: &BTreeSet<PathBuf>,
    make_consumers: &BTreeSet<PathBuf>,
    name: &str,
) -> Result<(), PortError> {
    for obj in ambiguous_objects {
        if !is_safe_removable_object(abs_build, obj) {
            return Err(PortError::new(format!(
                "refusing to invalidate unsafe object path {} for ctest {name:?}",
                obj.display()
            )));
        }
        fs::remove_file(obj).map_err(|err| {
            PortError::new(format!(
                "cannot invalidate ambiguous object {} for ctest {name:?}: {err}",
                obj.display()
            ))
        })?;
    }
    for artifact in make_consumers {
        if is_safe_removable_build_artifact(abs_build, artifact) {
            fs::remove_file(artifact).map_err(|err| {
                PortError::new(format!(
                    "cannot invalidate Make consumer artifact {} for ctest {name:?}: {err}",
                    artifact.display()
                ))
            })?;
        }
    }
    Ok(())
}

fn reject_unmapped_planned_tests(
    unique: &[String],
    planned: &[RegisteredTest],
) -> Result<(), PortError> {
    let allowed: BTreeSet<&str> = unique.iter().map(String::as_str).collect();
    let extras: Vec<&str> = planned
        .iter()
        .map(|entry| entry.name.as_str())
        .filter(|name| !allowed.contains(name))
        .collect();
    if !extras.is_empty() {
        return Err(PortError::new(format!(
            "ctest filtered plan includes unmapped test(s) or fixture dependencies: {}",
            extras.join(", ")
        )));
    }
    Ok(())
}

struct RegistrationVerifier<'a> {
    project_root: &'a Path,
    abs_build: &'a Path,
    configuration: Option<&'a str>,
    verified_omitted_targets: BTreeSet<(String, PathBuf)>,
    cache: PostBuildVerificationCache,
}

impl RegistrationVerifier<'_> {
    fn resolve_mapping_exe(
        &mut self,
        reg: &RegisteredTest,
        name: &str,
        exe: &str,
        mapping: &crate::config::cpp::CppTestMapping,
    ) -> Result<PathBuf, PortError> {
        if let Some(expected_rel) = mapping.executable.as_deref() {
            return verify_executable_path(
                self.project_root,
                self.abs_build,
                reg.working_directory.as_deref(),
                name,
                exe,
                expected_rel,
            );
        }
        let candidate_abs = resolve_registered_artifact(
            self.abs_build,
            reg.working_directory.as_deref(),
            name,
            &mapping.target,
            exe,
        )?;
        let pair_key = (mapping.target.clone(), canonical_key(&candidate_abs));
        if self.verified_omitted_targets.insert(pair_key) {
            verify_configured_build_target_abs_cached(
                self.abs_build,
                &mapping.target,
                Some(&candidate_abs),
                self.configuration,
                &mut self.cache,
            )?;
        }
        Ok(candidate_abs)
    }
}

pub(super) struct FreshnessCheck<'a> {
    pub(super) project_root: &'a Path,
    pub(super) abs_build: &'a Path,
    pub(super) target: &'a str,
    pub(super) configuration: Option<&'a str>,
    pub(super) name: &'a str,
    pub(super) exe_path: Option<&'a Path>,
    pub(super) matched_inputs: &'a [PathBuf],
}

/// Returns `input`'s own modification time (taking the symlink's own mtime when `input` itself is
/// a symlink, never walking ancestor directories).
pub(super) fn input_modified_time(input: &Path) -> Option<SystemTime> {
    let mut latest = fs::metadata(input).ok()?.modified().ok()?;
    if let Ok(lmeta) = fs::symlink_metadata(input)
        && let Ok(lt) = lmeta.modified()
    {
        latest = latest.max(lt);
    }
    Some(latest)
}

#[cfg(unix)]
pub(super) fn metadata_ctime(meta: &fs::Metadata) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt;
    let secs = u64::try_from(meta.ctime()).ok()?;
    let nsecs = u64::try_from(meta.ctime_nsec()).ok()?;
    UNIX_EPOCH
        .checked_add(Duration::from_secs(secs))
        .and_then(|t| t.checked_add(Duration::from_nanos(nsecs)))
}

#[cfg(not(unix))]
pub(super) fn metadata_ctime(_meta: &fs::Metadata) -> Option<SystemTime> {
    None
}

#[derive(Debug, Default)]
pub(super) struct FreshnessOutcome {
    pub(super) ambiguous_objects: BTreeSet<PathBuf>,
    pub(super) ambiguous_make_consumers: BTreeSet<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SymlinkCheck {
    Fresh,
    Changed(SystemTime),
    DepthLimitExceeded,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RecordedDepTime {
    pub(super) definite_time: SystemTime,
    pub(super) ancestor_ctime: Option<SystemTime>,
}

pub(super) fn is_safe_removable_build_artifact(abs_build: &Path, path: &Path) -> bool {
    let Ok(lmeta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !lmeta.file_type().is_file() {
        return false;
    }
    let Ok(canon_obj) = dunce::canonicalize(path) else {
        return false;
    };
    let build_key = canonical_key(abs_build);
    let obj_key = canonical_key_from_canonical(canon_obj);
    obj_key.starts_with(&build_key) && obj_key != build_key
}

pub(super) fn is_safe_removable_object(abs_build: &Path, obj_path: &Path) -> bool {
    let is_obj_ext = obj_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("o") || e.eq_ignore_ascii_case("obj"));
    is_obj_ext && is_safe_removable_build_artifact(abs_build, obj_path)
}

fn merge_symlink_check(a: SymlinkCheck, b: SymlinkCheck) -> SymlinkCheck {
    match (a, b) {
        (SymlinkCheck::DepthLimitExceeded, _) | (_, SymlinkCheck::DepthLimitExceeded) => {
            SymlinkCheck::DepthLimitExceeded
        }
        (SymlinkCheck::Changed(t1), SymlinkCheck::Changed(t2)) => SymlinkCheck::Changed(t1.max(t2)),
        (SymlinkCheck::Changed(t), SymlinkCheck::Fresh)
        | (SymlinkCheck::Fresh, SymlinkCheck::Changed(t)) => SymlinkCheck::Changed(t),
        (SymlinkCheck::Fresh, SymlinkCheck::Fresh) => SymlinkCheck::Fresh,
    }
}

/// Walks every prefix component of `path` with `symlink_metadata` (`lstat`) and returns the newest
/// `mtime` or Unix `ctime` among any traversed symlink (recursively following chained targets up
/// to `MAX_SYMLINK_CHAIN` hops). Exceeding the hop bound fails closed as
/// [`SymlinkCheck::DepthLimitExceeded`].
pub(super) fn latest_symlink_change_along(path: &Path) -> SymlinkCheck {
    latest_symlink_change_bounded(path, 0)
}

fn latest_symlink_change_bounded(path: &Path, depth: u8) -> SymlinkCheck {
    const MAX_SYMLINK_CHAIN: u8 = 40;
    if depth >= MAX_SYMLINK_CHAIN {
        return SymlinkCheck::DepthLimitExceeded;
    }
    let mut cur = PathBuf::new();
    let mut state = SymlinkCheck::Fresh;
    for comp in path.components() {
        cur.push(comp);
        if !matches!(comp, Component::Normal(_)) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            continue;
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        state = merge_symlink_meta(state, &meta);
        if let Ok(target) = fs::read_link(&cur) {
            let resolved_target = if target.is_absolute() {
                target
            } else {
                cur.parent().map_or(target.clone(), |p| p.join(&target))
            };
            state = merge_symlink_check(
                state,
                latest_symlink_change_bounded(&resolved_target, depth + 1),
            );
            if state == SymlinkCheck::DepthLimitExceeded {
                return state;
            }
        }
    }
    state
}

fn merge_symlink_meta(mut state: SymlinkCheck, meta: &fs::Metadata) -> SymlinkCheck {
    if let Ok(mt) = meta.modified() {
        state = merge_symlink_check(state, SymlinkCheck::Changed(mt));
    }
    if let Some(ct) = metadata_ctime(meta) {
        state = merge_symlink_check(state, SymlinkCheck::Changed(ct));
    }
    state
}

/// Walks every ancestor directory of `path` strictly inside `project_root` (with no depth cap) and
/// returns the newest Unix `ctime` among those directories. Any ancestor `ctime > obj_mtime`
/// (whether `ctime > mtime` or `ctime == mtime`) is treated as an ambiguous directory mutation
/// resolved via targeted single-object invalidation and rebuild inside the validated build barrier.
fn ancestor_change_time(path: &Path, canon_root: &Path, norm_root: &Path) -> Option<SystemTime> {
    let mut latest: Option<SystemTime> = None;
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir == canon_root
            || dir == norm_root
            || (!dir.starts_with(canon_root) && !dir.starts_with(norm_root))
        {
            break;
        }
        if let Ok(meta) = fs::metadata(dir)
            && let Some(ct) = metadata_ctime(&meta)
        {
            latest = Some(latest.map_or(ct, |prev| prev.max(ct)));
        }
        cur = dir.parent();
    }
    latest
}

/// Computes definite and ambiguous-ancestor change times for a direct recorded dependency hit.
/// Fails closed if any traversed symlink chain exceeds the hop bound.
pub(super) fn effective_recorded_dep_time(
    project_root: &Path,
    input: &Path,
    input_mtime: SystemTime,
    raw_paths: &[PathBuf],
) -> Result<RecordedDepTime, PortError> {
    let mut definite_time = input_mtime;
    if let Some(ct) = fs::metadata(input).ok().and_then(|m| metadata_ctime(&m)) {
        definite_time = definite_time.max(ct);
    }
    if let Some(ct) = fs::symlink_metadata(input)
        .ok()
        .and_then(|m| metadata_ctime(&m))
    {
        definite_time = definite_time.max(ct);
    }
    apply_symlink_check(
        input,
        latest_symlink_change_along(input),
        &mut definite_time,
    )?;
    let norm_root = normalize(project_root);
    let canon_root = dunce::canonicalize(project_root).unwrap_or_else(|_| norm_root.clone());
    let mut ancestor_ctime: Option<SystemTime> = None;
    if let Ok(canon_input) = dunce::canonicalize(input)
        && let Some(rt) = ancestor_change_time(&canon_input, &canon_root, &norm_root)
    {
        ancestor_ctime = Some(ancestor_ctime.map_or(rt, |prev| prev.max(rt)));
    }
    for raw in raw_paths {
        apply_symlink_check(raw, latest_symlink_change_along(raw), &mut definite_time)?;
        let norm_raw = normalize(raw);
        if let Some(rt) = ancestor_change_time(&norm_raw, &canon_root, &norm_root) {
            ancestor_ctime = Some(ancestor_ctime.map_or(rt, |prev| prev.max(rt)));
        }
        let prefix = raw_prefix_before_parent(raw);
        if let Some(rt) = ancestor_change_time(&prefix, &canon_root, &norm_root) {
            ancestor_ctime = Some(ancestor_ctime.map_or(rt, |prev| prev.max(rt)));
        }
    }
    Ok(RecordedDepTime {
        definite_time,
        ancestor_ctime,
    })
}

fn raw_prefix_before_parent(raw: &Path) -> PathBuf {
    let mut prefix = PathBuf::new();
    for comp in raw.components() {
        if matches!(comp, Component::ParentDir) {
            break;
        }
        prefix.push(comp);
    }
    prefix
}

fn apply_symlink_check(
    path: &Path,
    check: SymlinkCheck,
    definite_time: &mut SystemTime,
) -> Result<(), PortError> {
    match check {
        SymlinkCheck::Fresh => Ok(()),
        SymlinkCheck::Changed(st) => {
            *definite_time = (*definite_time).max(st);
            Ok(())
        }
        SymlinkCheck::DepthLimitExceeded => Err(PortError::new(format!(
            "symlink chain depth limit exceeded for {}; cannot prove freshness",
            path.display()
        ))),
    }
}

fn verify_post_build_freshness_cached(
    req: &FreshnessCheck<'_>,
    cache: &mut PostBuildVerificationCache,
) -> Result<FreshnessOutcome, PortError> {
    if req.matched_inputs.is_empty() {
        return Ok(FreshnessOutcome::default());
    }
    let resolved_exe = match req.exe_path {
        Some(exe) => Some(resolve_existing_executable(exe).ok_or_else(|| {
            PortError::new(format!(
                "built executable {} for ctest {:?} does not exist after build",
                exe.display(),
                req.name
            ))
        })?),
        None => None,
    };
    match cache.generator(req.abs_build)? {
        ActiveGenerator::UnixMakefiles => {
            cache.ensure_makefile2(req.abs_build)?;
            let mf2 = cache
                .makefile2
                .as_ref()
                .ok_or_else(|| PortError::new("failed to cache CMakeFiles/Makefile2"))?;
            verify_unix_makefiles_freshness(
                req,
                mf2,
                resolved_exe.as_deref(),
                &mut cache.probe_cache,
            )
        }
        ActiveGenerator::Ninja | ActiveGenerator::NinjaMultiConfig => {
            let active_cfg = match cache.generator(req.abs_build)? {
                ActiveGenerator::NinjaMultiConfig => req.configuration,
                _ => None,
            };
            let key = cache.ensure_ninja_snapshot(req.abs_build, active_cfg)?;
            let snap = cache
                .ninja_snapshots
                .get_mut(&key)
                .ok_or_else(|| PortError::new("failed to cache Ninja build snapshot"))?;
            verify_ninja_freshness(
                req,
                active_cfg,
                resolved_exe.as_deref(),
                snap,
                &mut cache.probe_cache,
            )
        }
    }
}

/// Splits Make dependency-file tokens strictly on ASCII whitespace (`' '`, `'\t'`, `'\r'`,
/// `'\n'`), unescaping `$$` -> `$`, `\ ` -> ` `, `\#` -> `#`, and doubled backslashes preceding
/// ASCII whitespace or `#` per GNU Make / Clang `DependencyFile` rules while preserving Unicode
/// whitespace characters such as U+00A0 and U+2003 verbatim.
pub(crate) fn split_make_dep_words(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '$' && chars.get(i + 1) == Some(&'$') {
            cur.push('$');
            i += 2;
            continue;
        }
        if ch == '\\' {
            let start = i;
            while i < chars.len() && chars[i] == '\\' {
                i += 1;
            }
            let count = i - start;
            if let Some(&next) = chars.get(i)
                && (is_make_ascii_whitespace(next) || next == '#')
            {
                for _ in 0..(count / 2) {
                    cur.push('\\');
                }
                if count % 2 == 1 {
                    cur.push(next);
                    i += 1;
                }
            } else {
                for _ in 0..count {
                    cur.push('\\');
                }
            }
            continue;
        }
        if is_make_ascii_whitespace(ch) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            i += 1;
            continue;
        }
        cur.push(ch);
        i += 1;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub(super) fn resolve_existing_executable(exe_path: &Path) -> Option<PathBuf> {
    if exe_path.is_file() {
        return Some(exe_path.to_path_buf());
    }
    if cfg!(windows) && exe_path.extension().is_none() {
        let with_exe = exe_path.with_extension("exe");
        if with_exe.is_file() {
            return Some(with_exe);
        }
    }
    None
}

fn find_unique_registration<'a>(
    registered: &'a [RegisteredTest],
    name: &str,
) -> Result<&'a RegisteredTest, PortError> {
    let mut matches = registered.iter().filter(|entry| entry.name == name);
    let first = matches
        .next()
        .ok_or_else(|| PortError::new(format!("ctest registration missing for {name:?}")))?;
    if matches.next().is_some() {
        return Err(PortError::new(format!(
            "duplicate ctest registration for {name:?}"
        )));
    }
    Ok(first)
}

fn resolve_registered_artifact(
    abs_build: &Path,
    working_dir: Option<&Path>,
    name: &str,
    target: &str,
    registered_exe: &str,
) -> Result<PathBuf, PortError> {
    let raw = Path::new(registered_exe);
    if raw.is_absolute() || has_drive_prefix(registered_exe) {
        return Ok(normalize(raw));
    }
    if registered_exe.contains(['/', '\\']) {
        let base = working_dir.unwrap_or(abs_build);
        return Ok(normalize(&base.join(raw)));
    }
    Err(PortError::new(format!(
        "ctest registration for {name:?} runs non-artifact command {registered_exe:?}; cannot verify CMake target {target:?} produces it"
    )))
}

fn verify_executable_path(
    project_root: &Path,
    abs_build: &Path,
    working_dir: Option<&Path>,
    name: &str,
    registered_exe: &str,
    expected_rel: &Path,
) -> Result<PathBuf, PortError> {
    let base = working_dir.unwrap_or(abs_build);
    let actual_path = resolve_against_base(base, project_root, Path::new(registered_exe));
    let actual_key = canonical_key(&actual_path);
    let expected_abs = project_root.join(expected_rel);
    if actual_key == canonical_key(&expected_abs) {
        return Ok(actual_path);
    }
    if cfg!(windows) && expected_abs.extension().is_none() {
        let with_exe = expected_abs.with_extension("exe");
        if actual_key == canonical_key(&with_exe) {
            return Ok(actual_path);
        }
    }
    Err(PortError::new(format!(
        "ctest registration for {name:?} runs {registered_exe:?}, expected {}",
        expected_rel.display()
    )))
}

fn resolve_against_base(base: &Path, fallback_root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        let from_base = base.join(path);
        if from_base.exists() {
            from_base
        } else {
            fallback_root.join(path)
        }
    }
}

fn split_unescaped_alternates(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push('\\');
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '|' {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    parts.push(current);
    parts
}

fn unescape_regex_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Allocates a unique temporary JUnit XML file path strictly inside Hookah's project cache
/// directory. Never redirects outside the cache boundary.
pub(crate) fn allocate_junit_path(project_root: &Path) -> Result<PathBuf, PortError> {
    allocate_junit_path_in(project_cache_dir(project_root))
}

fn allocate_junit_path_in(cache_dir: Result<PathBuf, PortError>) -> Result<PathBuf, PortError> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let base = cache_dir.map_err(|err| {
        PortError::new(format!(
            "cannot allocate ctest JUnit report inside project cache: {err}"
        ))
    })?;
    fs::create_dir_all(&base).map_err(|err| {
        PortError::new(format!(
            "cannot create project cache directory {}: {err}",
            base.display()
        ))
    })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(base.join(format!("ctest-{}-{nanos}-{seq}.xml", std::process::id())))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use crate::config::cpp::CppTestMapping;

    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hookah-cmake-test-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dunce::canonicalize(dir).unwrap()
    }

    #[test]
    fn validated_build_dir_rejects_cmake_cache_pointing_elsewhere() {
        let proj = scratch_dir("proj");
        let other = scratch_dir("other");
        let build = proj.join("build");
        fs::create_dir_all(&build).unwrap();
        fs::write(
            build.join("CMakeCache.txt"),
            format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", other.display()),
        )
        .unwrap();
        let cfg = CppConfig {
            build_dir: Some(PathBuf::from("build")),
            ..CppConfig::default()
        };

        let err = validated_build_dir(&proj, &cfg).unwrap_err();
        let _ = fs::remove_dir_all(&proj);
        let _ = fs::remove_dir_all(&other);

        assert!(err.message().contains("CMAKE_HOME_DIRECTORY"));
    }

    #[test]
    fn anchored_exact_regex_round_trips_all_metacharacters() {
        let names = vec![r"Foo.Case[0]+(a|b)?*\^${}".to_owned(), "Bar.Two".to_owned()];

        let regex = anchored_exact_regex(&names);
        let parsed = parse_anchored_exact_regex(&regex).unwrap();

        assert_eq!(
            regex,
            r"^(Foo\.Case\[0\]\+\(a\|b\)\?\*\\\^\$\{\}|Bar\.Two)$"
        );
        assert_eq!(parsed, names);
    }

    #[test]
    fn verify_registrations_rejects_unmapped_fixture_dependency_in_filtered_plan() {
        let proj = scratch_dir("fixture-extra");
        let exe = proj.join("build/unit_bin");
        fs::create_dir_all(proj.join("build")).unwrap();
        fs::write(&exe, "").unwrap();
        let cfg = CppConfig {
            test: vec![CppTestMapping {
                target: "unit".into(),
                executable: Some(PathBuf::from("build/unit_bin")),
                names: vec!["CaseC".into()],
                ..CppTestMapping::default()
            }],
            ..CppConfig::default()
        };
        let planned = vec![
            RegisteredTest {
                name: "FixtureSetup".into(),
                command: vec![exe.to_string_lossy().into_owned()],
                working_directory: None,
            },
            RegisteredTest {
                name: "CaseC".into(),
                command: vec![exe.to_string_lossy().into_owned()],
                working_directory: None,
            },
            RegisteredTest {
                name: "FixtureCleanup".into(),
                command: vec![exe.to_string_lossy().into_owned()],
                working_directory: None,
            },
        ];

        let build = proj.join("build");
        let empty = BTreeMap::new();
        let targets = vec!["CaseC".into()];
        let err = verify_registrations_checked(&RegistrationCheck {
            project_root: &proj,
            abs_build: &build,
            cfg: &cfg,
            configuration: None,
            targets: &targets,
            planned: &planned,
            matched_inputs: &empty,
            project_env: &[],
        })
        .unwrap_err();
        let _ = fs::remove_dir_all(&proj);

        assert!(err.message().contains("FixtureSetup"));
        assert!(err.message().contains("FixtureCleanup"));
    }

    fn setup_make_target_fixture(proj: &Path) -> PathBuf {
        let make_build = proj.join("make_build");
        fs::create_dir_all(make_build.join("CMakeFiles/math_test.dir")).unwrap();
        fs::write(
            make_build.join("CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Unix Makefiles\n",
        )
        .unwrap();
        fs::write(
            make_build.join("CMakeFiles/Makefile2"),
            concat!(
                "CMakeFiles/math_test.dir/all:\n",
                "\t$(MAKE) -f CMakeFiles/math_test.dir/build.make CMakeFiles/math_test.dir/depend\n",
                "\t$(MAKE) -f CMakeFiles/math_test.dir/build.make CMakeFiles/math_test.dir/build\n",
                "CMakeFiles/math_test.dir/rule:\n",
                "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/math_test.dir/all\n",
                "math_test: CMakeFiles/math_test.dir/rule\n",
            ),
        )
        .unwrap();
        fs::write(
            make_build.join("CMakeFiles/math_test.dir/build.make"),
            concat!(
                "math_test: CMakeFiles/math_test.dir/a.cpp.o\n",
                "\t$(CMAKE_COMMAND) -E cmake_link_script CMakeFiles/math_test.dir/link.txt\n",
                "CMakeFiles/math_test.dir/build: math_test\n",
            ),
        )
        .unwrap();
        make_build
    }

    fn setup_ninja_target_fixture(proj: &Path) -> PathBuf {
        let ninja_build = proj.join("ninja_build");
        fs::create_dir_all(&ninja_build).unwrap();
        fs::write(
            ninja_build.join("CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Ninja\n",
        )
        .unwrap();
        fs::write(
            ninja_build.join("build.ninja"),
            concat!(
                "build bin/math_test: CXX_EXECUTABLE_LINKER__math_test_ math.o\n",
                "build math_test: phony bin/math_test\n",
                "build stale_alias: phony bin/stale_only\n",
            ),
        )
        .unwrap();
        ninja_build
    }

    #[test]
    fn verify_configured_build_target_checks_makefile_and_rejects_helpers() {
        let proj = scratch_dir("gen-make-target");
        let make_build = setup_make_target_fixture(&proj);

        let valid = verify_configured_build_target(&proj, &make_build, "math_test", None, None);
        let helper = verify_configured_build_target(
            &proj,
            &make_build,
            "cmake_check_build_system",
            None,
            None,
        );
        let obj = verify_configured_build_target(&proj, &make_build, "a.o", None, None);
        let missing = verify_configured_build_target(&proj, &make_build, "missing", None, None);
        let _ = fs::remove_dir_all(&proj);

        assert!(valid.is_ok());
        assert!(helper.is_err());
        assert!(obj.is_err());
        assert!(missing.is_err());
    }

    #[test]
    fn verify_configured_build_target_checks_ninja_and_rejects_mismatched_aliases() {
        let proj = scratch_dir("gen-ninja-target");
        let ninja_build = setup_ninja_target_fixture(&proj);

        let valid = verify_configured_build_target(
            &proj,
            &ninja_build,
            "math_test",
            Some(Path::new("ninja_build/bin/math_test")),
            None,
        );
        let wrong_exe = verify_configured_build_target(
            &proj,
            &ninja_build,
            "math_test",
            Some(Path::new("ninja_build/bin/other_exe")),
            None,
        );
        let stale_alias = verify_configured_build_target(
            &proj,
            &ninja_build,
            "stale_alias",
            Some(Path::new("ninja_build/bin/stale_only")),
            None,
        );
        let missing = verify_configured_build_target(&proj, &ninja_build, "missing", None, None);
        let _ = fs::remove_dir_all(&proj);

        assert!(valid.is_ok());
        assert!(wrong_exe.is_err());
        assert!(stale_alias.is_err());
        assert!(missing.is_err());
    }

    #[test]
    fn allocate_junit_path_fails_cleanly_when_cache_dir_is_unavailable() {
        let err = allocate_junit_path_in(Err(PortError::new("no cache dir"))).unwrap_err();

        assert!(err.message().contains("project cache"));
    }

    #[test]
    fn command_builders_include_filtered_regex_and_optional_configuration_flags() {
        let root = Path::new("/proj");
        let build = Path::new("build");
        let junit = Path::new("/cache/j.xml");

        let inspect = inspect_command("ctest", root, build, Some("Rel"), "^(A)$")
            .command
            .expand_args(&[]);
        let run = run_command("ctest", root, build, Some("Rel"), "^(A)$", junit)
            .command
            .expand_args(&[]);

        assert_eq!(
            inspect,
            vec![
                "--test-dir",
                "build",
                "-C",
                "Rel",
                "-R",
                "^(A)$",
                "--show-only=json-v1"
            ]
        );
        assert!(run.contains(&"-R".to_owned()));
        assert!(run.contains(&"^(A)$".to_owned()));
    }

    #[test]
    fn verify_configured_build_target_checks_ninja_direct_outputs_noop_and_escaped_spaces() {
        let proj = scratch_dir("ninja-spaces");
        let ninja_build = proj.join("build");
        fs::create_dir_all(ninja_build.join("CMakeFiles")).unwrap();
        fs::write(
            ninja_build.join("CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Ninja\n",
        )
        .unwrap();
        fs::write(
            ninja_build.join("CMakeFiles/TargetDirectories.txt"),
            format!(
                "{}\n{}\n{}\n",
                ninja_build.join("CMakeFiles/unit.dir").display(),
                ninja_build.join("CMakeFiles/other.dir").display(),
                ninja_build.join("CMakeFiles/noop.dir").display(),
            ),
        )
        .unwrap();
        fs::write(
            ninja_build.join("build.ninja"),
            concat!(
                "build my$ bin/unit: CXX_EXECUTABLE_LINKER__unit_ CMakeFiles/unit.dir/a.cpp.o\n",
                "build unit: phony my$ bin/unit\n",
                "build other: CXX_EXECUTABLE_LINKER__other_ CMakeFiles/other.dir/b.cpp.o\n",
                "build noop: phony\n",
            ),
        )
        .unwrap();

        let unit_ok = verify_configured_build_target(
            &proj,
            &ninja_build,
            "unit",
            Some(Path::new("build/my bin/unit")),
            None,
        );
        let other_err = verify_configured_build_target(
            &proj,
            &ninja_build,
            "other",
            Some(Path::new("build/my bin/unit")),
            None,
        );
        let noop_err = verify_configured_build_target(
            &proj,
            &ninja_build,
            "noop",
            Some(Path::new("build/my bin/unit")),
            None,
        );
        let _ = fs::remove_dir_all(&proj);

        assert!(unit_ok.is_ok());
        assert!(other_err.is_err());
        assert!(noop_err.is_err());
    }

    #[test]
    fn verify_configured_build_target_checks_make_direct_outputs_noop_and_escaped_spaces() {
        let proj = scratch_dir("make-spaces");
        let make_build = proj.join("make_build");
        let unit_dir = make_build.join("CMakeFiles/unit.dir");
        let noop_dir = make_build.join("CMakeFiles/noop.dir");
        fs::create_dir_all(&unit_dir).unwrap();
        fs::create_dir_all(&noop_dir).unwrap();
        fs::write(
            make_build.join("CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Unix Makefiles\n",
        )
        .unwrap();
        fs::write(
            make_build.join("CMakeFiles/Makefile2"),
            concat!(
                "CMakeFiles/unit.dir/all:\n",
                "\t$(MAKE) -f CMakeFiles/unit.dir/build.make CMakeFiles/unit.dir/depend\n",
                "\t$(MAKE) -f CMakeFiles/unit.dir/build.make CMakeFiles/unit.dir/build\n",
                "CMakeFiles/unit.dir/rule:\n",
                "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/unit.dir/all\n",
                "unit: CMakeFiles/unit.dir/rule\n",
                "CMakeFiles/noop.dir/all:\n",
                "\t$(MAKE) -f CMakeFiles/noop.dir/build.make CMakeFiles/noop.dir/depend\n",
                "\t$(MAKE) -f CMakeFiles/noop.dir/build.make CMakeFiles/noop.dir/build\n",
                "CMakeFiles/noop.dir/rule:\n",
                "\t$(MAKE) -f CMakeFiles/Makefile2 CMakeFiles/noop.dir/all\n",
                "noop: CMakeFiles/noop.dir/rule\n",
            ),
        )
        .unwrap();
        fs::write(
            unit_dir.join("build.make"),
            concat!(
                "my\\ bin/unit: CMakeFiles/unit.dir/a.cpp.o\n",
                "\t$(CMAKE_COMMAND) -E cmake_link_script CMakeFiles/unit.dir/link.txt\n",
                "CMakeFiles/unit.dir/build: my\\ bin/unit\n",
                ".PHONY : CMakeFiles/unit.dir/build\n",
            ),
        )
        .unwrap();
        fs::write(
            noop_dir.join("build.make"),
            concat!(
                "noop: CMakeFiles/noop\n",
                ".PHONY : noop\n",
                "CMakeFiles/noop.dir/build: noop\n",
                ".PHONY : CMakeFiles/noop.dir/build\n",
            ),
        )
        .unwrap();

        let unit_ok = verify_configured_build_target(
            &proj,
            &make_build,
            "unit",
            Some(Path::new("make_build/my bin/unit")),
            None,
        );
        let noop_self = verify_configured_build_target(
            &proj,
            &make_build,
            "noop",
            Some(Path::new("make_build/noop")),
            None,
        );
        let noop_other = verify_configured_build_target(
            &proj,
            &make_build,
            "noop",
            Some(Path::new("make_build/my bin/unit")),
            None,
        );
        let _ = fs::remove_dir_all(&proj);

        assert!(unit_ok.is_ok());
        assert!(noop_self.is_err());
        assert!(noop_other.is_err());
    }
}
