//! Header-to-TU resolution for semantic checks (`clang-tidy`, `clang -fsyntax-only`).
//!
//! Headers are never compiled standalone. Semantic tools certify header entry via bounded,
//! effective-environment Clang `-E -H -dI -MD -MF <depfile> -Wgnu-line-marker
//! -Wno-error=gnu-line-marker` probes using each row's sanitized flags, optional effective
//! `.clang-tidy` extra arguments, and original validated input spelling, preferring explicit
//! `[[cpp.test]]` mappings (including `test_sources` for header-only libraries) before a unique
//! same-stem TU.
//!
//! Evidence model and limitations:
//! - Executed include events are extracted from top-level lexical state of `-E -dI` stdout
//!   (ignoring string literals, raw string literals, character literals, and comments), matching
//!   full normalized directive target paths against C-unescaped (`\OOO`, `\xHH`, etc.) linemarker
//!   paths while tracking the active file stack and directive-resolution consistency.
//! - Every credited header must also be present in the validated `probe:` `-MD -MF` depfile (and,
//!   for non-`<built-in>` / non-`-include` includes, in Clang's `-H` trace on stderr). Note that
//!   `-MD -MF` can include lookup-only `__has_include` paths, so depfile presence alone never
//!   certifies entry without a matching executed `-dI` enter sequence.
//! - Source-supplied GNU line markers (`# <line> "<file>" <flags>`) trigger `-Wgnu-line-marker`
//!   (unless suppressed in source via `#pragma clang diagnostic ignored` or `-w`) and mark the
//!   probe inconclusive. Any `-H` trace entry not reconciled with a verified `-dI` + `-MD` entry
//!   is marked inconclusive for that header key regardless of depfile presence.
//! - Whenever a probe exits non-zero, times out, hits incomplete pipe capture, cannot resolve a
//!   header with filesystem semantics, or encounters conflicting database entries, it never
//!   certifies passing coverage, uniqueness, or complete baseline coverage.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::config::cpp::CppConfig;
use crate::ecosystems::output::normalize;

use super::database::{
    CandidateEntry, CompilationDatabase, CompileEntry, LookupResult, canonical_key,
};

mod filter;
mod probe;
mod trace;

pub(crate) use filter::{build_header_filter, escape_regex};
use probe::{CompilerDepProbe, probe_compiler_deps};
pub(crate) use probe::{
    HeaderProbeCache, HeaderProbeContext, ProbeBudget, RequestProbeBudget, RequestProbeCache,
    TidyProbeConfig,
};

const HEADER_EXTS: &[&str] = &["h", "hh", "hpp", "hxx", "ipp", "tpp", "inl"];
const SOURCE_EXTS: &[&str] = &["c", "cc", "cpp", "cxx"];

/// Escape the resolved header path for a clang-tidy header filter.
pub(crate) fn escape_header_filter(abs_header: &Path) -> String {
    let resolved = dunce::canonicalize(abs_header).unwrap_or_else(|_| normalize(abs_header));
    escape_regex(&resolved.to_string_lossy())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum IncludeStatus {
    Included(Vec<String>),
    DiagnosticOnly(Vec<String>),
    Excluded,
    Inconclusive,
}

enum HeaderCandidate<'a> {
    Unique {
        entry: &'a CompileEntry,
        spellings: &'a [PathBuf],
    },
    Ambiguous,
}

/// Resolved translation unit for a project-relative edit target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedTarget {
    /// Absolute path of the compiled translation unit present in `compile_commands.json`.
    pub(crate) tu_path: PathBuf,
    /// Optional regex matching both canonical absolute and relative header spellings for
    /// `clang-tidy --header-filter=...`.
    pub(crate) header_filter: Option<String>,
    /// True when header entry was observed only from a non-zero include-trace probe.
    /// Semantic tools may run to surface genuine compiler errors (such as `#error`), but an
    /// error-free run MUST report incomplete coverage instead of certifying a pass.
    pub(crate) uncertified_probe: bool,
}

/// Outcome of resolving a project-relative target to a compiled TU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TargetResolution {
    Resolved(ResolvedTarget),
    /// Deterministically uncovered (not in database, zero verified including TUs, or ambiguous
    /// across multiple verified including TUs).
    Uncovered(String),
    /// Coverage could not be determined (probe timeout, non-zero exit, conflicting database rows,
    /// unreplayable flags, or invalid `.clang-tidy` configuration).
    Inconclusive(String),
}

/// Returns `true` when `path` has a C/C++ header or include-fragment extension.
pub(crate) fn is_header(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| HEADER_EXTS.contains(&ext))
}

/// Returns `true` when `path` has a compiled C/C++ translation unit extension.
pub(crate) fn is_compiled_source(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| SOURCE_EXTS.contains(&ext))
}

/// Resolves a project-relative `target_rel` to a compiled TU in `db`, returning a human-readable
/// skip reason when the target cannot be checked safely.
pub(crate) fn resolve_target(
    root: &Path,
    target_rel: &str,
    cfg: &CppConfig,
    db: &CompilationDatabase,
    probe: &HeaderProbeContext<'_>,
) -> TargetResolution {
    let abs_target = normalize(&root.join(target_rel));
    if !is_header(&abs_target) {
        return match db.lookup(&abs_target) {
            LookupResult::Unique(entry) => TargetResolution::Resolved(ResolvedTarget {
                tu_path: entry.file.clone(),
                header_filter: None,
                uncertified_probe: false,
            }),
            LookupResult::Ambiguous => TargetResolution::Uncovered(format!(
                "{target_rel} has conflicting entries in compile_commands.json"
            )),
            LookupResult::NotFound => {
                TargetResolution::Uncovered(format!("{target_rel} is not in compile_commands.json"))
            }
        };
    }

    match resolve_header_tu(root, target_rel, &abs_target, cfg, db, probe) {
        HeaderResolution::Resolved(entry, raw_spellings, uncertified_probe) => {
            TargetResolution::Resolved(ResolvedTarget {
                tu_path: entry.file.clone(),
                header_filter: Some(build_header_filter(&abs_target, entry, &raw_spellings)),
                uncertified_probe,
            })
        }
        HeaderResolution::Uncovered(reason) => TargetResolution::Uncovered(reason),
        HeaderResolution::Inconclusive(reason) => TargetResolution::Inconclusive(reason),
    }
}

enum HeaderResolution<'a> {
    Resolved(&'a CompileEntry, Vec<String>, bool),
    Uncovered(String),
    Inconclusive(String),
}

fn resolve_header_tu<'a>(
    root: &Path,
    target_rel: &str,
    abs_header: &Path,
    cfg: &CppConfig,
    db: &'a CompilationDatabase,
    probe: &HeaderProbeContext<'_>,
) -> HeaderResolution<'a> {
    let header_key = canonical_key(abs_header);
    let (prod_candidates, test_candidates) = mapping_candidates(root, target_rel, cfg, db);
    if !prod_candidates.is_empty() || !test_candidates.is_empty() {
        let (verified_prod, inc_prod) =
            partition_including(prod_candidates, abs_header, &header_key, true, probe);
        if inc_prod {
            return HeaderResolution::Inconclusive(format!(
                "could not verify all mapped candidate translation units for {target_rel}"
            ));
        }
        if !verified_prod.is_empty() {
            return pick_unique_candidate(verified_prod, abs_header, target_rel);
        }
        let (verified_test, inc_test) =
            partition_including(test_candidates, abs_header, &header_key, true, probe);
        if inc_test {
            return HeaderResolution::Inconclusive(format!(
                "could not verify all mapped test translation units for {target_rel}"
            ));
        }
        if !verified_test.is_empty() {
            return pick_unique_candidate(verified_test, abs_header, target_rel);
        }
        return HeaderResolution::Uncovered(format!(
            "no mapped translation unit is verified to include {target_rel}"
        ));
    }

    let same_stem = same_stem_candidates(root, abs_header, db);
    let (verified, has_inconclusive) =
        partition_including(same_stem, abs_header, &header_key, false, probe);
    if has_inconclusive {
        return HeaderResolution::Inconclusive(format!(
            "could not verify all candidate translation units for {target_rel}"
        ));
    }
    if verified.is_empty() {
        return HeaderResolution::Uncovered(format!(
            "no compiled translation unit is verified to include {target_rel}"
        ));
    }
    pick_unique_candidate(verified, abs_header, target_rel)
}

fn mapping_candidates<'a>(
    root: &Path,
    target_rel: &str,
    cfg: &CppConfig,
    db: &'a CompilationDatabase,
) -> (Vec<HeaderCandidate<'a>>, Vec<HeaderCandidate<'a>>) {
    let wanted = normalized_rel(Path::new(target_rel));
    let mut prod = Vec::new();
    let mut tests = Vec::new();
    let mut seen_prod = BTreeSet::new();
    let mut seen_tests = BTreeSet::new();
    for mapping in &cfg.test {
        let mentions_header = mapping
            .sources
            .iter()
            .chain(&mapping.test_sources)
            .any(|src| normalized_rel(src) == wanted);
        if !mentions_header {
            continue;
        }
        collect_compiled_entries(root, &mapping.sources, db, &mut seen_prod, &mut prod);
        collect_compiled_entries(root, &mapping.test_sources, db, &mut seen_tests, &mut tests);
    }
    (prod, tests)
}

fn collect_compiled_entries<'a>(
    root: &Path,
    paths: &[PathBuf],
    db: &'a CompilationDatabase,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<HeaderCandidate<'a>>,
) {
    for src in paths {
        if !is_compiled_source(src) {
            continue;
        }
        let candidate = normalize(&root.join(src));
        let key = canonical_key(&candidate);
        match db.lookup_with_spellings(&candidate) {
            Some(CandidateEntry::Unique { entry, spellings })
                if seen.insert(canonical_key(&entry.file)) =>
            {
                out.push(HeaderCandidate::Unique { entry, spellings });
            }
            Some(CandidateEntry::Ambiguous(_)) if seen.insert(key) => {
                out.push(HeaderCandidate::Ambiguous);
            }
            _ => {}
        }
    }
}

fn spellings_match_stem(paths: &[PathBuf], root_key: &Path, stem: &std::ffi::OsStr) -> bool {
    paths.iter().any(|path| {
        is_compiled_source(path)
            && canonical_key(path).starts_with(root_key)
            && path.file_stem() == Some(stem)
    })
}

fn same_stem_candidates<'a>(
    root: &Path,
    abs_header: &Path,
    db: &'a CompilationDatabase,
) -> Vec<HeaderCandidate<'a>> {
    let Some(stem) = abs_header.file_stem() else {
        return Vec::new();
    };
    let root_key = canonical_key(root);
    let mut candidates: Vec<HeaderCandidate<'a>> = db
        .candidate_entries()
        .into_iter()
        .filter_map(|record| match record {
            CandidateEntry::Unique { entry, spellings }
                if spellings_match_stem(spellings, &root_key, stem) =>
            {
                Some(HeaderCandidate::Unique { entry, spellings })
            }
            CandidateEntry::Ambiguous(paths) if spellings_match_stem(paths, &root_key, stem) => {
                Some(HeaderCandidate::Ambiguous)
            }
            _ => None,
        })
        .collect();
    if db.has_unresolvable_stem(stem) {
        candidates.push(HeaderCandidate::Ambiguous);
    }
    candidates
}

struct IncludedCandidate<'a> {
    entry: &'a CompileEntry,
    spellings: &'a [PathBuf],
    raw_spellings: Vec<String>,
    diagnostic_only: bool,
}

fn partition_including<'a>(
    candidates: Vec<HeaderCandidate<'a>>,
    abs_header: &Path,
    header_key: &Path,
    allow_same_stem_tiebreak: bool,
    probe: &HeaderProbeContext<'_>,
) -> (Vec<IncludedCandidate<'a>>, bool) {
    let mut included = Vec::new();
    for candidate in candidates {
        let (entry, spellings) = match candidate {
            HeaderCandidate::Unique { entry, spellings } => (entry, spellings),
            HeaderCandidate::Ambiguous => return (included, true),
        };
        match entry_includes_header(entry, spellings, header_key, probe) {
            IncludeStatus::Included(raw_spellings) => {
                included.push(IncludedCandidate {
                    entry,
                    spellings,
                    raw_spellings,
                    diagnostic_only: false,
                });
                if is_already_ambiguous(&included, abs_header, allow_same_stem_tiebreak) {
                    return (included, false);
                }
            }
            IncludeStatus::DiagnosticOnly(raw_spellings) => {
                included.push(IncludedCandidate {
                    entry,
                    spellings,
                    raw_spellings,
                    diagnostic_only: true,
                });
                if is_already_ambiguous(&included, abs_header, allow_same_stem_tiebreak) {
                    return (included, false);
                }
            }
            IncludeStatus::Excluded => {}
            IncludeStatus::Inconclusive => return (included, true),
        }
    }
    (included, false)
}

fn is_already_ambiguous(
    included: &[IncludedCandidate<'_>],
    abs_header: &Path,
    allow_same_stem_tiebreak: bool,
) -> bool {
    if included.len() < 2 {
        return false;
    }
    if included.iter().any(|cand| cand.diagnostic_only) {
        return true;
    }
    if !allow_same_stem_tiebreak {
        return true;
    }
    let Some(stem) = abs_header.file_stem() else {
        return true;
    };
    let same_stem_count = included
        .iter()
        .filter(|cand| cand.spellings.iter().any(|p| p.file_stem() == Some(stem)))
        .count();
    same_stem_count >= 2
}

fn pick_unique_candidate<'a>(
    mut candidates: Vec<IncludedCandidate<'a>>,
    abs_header: &Path,
    target_rel: &str,
) -> HeaderResolution<'a> {
    if candidates.len() == 1 {
        let only = candidates.swap_remove(0);
        return HeaderResolution::Resolved(only.entry, only.raw_spellings, only.diagnostic_only);
    }
    if candidates.iter().any(|cand| cand.diagnostic_only) {
        return HeaderResolution::Inconclusive(format!(
            "header discovery probe exited non-zero across candidate translation units for {target_rel}"
        ));
    }
    if let Some(stem) = abs_header.file_stem() {
        let mut same_stem: Vec<_> = candidates
            .into_iter()
            .filter(|cand| cand.spellings.iter().any(|p| p.file_stem() == Some(stem)))
            .collect();
        if same_stem.len() == 1 {
            let only = same_stem.swap_remove(0);
            return HeaderResolution::Resolved(only.entry, only.raw_spellings, false);
        }
    }
    HeaderResolution::Uncovered(format!(
        "{target_rel} is included by multiple translation units; ambiguous context"
    ))
}

fn entry_includes_header(
    entry: &CompileEntry,
    spellings: &[PathBuf],
    header_key: &Path,
    probe: &HeaderProbeContext<'_>,
) -> IncludeStatus {
    match probe_compiler_deps(entry, spellings, probe) {
        CompilerDepProbe::Complete { deps, inconclusive } => {
            if inconclusive.contains(header_key) {
                IncludeStatus::Inconclusive
            } else if let Some(raw_spellings) = deps.get(header_key) {
                IncludeStatus::Included(raw_spellings.clone())
            } else {
                IncludeStatus::Excluded
            }
        }
        CompilerDepProbe::Partial(deps) => match deps.get(header_key) {
            Some(raw_spellings) => IncludeStatus::DiagnosticOnly(raw_spellings.clone()),
            None => IncludeStatus::Inconclusive,
        },
        CompilerDepProbe::Inconclusive => IncludeStatus::Inconclusive,
    }
}

fn normalized_rel(path: &Path) -> String {
    normalize(path).to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hookah_application::error::PortError;
    use hookah_application::ports::ProcessOutput;

    use crate::config::cpp::CppTestMapping;
    use crate::ecosystems::cpp::compilation::database::DatabaseLocation;

    use super::filter::{format_relative_path_pattern, push_exact_path_pattern};
    use super::probe::effective_env_for_entry;
    use super::probe::run::*;
    use super::trace::{DiParseResult, DiSourceEvent};
    use super::*;
    use crate::config::env::Host;
    use crate::ecosystems::cpp::compilation::database::join_entry_path;
    use hookah_application::ports::CheckRunner;
    use hookah_domain::toolchain::CommandSpec;
    use std::collections::BTreeMap;
    use std::fs;
    use std::time::Duration;

    struct Dir(PathBuf);

    impl Dir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-cpp-hdr-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(dunce::canonicalize(path).unwrap())
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn fake_clangxx(&self) -> PathBuf {
            let exe = if cfg!(windows) {
                "clang++.exe"
            } else {
                "clang++"
            };
            let path = self.write(&format!("bin/{exe}"), "");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }

        fn db(&self, entries: serde_json::Value) -> CompilationDatabase {
            let loc = DatabaseLocation {
                db_path: self.0.join("build/compile_commands.json"),
                build_dir: self.0.join("build"),
            };
            CompilationDatabase::parse(&entries.to_string(), loc).unwrap()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn empty_host() -> Host {
        Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        }
    }

    type StubDepOutputs = BTreeMap<PathBuf, (ProcessOutput, String)>;

    struct StubDepRunner {
        outputs: StubDepOutputs,
        calls: AtomicUsize,
    }

    impl StubDepRunner {
        fn new(outputs: StubDepOutputs) -> Self {
            Self {
                outputs,
                calls: AtomicUsize::new(0),
            }
        }
    }

    fn stub_dep_empty(tu: &Path) -> (PathBuf, (ProcessOutput, String)) {
        (
            canonical_key(tu),
            (
                ProcessOutput {
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                    output_incomplete: false,
                },
                format!("probe: {}\n", tu.to_string_lossy().replace('\\', "/")),
            ),
        )
    }

    fn stub_dep_with_header(tu: &Path, dep: &Path) -> (PathBuf, (ProcessOutput, String)) {
        let tu_str = tu.to_string_lossy().replace('\\', "/");
        let dep_str = dep.to_string_lossy().replace('\\', "/");
        let di_stdout = format!(
            "#include \"{dep_str}\" /* clang -E -dI */\n# 1 \"{tu_str}\"\n# 1 \"{dep_str}\" 1\n# 2 \"{tu_str}\" 2\n"
        );
        (
            canonical_key(tu),
            (
                ProcessOutput {
                    exit_code: Some(0),
                    stdout: di_stdout,
                    stderr: format!(". {dep_str}\n"),
                    timed_out: false,
                    output_incomplete: false,
                },
                format!("probe: {tu_str} {dep_str}\n"),
            ),
        )
    }

    fn stub_dep_timeout(tu: &Path) -> (PathBuf, (ProcessOutput, String)) {
        (
            canonical_key(tu),
            (
                ProcessOutput {
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: true,
                    output_incomplete: false,
                },
                format!("probe: {}\n", tu.display()),
            ),
        )
    }

    impl CheckRunner for StubDepRunner {
        fn run(&self, spec: &CommandSpec, targets: &[String]) -> Result<ProcessOutput, PortError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let args = spec.expand_args(targets);
            let input = args.last().cloned().unwrap_or_default();
            let key = canonical_key(&join_entry_path(&spec.cwd, &input));
            let mf_path = args
                .iter()
                .position(|a| a == "-MF")
                .and_then(|idx| args.get(idx + 1));
            Ok(self
                .outputs
                .get(&key)
                .map(|(out, dep_payload)| {
                    let _ = mf_path.map(|path| fs::write(path, dep_payload));
                    out.clone()
                })
                .unwrap_or_else(|| ProcessOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "unmatched stub TU".into(),
                    timed_out: false,
                    output_incomplete: false,
                }))
        }
    }

    fn resolve_with_stub(
        dir: &Dir,
        target_rel: &str,
        cfg: &CppConfig,
        db: &CompilationDatabase,
        runner: &dyn CheckRunner,
    ) -> TargetResolution {
        dir.fake_clangxx();
        let host = empty_host();
        let path_dirs = [dir.0.join("bin")];
        let probe =
            HeaderProbeContext::new(&dir.0, &host, &path_dirs, &[], Duration::from_secs(5), None)
                .with_runner(runner);
        resolve_target(&dir.0, target_rel, cfg, db, &probe)
    }

    #[test]
    fn resolve_target_returns_direct_tu_for_compiled_source() {
        let dir = Dir::new("direct");
        let foo = dir.write("src/foo.cpp", "int foo() { return 0; }\n");
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": foo.to_string_lossy(),
            "arguments": ["clang++", foo.to_string_lossy()]
        }]));
        let runner = StubDepRunner::new(BTreeMap::new());

        let resolved = resolve_with_stub(&dir, "src/foo.cpp", &CppConfig::default(), &db, &runner);

        assert_eq!(
            resolved,
            TargetResolution::Resolved(ResolvedTarget {
                tu_path: foo,
                header_filter: None,
                uncertified_probe: false,
            })
        );
        assert_eq!(runner.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn resolve_target_skips_unrelated_first_source_and_picks_verified_including_source() {
        let dir = Dir::new("unrelated-first");
        let hdr = dir.write("include/a.hpp", "int a();\n");
        let x = dir.write("src/x.cpp", "int x() { return 0; }\n");
        let a = dir.write("src/a.cpp", "#include \"a.hpp\"\nint a() { return 1; }\n");
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([
            {"directory": dir.0.join("build").to_string_lossy(), "file": x.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), x.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), a.to_string_lossy()]}
        ]));
        let cfg = CppConfig {
            test: vec![CppTestMapping {
                sources: vec![
                    PathBuf::from("include/a.hpp"),
                    PathBuf::from("src/x.cpp"),
                    PathBuf::from("src/a.cpp"),
                ],
                test_sources: vec![],
                target: "a_test".into(),
                executable: None,
                names: vec!["A.Works".into()],
            }],
            ..CppConfig::default()
        };
        let runner = StubDepRunner::new(BTreeMap::from([
            stub_dep_empty(&x),
            stub_dep_with_header(&a, &hdr),
        ]));

        let TargetResolution::Resolved(resolved) =
            resolve_with_stub(&dir, "include/a.hpp", &cfg, &db, &runner)
        else {
            panic!("expected verified TU");
        };

        assert_eq!(resolved.tu_path, a);
        let filter = resolved.header_filter.as_deref().unwrap();
        #[cfg(windows)]
        const SEP: &str = r"[/\\]";
        #[cfg(not(windows))]
        const SEP: &str = "/";
        let expected_rel = format!(r"\.\.{SEP}include{SEP}a\.hpp");
        assert!(filter.contains(r"a\.hpp"));
        assert!(filter.contains(&expected_rel));
    }

    #[test]
    fn resolve_target_rejects_unrelated_same_stem_source() {
        let dir = Dir::new("unrelated-stem");
        dir.write("include/math.hpp", "int add(int a, int b);\n");
        let math = dir.write("src/math.cpp", "int unrelated() { return 0; }\n");
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": math.to_string_lossy(),
            "arguments": ["clang++", "-I", inc.to_string_lossy(), math.to_string_lossy()]
        }]));
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_empty(&math)]));

        let resolved = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &db,
            &runner,
        );

        assert!(matches!(resolved, TargetResolution::Uncovered(_)));
    }

    #[test]
    fn resolve_target_never_trusts_external_depfile_or_preprocessor_when_probe_cannot_run() {
        let dir = Dir::new("no-untrusted-fallback");
        let hdr = dir.write("include/a.hpp", "#error BROKEN\n");
        let tu = dir.write(
            "src/a.cpp",
            "#if !__has_include(<gate.hpp>)\n#include \"a.hpp\"\n#endif\nint ok() { return 0; }\n",
        );
        let dep = dir.write(
            "build/a.d",
            &format!("a.o: {} {}\n", tu.display(), hdr.display()),
        );
        let inc = dir.0.join("include");
        // Unsupported flag (-fno-sanitize=all) blocks sanitized -M replay -> MUST return Uncovered.
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": tu.to_string_lossy(),
            "arguments": [
                "clang++",
                "-fno-sanitize=all",
                "-I", inc.to_string_lossy(),
                "-MMD", "-MF", dep.to_string_lossy(),
                tu.to_string_lossy()
            ]
        }]));
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_with_header(&tu, &hdr)]));

        let resolved =
            resolve_with_stub(&dir, "include/a.hpp", &CppConfig::default(), &db, &runner);

        assert!(matches!(resolved, TargetResolution::Inconclusive(_)));
        assert_eq!(runner.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn resolve_target_resolves_header_only_library_via_test_sources() {
        let dir = Dir::new("header-only");
        let hdr = dir.write(
            "include/algo.hpp",
            "inline int twice(int x) { return x * 2; }\n",
        );
        let test = dir.write(
            "tests/algo_test.cpp",
            "#include \"algo.hpp\"\nint main() { return twice(2) - 4; }\n",
        );
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": test.to_string_lossy(),
            "arguments": ["clang++", "-I", inc.to_string_lossy(), test.to_string_lossy()]
        }]));
        let cfg = CppConfig {
            test: vec![CppTestMapping {
                sources: vec![PathBuf::from("include/algo.hpp")],
                test_sources: vec![PathBuf::from("tests/algo_test.cpp")],
                target: "algo_test".into(),
                executable: None,
                names: vec!["Algo.Twice".into()],
            }],
            ..CppConfig::default()
        };
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_with_header(&test, &hdr)]));

        let TargetResolution::Resolved(resolved) =
            resolve_with_stub(&dir, "include/algo.hpp", &cfg, &db, &runner)
        else {
            panic!("expected header-only test TU");
        };

        assert_eq!(resolved.tu_path, test);
    }

    #[test]
    fn resolve_target_maps_header_via_verified_unique_same_stem_tu() {
        let dir = Dir::new("same-stem");
        let hdr = dir.write("include/math.hpp", "int add(int a, int b);\n");
        let math = dir.write(
            "src/math.cpp",
            "#include \"math.hpp\"\nint add(int a, int b) { return a + b; }\n",
        );
        let inc = dir.0.join("include");
        let db = dir.db(serde_json::json!([{
            "directory": dir.0.join("build").to_string_lossy(),
            "file": math.to_string_lossy(),
            "arguments": ["clang++", "-I", inc.to_string_lossy(), math.to_string_lossy()]
        }]));
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_with_header(&math, &hdr)]));

        let TargetResolution::Resolved(resolved) = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &db,
            &runner,
        ) else {
            panic!("expected verified same-stem TU");
        };

        assert_eq!(resolved.tu_path, math);
        assert!(resolved.header_filter.is_some());
    }

    fn setup_three_same_stem_candidates(
        label: &str,
    ) -> (Dir, PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        let dir = Dir::new(label);
        let hdr = dir.write("include/math.hpp", "int add(int a, int b);\n");
        let a = dir.write("src/a/math.cpp", "#include \"math.hpp\"\nint x = 1;\n");
        let b = dir.write("src/b/math.cpp", "#include \"math.hpp\"\nint y = 2;\n");
        let c = dir.write("src/c/math.cpp", "#include \"math.hpp\"\nint z = 3;\n");
        let inc = dir.0.join("include");
        (dir, hdr, a, b, c, inc)
    }

    #[test]
    fn resolve_target_short_circuits_on_conflicting_database_rows() {
        let (dir, hdr, a, b, _, inc) = setup_three_same_stem_candidates("conflict-shortcircuit");
        let conflict_db = dir.db(serde_json::json!([
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-DBAD=1", "-I", inc.to_string_lossy(), a.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-DBAD=0", "-I", inc.to_string_lossy(), a.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": b.to_string_lossy(), "arguments": ["clang++", "-DBAD=0", "-I", inc.to_string_lossy(), b.to_string_lossy()]}
        ]));
        let conflict_runner = StubDepRunner::new(BTreeMap::from([stub_dep_with_header(&b, &hdr)]));

        let conflict_res = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &conflict_db,
            &conflict_runner,
        );

        assert!(matches!(conflict_res, TargetResolution::Inconclusive(_)));
        assert_eq!(conflict_runner.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn resolve_target_short_circuits_on_timed_out_candidate() {
        let (dir, _, a, b, c, inc) = setup_three_same_stem_candidates("timeout-shortcircuit");
        let triple_db = dir.db(serde_json::json!([
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), a.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": b.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), b.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": c.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), c.to_string_lossy()]}
        ]));
        let timeout_runner = StubDepRunner::new(BTreeMap::from([stub_dep_timeout(&a)]));

        let timeout_res = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &triple_db,
            &timeout_runner,
        );

        assert!(matches!(timeout_res, TargetResolution::Inconclusive(_)));
        assert_eq!(timeout_runner.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn resolve_target_reports_ambiguity_and_short_circuits_after_two_matches() {
        let (dir, hdr, a, b, c, inc) = setup_three_same_stem_candidates("ambig-shortcircuit");
        let triple_db = dir.db(serde_json::json!([
            {"directory": dir.0.join("build").to_string_lossy(), "file": a.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), a.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": b.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), b.to_string_lossy()]},
            {"directory": dir.0.join("build").to_string_lossy(), "file": c.to_string_lossy(), "arguments": ["clang++", "-I", inc.to_string_lossy(), c.to_string_lossy()]}
        ]));
        let ambig_runner = StubDepRunner::new(BTreeMap::from([
            stub_dep_with_header(&a, &hdr),
            stub_dep_with_header(&b, &hdr),
            stub_dep_with_header(&c, &hdr),
        ]));

        let ambig_res = resolve_with_stub(
            &dir,
            "include/math.hpp",
            &CppConfig::default(),
            &triple_db,
            &ambig_runner,
        );

        assert!(matches!(ambig_res, TargetResolution::Uncovered(msg) if msg.contains("multiple")));
        assert_eq!(ambig_runner.calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn escape_regex_escapes_all_metacharacters() {
        let escaped = escape_regex(r"C:\proj\inc(1)\foo+bar.hpp");

        assert_eq!(escaped, r"C:\\proj\\inc\(1\)\\foo\+bar\.hpp");
    }

    #[test]
    fn format_relative_path_pattern_generates_windows_and_unix_separators() {
        let rel = Path::new("../include/a.hpp");

        let win = format_relative_path_pattern(rel, true).unwrap();
        let unix = format_relative_path_pattern(rel, false).unwrap();

        assert_eq!(win, r"^(\.[/\\])?\.\.[/\\]include[/\\]a\.hpp$");
        assert_eq!(unix, r"^(\./)?\.\./include/a\.hpp$");
    }

    #[test]
    fn build_header_filter_includes_relative_and_unnormalized_raw_spellings() {
        let dir = Dir::new("unnorm-abs");
        let hdr = dir.write("include/a.hpp", "inline int* a = 0;\n");
        let tu = dir.write("src/a.cpp", "#include \"../mid/m.hpp\"\n");
        let entry = CompileEntry {
            directory: dir.0.clone(),
            file: tu,
            arguments: vec!["clang++".into(), "-c".into(), "src/a.cpp".into()],
            directory_was_relative: false,
        };

        let filter = build_header_filter(
            &hdr,
            &entry,
            &[
                "src/../mid/../include/a.hpp".into(),
                "src/../include/./a.hpp".into(),
                "src/../include/alias.hpp".into(),
            ],
        );

        #[cfg(windows)]
        const SEP: &str = r"[/\\]";
        #[cfg(not(windows))]
        const SEP: &str = "/";
        assert!(filter.contains(&format!(r"^(\.{SEP})?include{SEP}a\.hpp$")));
        assert!(filter.contains(&format!(
            r"src{SEP}\.\.{SEP}mid{SEP}\.\.{SEP}include{SEP}a\.hpp"
        )));
        assert!(filter.contains(&format!(r"src{SEP}\.\.{SEP}include{SEP}\.{SEP}a\.hpp")));
        assert!(filter.contains(&format!(r"src{SEP}\.\.{SEP}include{SEP}alias\.hpp")));
    }

    #[test]
    fn depfile_separator_skips_escaped_colons_and_drive_prefixes() {
        for (lhs, rhs) in [
            (r"obj\:name", " item.h"),
            (r"C:\out\obj", " a.h"),
            ("foo  D:/out", " b.h"),
            ("target", "/src/a.h"),
            ("dir d", "relative"),
            ("x 7", "/src/a.h"),
            ("", " empty"),
        ] {
            let line = format!("{lhs}:{rhs}");
            assert_eq!(split_depfile_colon(&line), Some((lhs, rhs)), "{line}");
        }
        for invalid in ["", "missing", r"escaped\:", r"tail\", "C:/file"] {
            assert_eq!(split_depfile_colon(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn depfile_ignores_blank_lines_and_comments_but_requires_a_probe_rule() {
        let dir = Dir::new("depfile");
        let header = dir.write("a.hpp", "");
        let text = "  # generated\r\n\nprobe: \\\r\n a.hpp\n";
        assert_eq!(
            parse_make_depfile_keys(&dir.0, text),
            Some(BTreeSet::from([canonical_key(&header)]))
        );
        assert_eq!(parse_make_depfile_keys(&dir.0, "\n# ignored\n"), None);
        assert_eq!(parse_make_depfile_keys(&dir.0, "other: a.hpp"), None);
    }

    #[test]
    fn trace_requires_dots_a_space_and_a_nonempty_path() {
        let stderr = " unrelated text\n. \n..missing-space.h\n. a.h\n";
        let entries = parse_include_trace_entries(stderr);
        assert_eq!(entries, [(1, "a.h".into())]);
    }

    #[test]
    fn trace_ignores_sdk_metadata_without_losing_header_depth() {
        let stderr = ". /SDK/SDKSettings.json\n.. inc/a.h\n. SDKSettings.json.h\n";
        assert_eq!(
            parse_include_trace_entries(stderr),
            [(2, "inc/a.h".into()), (1, "SDKSettings.json.h".into())]
        );
    }

    #[test]
    fn header_filter_anchors_nonempty_spellings_and_escapes_metacharacters() {
        let mut patterns = BTreeSet::new();
        push_exact_path_pattern(&mut patterns, Path::new(""));
        push_exact_path_pattern(&mut patterns, Path::new("v1+(api).h"));
        assert_eq!(patterns, BTreeSet::from([r"^v1\+\(api\)\.h$".into()]));
        assert_eq!(
            escape_header_filter(Path::new("v1+(api).h")),
            r"v1\+\(api\)\.h"
        );
    }

    fn source_entry(dir: &Dir, name: &str) -> CompileEntry {
        CompileEntry {
            directory: dir.0.clone(),
            file: dir.write(name, ""),
            arguments: vec!["clang++".into(), name.to_owned()],
            directory_was_relative: false,
        }
    }

    #[test]
    fn local_probe_cache_reuses_success_without_a_request_cache() {
        let dir = Dir::new("local-cache");
        dir.fake_clangxx();
        let entry = source_entry(&dir, "input.cpp");
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_empty(&entry.file)]));
        let host = empty_host();
        let path = [dir.0.join("bin")];
        let probe =
            HeaderProbeContext::new(&dir.0, &host, &path, &[], Duration::from_secs(5), None)
                .with_runner(&runner);

        let first = probe_compiler_deps(&entry, &[], &probe);
        let second = probe_compiler_deps(&entry, &[], &probe);

        assert!(matches!(first, CompilerDepProbe::Complete { .. }));
        assert!(matches!(second, CompilerDepProbe::Complete { .. }));
        assert_eq!(runner.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn shared_probe_cache_rechecks_changed_dependencies_and_source_files() {
        let dir = Dir::new("shared-cache");
        dir.fake_clangxx();
        let entry = source_entry(&dir, "a.cpp");
        let header = dir.write("a.h", "");
        let key = canonical_key(&header);
        let (tu, (output, _)) = stub_dep_with_header(&entry.file, &header);
        let runner =
            StubDepRunner::new(BTreeMap::from([(tu, (output, "probe: a.cpp a.h".into()))]));
        let host = empty_host();
        let cache = HeaderProbeCache::default();
        let path = [dir.0.join("bin")];
        let run = || {
            let probe = HeaderProbeContext::new(
                &dir.0,
                &host,
                &path,
                &[],
                Duration::from_secs(5),
                Some(&cache),
            )
            .with_runner(&runner);
            let status = entry_includes_header(&entry, &[], &key, &probe);
            assert_eq!(
                status,
                IncludeStatus::Included(vec![header.to_string_lossy().replace('\\', "/")])
            );
            runner.calls.load(Ordering::Relaxed)
        };

        assert_eq!(run(), 1);
        assert_eq!(run(), 1);
        dir.write("a.h", "int x;");
        assert_eq!(run(), 2);
        assert_eq!(run(), 2);
        dir.write("a.cpp", "#include \"a.h\"");
        assert_eq!(run(), 3);
    }

    #[test]
    fn timed_out_probes_are_reused_only_until_the_request_is_cleared() {
        let dir = Dir::new("request-cache");
        dir.fake_clangxx();
        let entry = source_entry(&dir, "a.cpp");
        let runner = StubDepRunner::new(BTreeMap::from([stub_dep_timeout(&entry.file)]));
        let host = empty_host();
        let shared = HeaderProbeCache::default();
        let request = RequestProbeCache::default();
        let path = [dir.0.join("bin")];
        let run = || {
            let probe = HeaderProbeContext::new(
                &dir.0,
                &host,
                &path,
                &[],
                Duration::from_secs(5),
                Some(&shared),
            )
            .with_request_cache(Some(&request))
            .with_runner(&runner);
            assert!(matches!(
                probe_compiler_deps(&entry, &[], &probe),
                CompilerDepProbe::Inconclusive
            ));
            runner.calls.load(Ordering::Relaxed)
        };

        assert_eq!(run(), 1);
        assert_eq!(run(), 1);
        request.clear();
        assert_eq!(run(), 2);
    }

    #[test]
    fn shared_budget_is_lazy_expires_and_resets_without_sleeping() {
        let host = empty_host();
        let request = RequestProbeBudget::default();
        let ctx = HeaderProbeContext::new(
            Path::new("."),
            &host,
            &[],
            &[],
            Duration::from_secs(10),
            None,
        )
        .with_request_budget(Some(&request));
        let budget = ctx.budget();
        assert!(!ctx.is_budget_exhausted());
        assert_eq!(budget.per_probe_timeout(), Duration::from_millis(1500));
        request.deadline(Duration::ZERO);
        assert!(ctx.is_budget_exhausted());
        assert!(budget.remaining().is_zero());

        request.clear();
        assert_eq!(budget.remaining(), Duration::from_millis(2500));
        assert!(!budget.is_exhausted());
    }

    #[test]
    fn probe_environment_overrides_base_values_in_the_entry_directory() {
        let dir = Dir::new("probe-env");
        let entry = source_entry(&dir, "a.cpp");
        dir.write(".hookah.toml", "[env]\nCPATH = 'inc'\n");
        let host = empty_host();
        let base = [
            ("OTHER".into(), "kept".into()),
            ("CPATH".into(), "old".into()),
        ];
        let probe =
            HeaderProbeContext::new(&dir.0, &host, &[], &base, Duration::from_secs(1), None);

        assert_eq!(
            effective_env_for_entry(&entry, &probe),
            [
                ("CPATH".into(), "inc".into()),
                ("OTHER".into(), "kept".into())
            ]
        );
    }

    #[test]
    fn mapping_candidates_ignore_sources_mapped_to_other_headers() {
        let dir = Dir::new("distinct-mappings");
        let db = dir.db(serde_json::json!([
            {"directory":dir.0, "file":"one.cpp", "command":"clang++ one.cpp"},
            {"directory":dir.0, "file":"two.cpp", "command":"clang++ two.cpp"}
        ]));
        let cfg = CppConfig {
            test: ["one", "two"]
                .map(|name| CppTestMapping {
                    sources: vec![format!("inc/{name}.h").into(), format!("{name}.cpp").into()],
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };

        let (sources, _) = mapping_candidates(&dir.0, "src/../inc/two.h", &cfg, &db);

        assert!(
            matches!(sources.as_slice(), [HeaderCandidate::Unique { entry, .. }]
            if entry.file == dir.0.join("two.cpp"))
        );
    }

    #[test]
    fn mappings_deduplicate_unique_and_conflicting_sources_and_skip_headers() {
        let dir = Dir::new("mapped");
        let db = dir.db(serde_json::json!([
            {"directory":dir.0, "file":"a.cpp", "command":"clang++ a.cpp"},
            {"directory":dir.0, "file":"a.h", "command":"clang++ a.h"},
            {"directory":dir.0, "file":"b.cpp", "command":"clang++ b.cpp"},
            {"directory":dir.0, "file":"b.cpp", "command":"clang++ -DB b.cpp"}
        ]));
        let paths = ["a.h", "a.cpp", "./a.cpp", "b.cpp", "b.cpp"].map(PathBuf::from);
        let mut out = Vec::new();
        collect_compiled_entries(&dir.0, &paths, &db, &mut BTreeSet::new(), &mut out);

        assert!(
            matches!(out.as_slice(), [HeaderCandidate::Unique { entry, .. }, HeaderCandidate::Ambiguous] if entry.file.ends_with("a.cpp"))
        );
        let same = same_stem_candidates(&dir.0, Path::new("a.h"), &db);
        assert!(
            matches!(same.as_slice(), [HeaderCandidate::Unique { entry, .. }] if entry.file.ends_with("a.cpp"))
        );
    }

    #[test]
    fn mapped_candidates_tie_break_only_on_a_single_matching_stem() {
        let dir = Dir::new("tie-break");
        let a = source_entry(&dir, "a.cpp");
        let second = source_entry(&dir, "a.c");
        let other = source_entry(&dir, "other.cpp");
        let header = Path::new("a.hpp");
        fn included(entry: &CompileEntry) -> IncludedCandidate<'_> {
            IncludedCandidate {
                entry,
                spellings: std::slice::from_ref(&entry.file),
                raw_spellings: vec!["a.hpp".into()],
                diagnostic_only: false,
            }
        }

        let candidates = vec![included(&other), included(&a)];
        assert!(!is_already_ambiguous(&candidates, header, true));
        assert!(matches!(pick_unique_candidate(candidates, header, "a.hpp"),
            HeaderResolution::Resolved(entry, _, false) if entry == &a));
        let tied = vec![included(&a), included(&second)];
        assert!(is_already_ambiguous(&tied, header, true));
        assert!(matches!(
            pick_unique_candidate(tied, header, "a.hpp"),
            HeaderResolution::Uncovered(_)
        ));
    }

    #[test]
    fn probe_flags_enable_warnings_once_and_leave_the_input_untouched() {
        let args = ["-w", "-E", "-H", "--", "-w"].map(String::from);
        let result = inject_depfile_flags(args.into(), Path::new("out.d"));
        assert_eq!(
            result,
            [
                "-E",
                "-H",
                "-dI",
                "-fshow-skipped-includes",
                "-MD",
                "-MF",
                "out.d",
                "-MT",
                "probe",
                "-Wgnu-line-marker",
                "-Wno-error=gnu-line-marker",
                "--",
                "-w"
            ]
        );
    }

    #[test]
    fn temporary_depfile_is_removed_on_drop() {
        let dir = Dir::new("depfile-cleanup");
        let path = dir.write("out.d", "probe: a.cpp");
        let guard = TempDepfileGuard(path.clone());
        assert!(path.is_file());
        drop(guard);
        assert!(!path.exists());
    }

    #[test]
    fn incomplete_capture_marker_warning_or_missing_rule_invalidates_success() {
        let dir = Dir::new("probe-output");
        let entry = source_entry(&dir, "a.cpp");
        let host = empty_host();
        let run = |incomplete, stderr: &str, depfile: &str, exit| {
            let (key, (mut output, _)) = stub_dep_empty(&entry.file);
            output.output_incomplete = incomplete;
            output.stderr = stderr.into();
            output.exit_code = Some(exit);
            let runner = StubDepRunner::new(BTreeMap::from([(key, (output, depfile.into()))]));
            let probe =
                HeaderProbeContext::new(&dir.0, &host, &[], &[], Duration::from_secs(5), None)
                    .with_runner(&runner);
            run_compiler_dep_probe(
                &entry,
                Path::new("clang++"),
                vec!["-H".into(), "a.cpp".into()],
                vec![],
                &probe,
            )
        };
        let valid = "probe: a.cpp";
        for result in [
            run(true, "", valid, 0),
            run(false, "warning: extension [-Wgnu-line-marker]", valid, 0),
            run(false, "", "", 0),
        ] {
            assert!(matches!(result, CompilerDepProbe::Inconclusive));
        }
        assert!(matches!(
            run(false, "", "", 1),
            CompilerDepProbe::Partial(_)
        ));
        assert!(matches!(
            run(false, "", valid, 0),
            CompilerDepProbe::Complete { .. }
        ));
    }

    #[test]
    fn source_trace_depth_and_entry_count_must_match_preprocessor_events() {
        let dir = Dir::new("trace-depth");
        let entry = source_entry(&dir, "a.cpp");
        let opened = BTreeSet::from([canonical_key(&dir.write("a.h", ""))]);
        let di = DiParseResult {
            source_events: vec![DiSourceEvent {
                depth: 1,
                entered_path: Some("a.h".into()),
            }],
            cmd_entered: vec![],
            has_conflict: false,
        };

        for trace in ["", ".. a.h", ". a.h\n. a.h"] {
            let result = reconcile_complete_probe(&entry, &di, trace, Some(&opened));
            assert!(matches!(result, CompilerDepProbe::Inconclusive), "{trace}");
        }
    }

    #[test]
    fn source_includes_must_agree_with_the_trace_and_opened_files() {
        let dir = Dir::new("source-includes");
        let entry = source_entry(&dir, "a.cpp");
        let key = canonical_key(&dir.write("a.h", ""));
        let opened = BTreeSet::from([key.clone()]);
        let other = BTreeSet::from([canonical_key(&dir.write("b.h", ""))]);
        let di = DiParseResult {
            source_events: vec![DiSourceEvent {
                depth: 1,
                entered_path: Some("a.h".into()),
            }],
            cmd_entered: vec![],
            has_conflict: false,
        };

        let mismatch = reconcile_complete_probe(&entry, &di, ". b.h", Some(&opened));
        let unopened = reconcile_complete_probe(&entry, &di, ". a.h", Some(&other));
        let partial = reconcile_partial_probe(&entry, &di, Some(&opened));
        let missing = reconcile_partial_probe(&entry, &di, Some(&other));

        assert!(matches!(mismatch, CompilerDepProbe::Inconclusive));
        assert!(matches!(unopened, CompilerDepProbe::Inconclusive));
        assert!(matches!(partial, CompilerDepProbe::Partial(deps) if deps[&key] == ["a.h"]));
        assert!(matches!(missing, CompilerDepProbe::Inconclusive));
    }

    #[test]
    fn forced_include_must_be_opened_and_retains_unique_spellings() {
        let dir = Dir::new("forced-include");
        let entry = source_entry(&dir, "a.cpp");
        let key = canonical_key(&dir.write("a.h", ""));
        let di = DiParseResult {
            source_events: vec![],
            cmd_entered: vec!["a.h".into(), "./a.h".into(), "a.h".into()],
            has_conflict: false,
        };

        let absent = reconcile_complete_probe(&entry, &di, "", Some(&BTreeSet::new()));
        assert!(matches!(absent, CompilerDepProbe::Inconclusive));
        let opened = BTreeSet::from([key.clone()]);
        let CompilerDepProbe::Complete { deps, .. } =
            reconcile_complete_probe(&entry, &di, "", Some(&opened))
        else {
            panic!("expected verified forced include");
        };
        assert_eq!(deps[&key], ["a.h", "./a.h"]);
    }
}
