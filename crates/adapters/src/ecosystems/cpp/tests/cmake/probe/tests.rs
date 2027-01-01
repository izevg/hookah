use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use super::super::RecordedDepTime;
use super::*;

pub(super) struct Dir(pub(super) PathBuf);

impl Dir {
    pub(super) fn new() -> std::io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "hookah-cpp-probe-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root)?;
        Ok(Self(dunce::canonicalize(root)?))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request<'a>(root: &'a Path, input: &'a Path) -> ObjectProbeRequest<'a> {
    ObjectProbeRequest {
        project_root: root,
        obj_path: Path::new("main.o"),
        obj_mtime: UNIX_EPOCH + Duration::from_secs(10),
        input,
        input_key: input,
        input_mtime: UNIX_EPOCH,
        historical_deps: None,
        test_name: "unit",
        is_direct_hit: false,
    }
}

#[test]
fn probe_preserves_source_and_include_flags_but_replaces_compile_outputs()
-> Result<(), Box<dyn std::error::Error>> {
    let spec = build_dep_probe_spec(
        Path::new("build"),
        "clang++ -Iinc -c main.cc -MF old.d -MT old -MMD -oobj.o -MJlog -DDEBUG",
        PROBE_TIMEOUT,
    )?;

    assert_eq!(spec.program, "clang++");
    assert_eq!(
        spec.expand_args(&[]),
        [
            "-Iinc", "main.cc", "-DDEBUG", "-M", "-MT", "probe", "-MF", "-"
        ]
    );
    Ok(())
}

#[test]
fn missing_output_operand_is_rejected() {
    assert!(
        build_dep_probe_spec(Path::new("."), "cc main.c -o", PROBE_TIMEOUT)
            .is_err_and(|err| err.contains("-o is missing"))
    );
}

#[test]
fn shell_tokens_and_unsafe_driver_flags_prevent_execution() {
    let rejected = ["&&", "$(cmd)", "x", "-fplugin=x.so"].map(|arg| {
        build_dep_probe_spec_from_argv(Path::new("."), &["cc".into(), arg.into()], PROBE_TIMEOUT)
            .is_err()
    });
    assert_eq!(rejected, [true, true, false, true]);
}

#[test]
fn make_rule_separator_skips_escapes_and_only_skips_valid_drive_prefixes() {
    assert_eq!(
        split_probe_colon(r"C:\src a:/b foo\:bar: dep"),
        Some((r"C:\src a:/b foo\:bar", " dep"))
    );
    assert_eq!(split_probe_colon("ab:/dep"), Some(("ab", "/dep")));
    assert_eq!(split_probe_colon("9:/dep"), Some(("9", "/dep")));
    assert_eq!(split_probe_colon("a:dep"), Some(("a", "dep")));
    assert_eq!(split_probe_colon("abc b:/src"), None);
    assert_eq!(split_probe_colon("a b: dep"), Some(("a b", " dep")));
    assert_eq!(split_probe_colon(":"), Some(("", "")));
}

#[test]
fn make_output_preserves_all_spellings_of_resolved_files() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = Dir::new()?;
    let file = dir.0.join("a b.h");
    fs::write(&file, "")?;
    let deps = parse_dep_probe_output(&dir.0, "\n # compiler\nprobe: a\\ b.h \\\n ./a\\ b.h\n")?;

    let key = canonical_key(&file);
    assert_eq!(deps.len(), 1);
    let entries = &deps[&key];
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].lexical_key, key);
    assert_eq!(entries[0].raw_path, file);
    assert_eq!(
        entries[1].raw_path.as_os_str(),
        dir.0.join("./a b.h").as_os_str()
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn foreign_drive_paths_do_not_resolve_to_local_probe_files()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = Dir::new()?;
    fs::create_dir(dir.0.join("C:"))?;
    fs::write(dir.0.join("C:/foreign.h"), "")?;

    let result = resolve_probe_dep_entry(&dir.0, "C:/foreign.h");

    assert!(result.is_err_and(|err| err.contains("cannot resolve compiler dependency")));
    Ok(())
}

#[test]
fn empty_or_unexpected_rules_cannot_prove_exclusion() -> Result<(), Box<dyn std::error::Error>> {
    let dir = Dir::new()?;
    assert!(parse_dep_probe_output(&dir.0, "probe:\n").is_err());
    assert!(parse_dep_probe_output(&dir.0, "other: .").is_err_and(|s| s.contains("target")));
    assert!(
        parse_dep_probe_output(&dir.0, "probe").is_err_and(|s| s.contains("valid dependency rule"))
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn cache_passes_project_environment_and_reuses_the_probed_dependency_map()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = Dir::new()?;
    let input = dir.0.join("header.h");
    fs::write(&input, "")?;
    fs::write(
        dir.0.join("compiler.sh"),
        "printf 'probe: %s\\n' \"$PROBE_FILE\"\n",
    )?;
    let key = canonical_key(&input);
    let mut cache = ObjectDepProbeCache::with_env(vec![("PROBE_FILE".into(), "header.h".into())]);
    let req = request(&dir.0, &key);
    let result = cache.verify_object_excludes_input(&req, || {
        Ok(ProbeCommand::Argv {
            cwd: dir.0.clone(),
            argv: vec!["/bin/sh".into(), "compiler.sh".into()],
        })
    });

    assert!(result.is_err_and(|err| err.message().contains("proved the older object depends")));
    assert_eq!(cache.probes_run, 1);
    let other = request(&dir.0, Path::new("other.h"));
    assert_eq!(
        cache.verify_object_excludes_input(&other, || panic!("cached object"))?,
        ProbeMatch::NoMatch
    );
    Ok(())
}

#[test]
fn direct_hits_bypass_the_suspect_count_limit() {
    let mut cache = ObjectDepProbeCache {
        probes_run: MAX_SUSPECT_PROBES,
        ..Default::default()
    };
    let req = ObjectProbeRequest {
        is_direct_hit: true,
        ..request(Path::new("."), Path::new("a.h"))
    };
    let result =
        cache.verify_object_excludes_input(&req, || Err(PortError::new("missing command")));
    assert!(result.is_err_and(|err| err.message().contains("missing command")));
}

#[test]
fn expired_deadline_is_distinct_from_nonzero_exit() {
    let cwd = Path::new(".");
    let spec = CommandSpec::new("unused", vec![], cwd, PROBE_TIMEOUT);
    assert!(
        execute_probe_command(cwd, &spec, Instant::now())
            .is_err_and(|err| err.contains("timed out"))
    );
}

#[cfg(unix)]
#[test]
fn failed_probe_cannot_use_partial_stdout() {
    let cwd = Path::new(".");
    let spec = CommandSpec::new(
        "/bin/sh",
        vec![
            Arg::Literal("-c".into()),
            Arg::Literal("echo 'probe: .'; exit 3".into()),
        ],
        cwd,
        PROBE_TIMEOUT,
    );
    assert!(
        execute_probe_command(cwd, &spec, Instant::now() + PROBE_TIMEOUT)
            .is_err_and(|err| err.contains("exited with Some(3)"))
    );
}

#[test]
fn historical_lexical_alias_is_checked_for_freshness() -> Result<(), Box<dyn std::error::Error>> {
    let dir = Dir::new()?;
    let input = dir.0.join("new.h");
    fs::write(&input, "")?;
    let key = canonical_key(&input);
    let historical = BTreeMap::from([(dir.0.join("old.h"), vec![])]);
    let deps = BTreeMap::from([(
        key.clone(),
        vec![ProbeDepEntry {
            lexical_key: dir.0.join("old.h"),
            raw_path: input.clone(),
        }],
    )]);
    let req = ObjectProbeRequest {
        historical_deps: Some(&historical),
        obj_mtime: SystemTime::now() + Duration::from_secs(60),
        ..request(&dir.0, &key)
    };

    assert_eq!(evaluate_probe_match(&req, &deps)?, ProbeMatch::FreshAlias);
    Ok(())
}

#[test]
fn only_strictly_newer_alias_times_require_repair() {
    let req = request(Path::new("."), Path::new("a.h"));
    let same = req.obj_mtime;
    let newer = same + Duration::from_secs(1);
    let classify = |definite_time, ancestor_ctime, symlink_time| {
        classify_alias_freshness(
            &req,
            RecordedDepTime {
                definite_time,
                ancestor_ctime: Some(ancestor_ctime),
                symlink_time,
            },
        )
        .ok()
    };

    assert_eq!(classify(same, same, None), Some(ProbeMatch::FreshAlias));
    assert_eq!(
        classify(same, newer, None),
        Some(ProbeMatch::AmbiguousAlias)
    );
    assert_eq!(
        classify(newer, newer, Some(same)),
        Some(ProbeMatch::RepairableLeaf)
    );
    assert_eq!(classify(newer, newer, Some(newer)), None);
    assert_eq!(classify(newer, same, None), None);
}
