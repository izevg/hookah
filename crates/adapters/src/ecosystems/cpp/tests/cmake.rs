//! CMake build directory ownership checks, command builders, regex escaping, and registration
//! verification for the ordered CTest barrier.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hookah_application::error::PortError;
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool};

use crate::config::cpp::{CppConfig, is_safe_relative_path};
use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::cpp::compilation::headers::escape_regex;
use crate::ecosystems::cpp::output::ctest::{JUNIT_FLAG, RegisteredTest};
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

/// Builds a `ctest --test-dir <build_dir> [-C <cfg>] --show-only=json-v1` inspection command.
pub(crate) fn inspect_command(
    ctest_program: &str,
    project_root: &Path,
    build_dir: &Path,
    configuration: Option<&str>,
) -> Tool {
    let mut args = vec![
        Arg::Literal("--test-dir".into()),
        Arg::Literal(build_dir.to_string_lossy().into_owned()),
    ];
    if let Some(cfg) = configuration {
        args.push(Arg::Literal("-C".into()));
        args.push(Arg::Literal(cfg.into()));
    }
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

/// Verifies every selected test is registered with a non-empty executable command, matches any
/// declared `executable`, and causes no overselection against the anchored regex.
pub(crate) fn verify_registrations(
    project_root: &Path,
    cfg: &CppConfig,
    targets: &[String],
    registered: &[RegisteredTest],
) -> Result<Vec<String>, PortError> {
    let unique = deduplicate_targets(targets)?;
    for name in &unique {
        let reg = find_unique_registration(registered, name)?;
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
    let pattern = anchored_exact_regex(&unique);
    verify_no_overselection(&pattern, &unique, registered)?;
    Ok(unique)
}

fn deduplicate_targets(targets: &[String]) -> Result<Vec<String>, PortError> {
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

fn verify_no_overselection(
    anchored_pattern: &str,
    expected_names: &[String],
    registered: &[RegisteredTest],
) -> Result<(), PortError> {
    let allowed: BTreeSet<&str> = expected_names.iter().map(String::as_str).collect();
    let mut matched = 0usize;
    for entry in registered {
        if matches_anchored_alternation(anchored_pattern, &entry.name) {
            if !allowed.contains(entry.name.as_str()) {
                return Err(PortError::new(format!(
                    "ctest regex would overselect unintended test {:?}",
                    entry.name
                )));
            }
            matched += 1;
        }
    }
    if matched != expected_names.len() {
        return Err(PortError::new(format!(
            "ctest regex matched {matched} registered tests, expected {}",
            expected_names.len()
        )));
    }
    Ok(())
}

/// Evaluates an anchored literal alternation `^(escaped1|escaped2)$` produced by
/// [`anchored_exact_regex`].
fn matches_anchored_alternation(pattern: &str, candidate: &str) -> bool {
    let Some(inner) = pattern
        .strip_prefix("^(")
        .and_then(|p| p.strip_suffix(")$"))
    else {
        return false;
    };
    split_unescaped_alternates(inner)
        .into_iter()
        .any(|alt| unescape_regex_literal(&alt) == candidate)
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

/// Allocates a unique temporary JUnit XML file path inside Hookah's project cache directory.
pub(crate) fn allocate_junit_path(project_root: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let base = project_cache_dir(project_root).unwrap_or_else(|_| std::env::temp_dir());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    base.join(format!("ctest-{}-{nanos}-{seq}.xml", std::process::id()))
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
    fn anchored_exact_regex_escapes_all_metacharacters() {
        let names = vec![r"Foo.Case[0]+(a|b)?*\^${}".to_owned(), "Bar.Two".to_owned()];

        let regex = anchored_exact_regex(&names);

        assert_eq!(
            regex,
            r"^(Foo\.Case\[0\]\+\(a\|b\)\?\*\\\^\$\{\}|Bar\.Two)$"
        );
    }

    #[test]
    fn verify_registrations_rejects_missing_command_and_mismatched_executable() {
        let proj = scratch_dir("verify");
        let expected_exe = proj.join("build/unit_bin");
        let wrong_exe = proj.join("build/other_bin");
        fs::create_dir_all(proj.join("build")).unwrap();
        fs::write(&expected_exe, "").unwrap();
        fs::write(&wrong_exe, "").unwrap();
        let cfg = CppConfig {
            test: vec![CppTestMapping {
                target: "unit".into(),
                executable: Some(PathBuf::from("build/unit_bin")),
                names: vec!["Unit.A".into(), "Unit.B".into()],
                ..CppTestMapping::default()
            }],
            ..CppConfig::default()
        };
        let registered = vec![
            RegisteredTest {
                name: "Unit.A".into(),
                command: vec![],
            },
            RegisteredTest {
                name: "Unit.B".into(),
                command: vec![wrong_exe.to_string_lossy().into_owned()],
            },
        ];

        let no_cmd = verify_registrations(&proj, &cfg, &["Unit.A".into()], &registered);
        let bad_exe = verify_registrations(&proj, &cfg, &["Unit.B".into()], &registered);
        let _ = fs::remove_dir_all(&proj);

        assert!(no_cmd.unwrap_err().message().contains("no executable"));
        assert!(bad_exe.unwrap_err().message().contains("expected"));
    }

    #[test]
    fn verify_registrations_accepts_exact_match_and_ignores_unrelated_tests() {
        let proj = scratch_dir("exact");
        let exe = proj.join("build/unit_bin");
        fs::create_dir_all(proj.join("build")).unwrap();
        fs::write(&exe, "").unwrap();
        let cfg = CppConfig {
            test: vec![CppTestMapping {
                target: "unit".into(),
                executable: Some(PathBuf::from("build/unit_bin")),
                names: vec!["Unit.A".into()],
                ..CppTestMapping::default()
            }],
            ..CppConfig::default()
        };
        let registered = vec![
            RegisteredTest {
                name: "Unit.A".into(),
                command: vec![exe.to_string_lossy().into_owned()],
            },
            RegisteredTest {
                name: "Unit.AB".into(),
                command: vec![exe.to_string_lossy().into_owned()],
            },
        ];

        let verified = verify_registrations(&proj, &cfg, &["Unit.A".into()], &registered).unwrap();
        let _ = fs::remove_dir_all(&proj);

        assert_eq!(verified, vec!["Unit.A"]);
    }

    #[test]
    fn validated_build_dir_checks_default_unsafe_missing_and_matching_cache() {
        let proj = scratch_dir("val");
        let missing = validated_build_dir(&proj, &CppConfig::default());
        let unsafe_dir = validated_build_dir(
            &proj,
            &CppConfig {
                build_dir: Some(PathBuf::from("../escape")),
                ..CppConfig::default()
            },
        );
        let build = proj.join("build");
        fs::create_dir_all(&build).unwrap();
        let no_cache = validated_build_dir(&proj, &CppConfig::default());
        fs::write(build.join("CMakeCache.txt"), "OTHER:STRING=1\n").unwrap();
        let cache_no_home = validated_build_dir(&proj, &CppConfig::default());
        fs::write(
            build.join("CMakeCache.txt"),
            format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", proj.display()),
        )
        .unwrap();
        let cache_match = validated_build_dir(&proj, &CppConfig::default());
        let _ = fs::remove_dir_all(&proj);

        assert!(missing.is_err());
        assert!(unsafe_dir.is_err());
        assert_eq!(no_cache.unwrap(), PathBuf::from("build"));
        assert_eq!(cache_no_home.unwrap(), PathBuf::from("build"));
        assert_eq!(cache_match.unwrap(), PathBuf::from("build"));
    }

    #[test]
    fn command_builders_include_optional_configuration_flags() {
        let root = Path::new("/proj");
        let build = Path::new("build");
        let junit = Path::new("/tmp/j.xml");

        let b_no_cfg = build_command("cmake", root, build, None, "t")
            .command
            .expand_args(&[]);
        let b_cfg = build_command("cmake", root, build, Some("Rel"), "t")
            .command
            .expand_args(&[]);
        let i_no_cfg = inspect_command("ctest", root, build, None)
            .command
            .expand_args(&[]);
        let i_cfg = inspect_command("ctest", root, build, Some("Rel"))
            .command
            .expand_args(&[]);
        let r_no_cfg = run_command("ctest", root, build, None, "^(A)$", junit)
            .command
            .expand_args(&[]);
        let r_cfg = run_command("ctest", root, build, Some("Rel"), "^(A)$", junit)
            .command
            .expand_args(&[]);

        assert_eq!(b_no_cfg, vec!["--build", "build", "--target", "t"]);
        assert_eq!(
            b_cfg,
            vec!["--build", "build", "--config", "Rel", "--target", "t"]
        );
        assert_eq!(i_no_cfg, vec!["--test-dir", "build", "--show-only=json-v1"]);
        assert_eq!(
            i_cfg,
            vec!["--test-dir", "build", "-C", "Rel", "--show-only=json-v1"]
        );
        assert!(!r_no_cfg.contains(&"-C".to_owned()));
        assert!(r_cfg.contains(&"-C".to_owned()));
    }

    #[test]
    fn verify_registrations_handles_duplicates_missing_escaped_names_and_relative_exe() {
        let proj = scratch_dir("reg-edge");
        fs::create_dir_all(proj.join("build")).unwrap();
        fs::write(proj.join("build/t_bin"), "").unwrap();
        let cfg = CppConfig {
            test: vec![CppTestMapping {
                target: "t".into(),
                executable: Some(PathBuf::from("build/t_bin")),
                names: vec!["A|B\\C".into(), "D".into()],
                ..CppTestMapping::default()
            }],
            ..CppConfig::default()
        };
        let registered = vec![
            RegisteredTest {
                name: "A|B\\C".into(),
                command: vec!["build/t_bin".into()],
            },
            RegisteredTest {
                name: "D".into(),
                command: vec!["build/t_bin".into()],
            },
        ];
        let dup_registered = vec![
            RegisteredTest {
                name: "D".into(),
                command: vec!["build/t_bin".into()],
            },
            RegisteredTest {
                name: "D".into(),
                command: vec!["build/t_bin".into()],
            },
        ];

        let empty_err = verify_registrations(&proj, &cfg, &[], &registered);
        let missing_err = verify_registrations(&proj, &cfg, &["Z".into()], &registered);
        let dup_err = verify_registrations(&proj, &cfg, &["D".into()], &dup_registered);
        let ok = verify_registrations(
            &proj,
            &cfg,
            &["A|B\\C".into(), "A|B\\C".into(), "D".into()],
            &registered,
        )
        .unwrap();
        let p1 = allocate_junit_path(&proj);
        let p2 = allocate_junit_path(&proj);
        let _ = fs::remove_dir_all(&proj);

        assert!(empty_err.is_err());
        assert!(missing_err.is_err());
        assert!(dup_err.is_err());
        assert_eq!(ok, vec!["A|B\\C", "D"]);
        assert_ne!(p1, p2);
        assert_eq!(p1.extension().and_then(|e| e.to_str()), Some("xml"));
    }

    #[test]
    fn verify_no_overselection_rejects_unintended_and_missing_matches() {
        let registered = vec![
            RegisteredTest {
                name: "Unit.A".into(),
                command: vec!["bin".into()],
            },
            RegisteredTest {
                name: "Unit.AB".into(),
                command: vec!["bin".into()],
            },
        ];

        let over =
            verify_no_overselection("^(Unit\\.A|Unit\\.AB)$", &["Unit.A".into()], &registered);
        let under = verify_no_overselection("^(Other)$", &["Unit.A".into()], &registered);

        assert!(over.unwrap_err().message().contains("overselect"));
        assert!(under.unwrap_err().message().contains("matched 0"));
    }
}
