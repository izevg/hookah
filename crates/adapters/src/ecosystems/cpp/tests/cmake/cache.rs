//! Build-graph manifest fingerprinting, active CMake generator resolution, target verification
//! dispatch, and validated post-build verification cache reuse across inspection.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use hookah_application::error::PortError;

use crate::config::cpp::is_safe_build_target;
use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::output::normalize;

use super::freshness::{
    FreshnessCheck, FreshnessOutcome, metadata_ctime, parse_cmake_cache_value,
    resolve_existing_executable,
};
use super::make::{
    Makefile2, parse_makefile2, verify_unix_makefiles_freshness, verify_unix_makefiles_target,
    verify_unix_makefiles_target_with_mf2,
};
use super::ninja::{
    NinjaSnapshot, ninja_multi_config_manifest_path, verify_ninja_freshness, verify_ninja_target,
    verify_ninja_target_in_edges,
};
use super::probe::ObjectDepProbeCache;

pub(crate) fn is_make_ascii_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

pub(super) fn has_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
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

/// Filesystem identity stamp for a CMake/Ninja/Make manifest file so mid-run regeneration
/// (including same-tick renames or in-place rewrites) invalidates cached build graphs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileStamp {
    mtime: Option<SystemTime>,
    ctime: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    dev: u64,
}

pub(super) fn capture_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta.modified().ok();
    let ctime = metadata_ctime(&meta);
    let len = meta.len();
    #[cfg(unix)]
    let (ino, dev) = {
        use std::os::unix::fs::MetadataExt;
        (meta.ino(), meta.dev())
    };
    Some(FileStamp {
        mtime,
        ctime,
        len,
        #[cfg(unix)]
        ino,
        #[cfg(unix)]
        dev,
    })
}

pub(super) fn fingerprint_matches(entries: &[(PathBuf, Option<FileStamp>)]) -> bool {
    entries
        .iter()
        .all(|(path, expected)| capture_file_stamp(path) == *expected)
}

/// Active CMake generator parsed from `<abs_build>/CMakeCache.txt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ActiveGenerator {
    UnixMakefiles,
    Ninja,
    NinjaMultiConfig,
}

pub(super) fn read_active_generator(abs_build: &Path) -> Result<ActiveGenerator, PortError> {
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

#[derive(Default)]
pub(crate) struct PostBuildVerificationCache {
    configuration: Option<String>,
    cmake_cache_stamp: Option<(PathBuf, FileStamp)>,
    generator: Option<ActiveGenerator>,
    pub(super) makefile2: Option<(PathBuf, FileStamp, Makefile2)>,
    pub(super) ninja_snapshots: HashMap<(PathBuf, Option<String>), NinjaSnapshot>,
    pub(super) probe_cache: ObjectDepProbeCache,
}

impl PostBuildVerificationCache {
    pub(super) fn with_env(
        configuration: Option<&str>,
        project_env: Vec<(String, String)>,
    ) -> Self {
        Self {
            configuration: configuration.map(str::to_owned),
            probe_cache: ObjectDepProbeCache::with_env(project_env),
            ..Self::default()
        }
    }

    /// Re-stats every fingerprinted CMake, Makefile2, and Ninja manifest before reusing this cache
    /// in `finalize_tests`. When manifests are unchanged, preserves the cached build-graph
    /// snapshots while resetting [`ObjectDepProbeCache`] so post-inspection symlink or path changes
    /// are always re-resolved against the live filesystem.
    pub(super) fn validate_for_reuse(
        mut self,
        abs_build: &Path,
        configuration: Option<&str>,
        project_env: &[(String, String)],
    ) -> Self {
        if self.is_valid_for(abs_build, configuration) {
            self.probe_cache = ObjectDepProbeCache::with_env(project_env.to_vec());
            self
        } else {
            Self::with_env(configuration, project_env.to_vec())
        }
    }

    fn is_valid_for(&self, abs_build: &Path, configuration: Option<&str>) -> bool {
        if self.configuration.as_deref() != configuration {
            return false;
        }
        let cache_path = abs_build.join("CMakeCache.txt");
        if self.generator.is_some() {
            let Some((ref path, ref stamp)) = self.cmake_cache_stamp else {
                return false;
            };
            if path != &cache_path || capture_file_stamp(path).as_ref() != Some(stamp) {
                return false;
            }
        }
        if let Some((ref mf2_path, ref mf2_stamp, _)) = self.makefile2
            && capture_file_stamp(mf2_path).as_ref() != Some(mf2_stamp)
        {
            return false;
        }
        self.ninja_snapshots
            .values()
            .all(NinjaSnapshot::fingerprint_matches)
    }

    pub(super) fn generator(&mut self, abs_build: &Path) -> Result<ActiveGenerator, PortError> {
        if let Some(active) = self.generator {
            return Ok(active);
        }
        let cache_path = abs_build.join("CMakeCache.txt");
        let stamp = capture_file_stamp(&cache_path);
        let active = read_active_generator(abs_build)?;
        self.cmake_cache_stamp = stamp.map(|s| (cache_path, s));
        self.generator = Some(active);
        Ok(active)
    }

    pub(super) fn ensure_makefile2(&mut self, abs_build: &Path) -> Result<(), PortError> {
        if self.makefile2.is_none() {
            let mf2_path = abs_build.join("CMakeFiles").join("Makefile2");
            let mf2 = parse_makefile2(abs_build)?;
            let stamp = capture_file_stamp(&mf2_path)
                .ok_or_else(|| PortError::new(format!("cannot stat {}", mf2_path.display())))?;
            self.makefile2 = Some((mf2_path, stamp, mf2));
        }
        Ok(())
    }

    pub(super) fn makefile2_ref(&self) -> Result<&Makefile2, PortError> {
        self.makefile2
            .as_ref()
            .map(|(_, _, mf2)| mf2)
            .ok_or_else(|| PortError::new("failed to cache CMakeFiles/Makefile2"))
    }

    pub(super) fn ensure_ninja_snapshot(
        &mut self,
        abs_build: &Path,
        configuration: Option<&str>,
    ) -> Result<(PathBuf, Option<String>), PortError> {
        let key = (canonical_key(abs_build), configuration.map(str::to_owned));
        if !self.ninja_snapshots.contains_key(&key) {
            let ninja_path = self.resolve_ninja_manifest_path(abs_build, configuration)?;
            let snap = NinjaSnapshot::load(abs_build, ninja_path)?;
            self.ninja_snapshots.insert(key.clone(), snap);
        }
        Ok(key)
    }

    fn resolve_ninja_manifest_path(
        &mut self,
        abs_build: &Path,
        configuration: Option<&str>,
    ) -> Result<PathBuf, PortError> {
        match self.generator(abs_build)? {
            ActiveGenerator::Ninja => {
                let path = abs_build.join("build.ninja");
                if !path.is_file() {
                    return Err(PortError::new(format!(
                        "active Ninja generator is missing {}; cannot verify build graph",
                        path.display()
                    )));
                }
                Ok(path)
            }
            ActiveGenerator::NinjaMultiConfig => {
                ninja_multi_config_manifest_path(abs_build, configuration)
            }
            ActiveGenerator::UnixMakefiles => Err(PortError::new(
                "unexpected Ninja snapshot request for Unix Makefiles build",
            )),
        }
    }
}

pub(super) fn verify_configured_build_target_abs_cached(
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
            let mf2 = cache.makefile2_ref()?;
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

pub(super) fn verify_post_build_freshness_cached(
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
            let (_, _, mf2) = cache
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::tests::scratch_dir;
    use super::*;

    #[test]
    fn drive_prefix_recognizes_short_and_drive_relative_paths() {
        let drives = ["C:", "a:source.cpp", "", "x", "1:", "ab", "file.cpp"].map(has_drive_prefix);

        assert_eq!(drives, [true, true, false, false, false, false, false]);
    }

    #[test]
    fn make_continuations_flush_only_pending_text_at_eof() {
        let normal = join_make_continuations("a.o: a.cpp \\\r\n a.h\r\n");
        let pending = join_make_continuations("a.o: a.cpp\\");

        assert_eq!(normal, ["a.o: a.cpp   a.h"]);
        assert_eq!(pending, ["a.o: a.cpp "]);
    }

    #[test]
    fn fingerprints_detect_an_edited_file_and_a_newly_created_file() {
        let dir = scratch_dir("fingerprints");
        let tracked = dir.join("build.ninja");
        let missing = dir.join("optional.ninja");
        fs::write(&tracked, "initial").unwrap();
        let entries = [
            (tracked.clone(), capture_file_stamp(&tracked)),
            (missing.clone(), capture_file_stamp(&missing)),
        ];

        let unchanged = fingerprint_matches(&entries);
        fs::write(&tracked, "updated manifest").unwrap();
        let changed = fingerprint_matches(&entries);
        fs::write(&missing, "first version").unwrap();
        let created = fingerprint_matches(&entries[1..]);
        fs::remove_dir_all(dir).unwrap();

        assert_eq!([unchanged, changed, created], [true, false, false]);
    }

    #[test]
    fn cache_is_reusable_only_for_the_same_build_configuration_and_unchanged_stamp() {
        let dir = scratch_dir("cache-validity");
        let other = dir.join("other");
        fs::create_dir(&other).unwrap();
        let manifest = dir.join("CMakeCache.txt");
        fs::write(&manifest, "CMAKE_GENERATOR:INTERNAL=Ninja\n").unwrap();
        let mut cache = PostBuildVerificationCache::with_env(Some("Debug"), vec![]);
        cache.generator(&dir).unwrap();

        let same = cache.is_valid_for(&dir, Some("Debug"));
        let different_config = cache.is_valid_for(&dir, Some("Release"));
        let different_build = cache.is_valid_for(&other, Some("Debug"));
        fs::write(&manifest, "CMAKE_GENERATOR:INTERNAL=Ninja Multi-Config\n").unwrap();
        let changed = cache.is_valid_for(&dir, Some("Debug"));
        fs::remove_dir_all(dir).unwrap();

        assert_eq!(
            [same, different_config, different_build, changed],
            [true, false, false, false]
        );
    }

    #[test]
    fn reuse_retains_the_make_graph_only_until_makefile2_changes() {
        let tree = super::super::tests::BuildTree::new();
        let manifest = tree.write("CMakeFiles/Makefile2", "unit: first/rule\n");
        let mut cache = PostBuildVerificationCache::with_env(Some("Debug"), vec![]);
        cache.ensure_makefile2(&tree.0).unwrap();

        let reused = cache.validate_for_reuse(&tree.0, Some("Debug"), &[]);
        let unchanged = reused.is_valid_for(&tree.0, Some("Debug"));
        fs::write(manifest, "unit: second/rule\n").unwrap();
        let changed = reused.is_valid_for(&tree.0, Some("Debug"));
        let refreshed = reused.validate_for_reuse(&tree.0, Some("Debug"), &[]);

        assert!(unchanged);
        assert!(!changed);
        assert!(refreshed.is_valid_for(&tree.0, Some("Debug")));
    }

    #[cfg(unix)]
    #[test]
    fn verification_cache_passes_project_environment_to_dependency_probe() {
        use super::super::probe::{ObjectProbeRequest, ProbeCommand, ProbeMatch};
        use std::os::unix::fs::PermissionsExt;

        let root = scratch_dir("probe-env");
        fs::write(root.join("src.cpp"), "").unwrap();
        let compiler = root.join("clang");
        fs::write(&compiler, "#!/bin/sh\n[ \"$HOOKAH_TEST_DEP_PROBE\" = expected ] || exit 5\nprintf 'probe: src.cpp\\n'\n").unwrap();
        fs::set_permissions(&compiler, fs::Permissions::from_mode(0o700)).unwrap();
        let object = root.join("obj.o");
        let input = root.join("unrelated.hpp");
        let request = ObjectProbeRequest {
            project_root: &root,
            obj_path: &object,
            obj_mtime: SystemTime::UNIX_EPOCH,
            input: &input,
            input_key: &input,
            input_mtime: SystemTime::UNIX_EPOCH,
            historical_deps: None,
            test_name: "Unit",
            is_direct_hit: false,
        };
        let mut cache = PostBuildVerificationCache::with_env(
            Some("Debug"),
            vec![("HOOKAH_TEST_DEP_PROBE".into(), "expected".into())],
        );

        let result = cache
            .probe_cache
            .verify_object_excludes_input(&request, || {
                Ok(ProbeCommand::Argv {
                    cwd: root.clone(),
                    argv: vec![
                        compiler.to_string_lossy().into_owned(),
                        "-c".into(),
                        "src.cpp".into(),
                    ],
                })
            });
        fs::remove_dir_all(root).unwrap();

        assert_eq!(result.unwrap(), ProbeMatch::NoMatch);
    }
}
