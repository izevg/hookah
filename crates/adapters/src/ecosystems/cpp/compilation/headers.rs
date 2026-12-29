//! Header-to-TU resolution for semantic checks (`clang-tidy`, `clang -fsyntax-only`).
//!
//! Headers are never compiled standalone. Semantic tools resolve a header either through an
//! explicit `[[cpp.test]]` `sources` mapping or through a unique same-stem compiled TU in
//! `compile_commands.json`.

use std::path::{Path, PathBuf};

use crate::config::cpp::CppConfig;
use crate::ecosystems::output::normalize;

use super::database::{CompilationDatabase, LookupResult, canonical_key};

const HEADER_EXTS: &[&str] = &["h", "hh", "hpp", "hxx", "ipp", "tpp", "inl"];
const SOURCE_EXTS: &[&str] = &["c", "cc", "cpp", "cxx"];

/// Resolved translation unit for a project-relative edit target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedTarget {
    /// Absolute path of the compiled translation unit present in `compile_commands.json`.
    pub(crate) tu_path: PathBuf,
    /// Optional regex-escaped header path for `clang-tidy --header-filter=...`.
    pub(crate) header_filter: Option<String>,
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

/// Resolves a project-relative `target_rel` to a compiled TU in `db`.
pub(crate) fn resolve_target(
    root: &Path,
    target_rel: &str,
    cfg: &CppConfig,
    db: &CompilationDatabase,
) -> Option<ResolvedTarget> {
    let abs_target = normalize(&root.join(target_rel));
    if !is_header(&abs_target) {
        return match db.lookup(&abs_target) {
            LookupResult::Unique(entry) => Some(ResolvedTarget {
                tu_path: entry.file.clone(),
                header_filter: None,
            }),
            LookupResult::Ambiguous | LookupResult::NotFound => None,
        };
    }

    let filter = escape_header_filter(&abs_target);
    let tu = resolve_from_mapping(root, target_rel, cfg, db)
        .or_else(|| resolve_unique_same_stem(root, &abs_target, db))?;
    Some(ResolvedTarget {
        tu_path: tu,
        header_filter: Some(filter),
    })
}

fn resolve_from_mapping(
    root: &Path,
    target_rel: &str,
    cfg: &CppConfig,
    db: &CompilationDatabase,
) -> Option<PathBuf> {
    let wanted = normalized_rel(Path::new(target_rel));
    for mapping in &cfg.test {
        if !mapping
            .sources
            .iter()
            .any(|src| normalized_rel(src) == wanted)
        {
            continue;
        }
        if let Some(found) = first_compiled_in_mapping(root, &mapping.sources, db) {
            return Some(found);
        }
    }
    None
}

fn first_compiled_in_mapping(
    root: &Path,
    sources: &[PathBuf],
    db: &CompilationDatabase,
) -> Option<PathBuf> {
    for src in sources {
        if !is_compiled_source(src) {
            continue;
        }
        let candidate = normalize(&root.join(src));
        if let LookupResult::Unique(entry) = db.lookup(&candidate) {
            return Some(entry.file.clone());
        }
    }
    None
}

fn resolve_unique_same_stem(
    root: &Path,
    abs_header: &Path,
    db: &CompilationDatabase,
) -> Option<PathBuf> {
    let stem = abs_header.file_stem()?;
    let root_key = canonical_key(root);
    let mut matched: Option<PathBuf> = None;
    for entry in db.unique_entries() {
        let same = is_compiled_source(&entry.file)
            && canonical_key(&entry.file).starts_with(&root_key)
            && entry.file.file_stem() == Some(stem);
        if !same {
            continue;
        }
        if matched.is_some() {
            return None;
        }
        matched = Some(entry.file.clone());
    }
    matched
}

fn normalized_rel(path: &Path) -> String {
    normalize(path).to_string_lossy().replace('\\', "/")
}

/// Escapes regex metacharacters in `abs_header` for `clang-tidy --header-filter=...`.
pub(crate) fn escape_header_filter(abs_header: &Path) -> String {
    let resolved = dunce::canonicalize(abs_header).unwrap_or_else(|_| normalize(abs_header));
    escape_regex(&resolved.to_string_lossy())
}

/// Escapes every regex metacharacter in `raw`.
pub(crate) fn escape_regex(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        if matches!(
            ch,
            '.' | '^' | '$' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '*' | '+' | '?' | '\\'
        ) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use crate::config::cpp::CppTestMapping;
    use crate::ecosystems::cpp::compilation::database::DatabaseLocation;
    use crate::ecosystems::testing::{abs, rooted};

    use super::*;

    fn db_from(json: &str) -> CompilationDatabase {
        let loc = DatabaseLocation {
            db_path: abs("/ws/proj/build/compile_commands.json"),
            build_dir: abs("/ws/proj/build"),
        };
        CompilationDatabase::parse(&rooted(json), loc).unwrap()
    }

    #[test]
    fn resolve_target_returns_direct_tu_for_compiled_source() {
        let db = db_from(
            r#"[{"directory":"/ws/proj/build","file":"/ws/proj/src/foo.cpp","arguments":["clang++","/ws/proj/src/foo.cpp"]}]"#,
        );

        let resolved =
            resolve_target(&abs("/ws/proj"), "src/foo.cpp", &CppConfig::default(), &db).unwrap();

        assert_eq!(resolved.tu_path, abs("/ws/proj/src/foo.cpp"));
        assert_eq!(resolved.header_filter, None);
    }

    #[test]
    fn resolve_target_maps_header_via_explicit_cpp_test_sources() {
        let db = db_from(
            r#"[
              {"directory":"/ws/proj/build","file":"/ws/proj/src/engine.cpp","arguments":["clang++","/ws/proj/src/engine.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/other.cpp","arguments":["clang++","/ws/proj/src/other.cpp"]}
            ]"#,
        );
        let cfg = CppConfig {
            test: vec![
                CppTestMapping {
                    sources: vec![PathBuf::from("src/other.cpp")],
                    test_sources: vec![PathBuf::from("tests/other_test.cpp")],
                    target: "other_test".into(),
                    executable: None,
                    names: vec!["Other.Works".into()],
                },
                CppTestMapping {
                    sources: vec![
                        PathBuf::from("include/api.hpp"),
                        PathBuf::from("src/engine.cpp"),
                    ],
                    test_sources: vec![PathBuf::from("tests/engine_test.cpp")],
                    target: "engine_test".into(),
                    executable: None,
                    names: vec!["Engine.Works".into()],
                },
            ],
            ..CppConfig::default()
        };

        let resolved = resolve_target(&abs("/ws/proj"), "include/api.hpp", &cfg, &db).unwrap();

        assert_eq!(resolved.tu_path, abs("/ws/proj/src/engine.cpp"));
        assert!(
            resolved
                .header_filter
                .as_deref()
                .unwrap()
                .ends_with(r"api\.hpp")
        );
    }

    #[test]
    fn resolve_target_maps_header_via_unique_same_stem_tu() {
        let db = db_from(
            r#"[{"directory":"/ws/proj/build","file":"/ws/proj/src/math.cpp","arguments":["clang++","/ws/proj/src/math.cpp"]}]"#,
        );

        let resolved = resolve_target(
            &abs("/ws/proj"),
            "include/math.hpp",
            &CppConfig::default(),
            &db,
        )
        .unwrap();

        assert_eq!(resolved.tu_path, abs("/ws/proj/src/math.cpp"));
        assert!(resolved.header_filter.is_some());
    }

    #[test]
    fn resolve_target_skips_ambiguous_same_stem_and_orphan_headers() {
        let db = db_from(
            r#"[
              {"directory":"/ws/proj/build","file":"/ws/proj/src/a/math.cpp","arguments":["clang++","/ws/proj/src/a/math.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/b/math.cpp","arguments":["clang++","/ws/proj/src/b/math.cpp"]}
            ]"#,
        );

        let ambiguous = resolve_target(
            &abs("/ws/proj"),
            "include/math.hpp",
            &CppConfig::default(),
            &db,
        );
        let orphan = resolve_target(
            &abs("/ws/proj"),
            "include/orphan.hpp",
            &CppConfig::default(),
            &db,
        );

        assert_eq!((ambiguous, orphan), (None, None));
    }

    #[test]
    fn escape_regex_escapes_all_metacharacters() {
        let escaped = escape_regex(r"C:\proj\inc(1)\foo+bar.hpp");

        assert_eq!(escaped, r"C:\\proj\\inc\(1\)\\foo\+bar\.hpp");
    }

    #[test]
    fn resolve_target_ignores_outside_root_and_header_entries_for_same_stem() {
        let db = db_from(
            r#"[
              {"directory":"/ws/proj/build","file":"/ws/other/math.cpp","arguments":["clang++","/ws/other/math.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/include/math.hpp","arguments":["clang++","/ws/proj/include/math.hpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/math.cpp","arguments":["clang++","/ws/proj/src/math.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/dup.cpp","arguments":["clang++","-DA","/ws/proj/src/dup.cpp"]},
              {"directory":"/ws/proj/build","file":"/ws/proj/src/dup.cpp","arguments":["clang++","-DB","/ws/proj/src/dup.cpp"]}
            ]"#,
        );

        let header = resolve_target(
            &abs("/ws/proj"),
            "include/math.hpp",
            &CppConfig::default(),
            &db,
        );
        let ambig_source =
            resolve_target(&abs("/ws/proj"), "src/dup.cpp", &CppConfig::default(), &db);
        let missing_source = resolve_target(
            &abs("/ws/proj"),
            "src/missing.cpp",
            &CppConfig::default(),
            &db,
        );

        assert_eq!(header.unwrap().tu_path, abs("/ws/proj/src/math.cpp"));
        assert_eq!((ambig_source, missing_source), (None, None));
    }
}
