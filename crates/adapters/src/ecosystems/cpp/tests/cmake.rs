//! CMake build directory ownership checks, generator target validation, command builders, regex
//! escaping, and filtered CTest registration verification for the ordered barrier.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hookah_application::error::PortError;
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool};

use crate::config::cpp::{CppConfig, is_safe_build_target, is_safe_relative_path};
use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::cpp::compilation::headers::escape_regex;
use crate::ecosystems::cpp::output::ctest::{JUNIT_FLAG, RegisteredTest};
use crate::ecosystems::output::normalize;
use crate::store::cache_dir::project_cache_dir;

use super::mapping::expected_executable;

const BUILD_TIMEOUT: Duration = Duration::from_secs(15);
const INSPECT_TIMEOUT: Duration = Duration::from_secs(10);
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
    if !is_safe_build_target(target) {
        return Err(PortError::new(format!(
            "CMake target {target:?} is a housekeeping rule or intermediate artifact, not a buildable project target"
        )));
    }
    let expected_rel = expected_executable.and_then(|rel| {
        let abs_exe = normalize(&project_root.join(rel));
        let norm_build = normalize(abs_build);
        abs_exe
            .strip_prefix(&norm_build)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
    });
    let target_dirs_path = abs_build.join("CMakeFiles").join("TargetDirectories.txt");
    if target_dirs_path.is_file() {
        return verify_from_target_directories(
            abs_build,
            &target_dirs_path,
            target,
            expected_rel.as_deref(),
            configuration,
        );
    }
    let makefile = abs_build.join("Makefile");
    if makefile.is_file() {
        return verify_makefile_target(abs_build, &makefile, target);
    }
    let ninja = ninja_manifest_path(abs_build, configuration);
    if let Some(ninja_path) = ninja {
        return verify_ninja_target(abs_build, &ninja_path, target, expected_rel.as_deref());
    }
    Ok(())
}

fn verify_from_target_directories(
    abs_build: &Path,
    target_dirs_path: &Path,
    target: &str,
    expected_rel: Option<&str>,
    configuration: Option<&str>,
) -> Result<(), PortError> {
    let text = fs::read_to_string(target_dirs_path)
        .map_err(|err| PortError::new(format!("cannot read TargetDirectories.txt: {err}")))?;
    let wanted_dir_name = format!("{target}.dir");
    let matched_dir = text.lines().map(str::trim).find(|line| {
        Path::new(line)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| {
                if cfg!(windows) {
                    name.eq_ignore_ascii_case(&wanted_dir_name)
                } else {
                    name == wanted_dir_name
                }
            })
    });
    let Some(target_dir_line) = matched_dir else {
        return Err(PortError::new(format!(
            "CMake target {target:?} is not a concrete project target in {}",
            abs_build.display()
        )));
    };
    if let Some(expected_exe) = expected_rel {
        let build_make = Path::new(target_dir_line).join("build.make");
        if build_make.is_file()
            && let Ok(make_text) = fs::read_to_string(&build_make)
        {
            verify_build_make_artifact(&make_text, target, expected_exe)?;
        } else if let Some(ninja_path) = ninja_manifest_path(abs_build, configuration)
            && let Ok(ninja_text) = fs::read_to_string(&ninja_path)
        {
            verify_ninja_artifact(&ninja_text, target, expected_exe)?;
        }
    }
    Ok(())
}

fn verify_build_make_artifact(
    make_text: &str,
    target: &str,
    expected_exe: &str,
) -> Result<(), PortError> {
    let marker = format!("CMakeFiles/{target}.dir/build:");
    for line in make_text.lines() {
        let Some((_, rhs)) = line.split_once(&marker) else {
            continue;
        };
        let outputs: Vec<&str> = rhs.split_whitespace().collect();
        if outputs.is_empty() {
            return Ok(());
        }
        let produces = outputs
            .iter()
            .any(|out| artifact_matches(out, expected_exe));
        if !produces {
            return Err(PortError::new(format!(
                "CMake target {target:?} produces {} instead of mapped executable {expected_exe:?}",
                outputs.join(", ")
            )));
        }
        return Ok(());
    }
    Ok(())
}

fn verify_makefile_target(
    abs_build: &Path,
    makefile: &Path,
    target: &str,
) -> Result<(), PortError> {
    if abs_build
        .join("CMakeFiles")
        .join(format!("{target}.dir"))
        .is_dir()
    {
        return Ok(());
    }
    let text = fs::read_to_string(makefile)
        .map_err(|err| PortError::new(format!("cannot read Makefile: {err}")))?;
    let rule_prefix = format!("{target}:");
    let lines: Vec<&str> = text.lines().collect();
    let has_makefile2_recipe = lines.iter().enumerate().any(|(idx, line)| {
        if !line.starts_with(&rule_prefix) {
            return false;
        }
        lines[idx + 1..]
            .iter()
            .take_while(|recipe| recipe.starts_with('\t'))
            .any(|recipe| recipe.contains("CMakeFiles/Makefile2"))
    });
    if !has_makefile2_recipe {
        return Err(PortError::new(format!(
            "CMake target {target:?} is not a verifiable project target in {}",
            abs_build.display()
        )));
    }
    Ok(())
}

fn ninja_manifest_path(abs_build: &Path, configuration: Option<&str>) -> Option<PathBuf> {
    if let Some(cfg) = configuration {
        let multi = abs_build.join(format!("build-{cfg}.ninja"));
        if multi.is_file() {
            return Some(multi);
        }
    }
    let single = abs_build.join("build.ninja");
    single.is_file().then_some(single)
}

fn verify_ninja_target(
    abs_build: &Path,
    ninja_path: &Path,
    target: &str,
    expected_rel: Option<&str>,
) -> Result<(), PortError> {
    let text = fs::read_to_string(ninja_path)
        .map_err(|err| PortError::new(format!("cannot read {}: {err}", ninja_path.display())))?;
    let has_target_dir = abs_build
        .join("CMakeFiles")
        .join(format!("{target}.dir"))
        .is_dir();
    let has_edge = text.lines().any(|line| is_ninja_target_edge(line, target));
    if !has_target_dir && !has_edge {
        return Err(PortError::new(format!(
            "CMake target {target:?} is not defined in {}",
            ninja_path.display()
        )));
    }
    if let Some(expected_exe) = expected_rel {
        verify_ninja_artifact(&text, target, expected_exe)?;
    }
    Ok(())
}

fn is_ninja_target_edge(line: &str, target: &str) -> bool {
    let Some(rest) = line.strip_prefix("build ") else {
        return false;
    };
    let Some((outputs, rule_and_deps)) = rest.split_once(':') else {
        return false;
    };
    let rule = rule_and_deps.split_whitespace().next().unwrap_or_default();
    if rule.contains("_COMPILER__") {
        return false;
    }
    outputs.split_whitespace().any(|out| {
        out == target || out.ends_with(&format!("/{target}")) || out == format!("{target}.exe")
    })
}

fn verify_ninja_artifact(
    ninja_text: &str,
    target: &str,
    expected_exe: &str,
) -> Result<(), PortError> {
    let phony_prefix = format!("build {target}: phony ");
    for line in ninja_text.lines() {
        if let Some(deps) = line.strip_prefix(&phony_prefix) {
            let items: Vec<&str> = deps.split_whitespace().collect();
            if !items.is_empty() && !items.iter().any(|dep| artifact_matches(dep, expected_exe)) {
                return Err(PortError::new(format!(
                    "CMake target {target:?} produces {} instead of mapped executable {expected_exe:?}",
                    items.join(", ")
                )));
            }
            return Ok(());
        }
    }
    Ok(())
}

fn artifact_matches(actual: &str, expected: &str) -> bool {
    let a = actual.replace('\\', "/");
    let e = expected.replace('\\', "/");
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
    let Some(home_dir) = parse_cmake_home_dir(&text) else {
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

fn parse_cmake_home_dir(cache_text: &str) -> Option<String> {
    for line in cache_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("CMAKE_HOME_DIRECTORY:")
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
    let mut args = vec![
        Arg::Literal("--build".into()),
        Arg::Literal(build_dir.to_string_lossy().into_owned()),
    ];
    if let Some(cfg) = configuration {
        args.push(Arg::Literal("--config".into()));
        args.push(Arg::Literal(cfg.into()));
    }
    args.push(Arg::Literal("--target".into()));
    args.push(Arg::Literal(target.into()));
    Tool {
        name: "cmake-build".into(),
        kind: CheckKind::Test,
        command: CommandSpec::new(cmake_program, args, project_root, BUILD_TIMEOUT),
    }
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
    let mut args = vec![
        Arg::Literal("--test-dir".into()),
        Arg::Literal(build_dir.to_string_lossy().into_owned()),
    ];
    if let Some(cfg) = configuration {
        args.push(Arg::Literal("-C".into()));
        args.push(Arg::Literal(cfg.into()));
    }
    args.extend([
        Arg::Literal("-R".into()),
        Arg::Literal(anchored_regex.into()),
        Arg::Literal("--show-only=json-v1".into()),
    ]);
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
    let mut args = vec![
        Arg::Literal("--test-dir".into()),
        Arg::Literal(build_dir.to_string_lossy().into_owned()),
    ];
    if let Some(cfg) = configuration {
        args.push(Arg::Literal("-C".into()));
        args.push(Arg::Literal(cfg.into()));
    }
    args.extend([
        Arg::Literal("-R".into()),
        Arg::Literal(anchored_regex.into()),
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

/// Verifies every selected test is present in the filtered CTest plan with a non-empty command,
/// matches any declared `executable`, and that CTest's filtered plan adds no unmapped extra tests
/// (such as `FIXTURES_REQUIRED` setup or cleanup tests not covered by `[[cpp.test]]`).
pub(crate) fn verify_registrations(
    project_root: &Path,
    cfg: &CppConfig,
    targets: &[String],
    planned: &[RegisteredTest],
) -> Result<Vec<String>, PortError> {
    let unique = deduplicate_targets(targets)?;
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
    for name in &unique {
        let reg = find_unique_registration(planned, name)?;
        let exe = reg
            .command
            .first()
            .filter(|cmd| !cmd.trim().is_empty())
            .ok_or_else(|| {
                PortError::new(format!(
                    "ctest registration {name:?} has no executable command"
                ))
            })?;
        if let Some(expected_rel) = expected_executable(cfg, name) {
            verify_executable_path(project_root, name, exe, expected_rel)?;
        }
    }
    Ok(unique)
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

fn verify_executable_path(
    project_root: &Path,
    name: &str,
    registered_exe: &str,
    expected_rel: &Path,
) -> Result<(), PortError> {
    let actual_path = resolve_against_root(project_root, Path::new(registered_exe));
    let actual_key = canonical_key(&actual_path);
    let expected_abs = project_root.join(expected_rel);
    if actual_key == canonical_key(&expected_abs) {
        return Ok(());
    }
    if cfg!(windows) && expected_abs.extension().is_none() {
        let with_exe = expected_abs.with_extension("exe");
        if actual_key == canonical_key(&with_exe) {
            return Ok(());
        }
    }
    Err(PortError::new(format!(
        "ctest registration for {name:?} runs {registered_exe:?}, expected {}",
        expected_rel.display()
    )))
}

fn resolve_against_root(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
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
            },
            RegisteredTest {
                name: "CaseC".into(),
                command: vec![exe.to_string_lossy().into_owned()],
            },
            RegisteredTest {
                name: "FixtureCleanup".into(),
                command: vec![exe.to_string_lossy().into_owned()],
            },
        ];

        let err = verify_registrations(&proj, &cfg, &["CaseC".into()], &planned).unwrap_err();
        let _ = fs::remove_dir_all(&proj);

        assert!(err.message().contains("FixtureSetup"));
        assert!(err.message().contains("FixtureCleanup"));
    }

    #[test]
    fn verify_configured_build_target_checks_makefile_and_ninja_and_rejects_helpers() {
        let proj = scratch_dir("gen-target");
        let make_build = proj.join("make_build");
        fs::create_dir_all(&make_build).unwrap();
        fs::write(
            make_build.join("Makefile"),
            concat!(
                "math_test: cmake_check_build_system\n",
                "\t$(MAKE) -f CMakeFiles/Makefile2 math_test\n",
                "a.o: a.cpp.o\n",
                "cmake_check_build_system:\n",
                "\t@true\n",
            ),
        )
        .unwrap();
        let ninja_build = proj.join("ninja_build");
        fs::create_dir_all(&ninja_build).unwrap();
        fs::write(
            ninja_build.join("build.ninja"),
            "build math_test: phony bin/math_test\n",
        )
        .unwrap();

        assert!(
            verify_configured_build_target(&proj, &make_build, "math_test", None, None).is_ok()
        );
        assert!(
            verify_configured_build_target(
                &proj,
                &make_build,
                "cmake_check_build_system",
                None,
                None
            )
            .is_err()
        );
        assert!(verify_configured_build_target(&proj, &make_build, "a.o", None, None).is_err());
        assert!(verify_configured_build_target(&proj, &make_build, "missing", None, None).is_err());
        assert!(
            verify_configured_build_target(
                &proj,
                &ninja_build,
                "math_test",
                Some(Path::new("ninja_build/bin/math_test")),
                None
            )
            .is_ok()
        );
        assert!(
            verify_configured_build_target(
                &proj,
                &ninja_build,
                "math_test",
                Some(Path::new("ninja_build/bin/other_exe")),
                None
            )
            .is_err()
        );
        assert!(
            verify_configured_build_target(&proj, &ninja_build, "missing", None, None).is_err()
        );
        let _ = fs::remove_dir_all(&proj);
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
}
