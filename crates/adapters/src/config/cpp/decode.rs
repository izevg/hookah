//! Decode the C++ table separately so malformed fields leave sibling settings intact.
use super::{CppSection, CppTestSection, InvalidCppTestMapping, is_safe_relative_path};
use std::path::PathBuf;

/// Decodes a raw TOML `[cpp]` item independently with field-level diagnostics, so a type error
/// inside `[cpp]` never rejects sibling configuration tables.
pub(crate) fn parse_cpp_item(item: &toml_edit::Item) -> CppSection {
    let Some(table) = item.as_table_like() else {
        return CppSection {
            parse_warnings: vec!["cpp must be a table; ignoring it".into()],
            ..CppSection::default()
        };
    };
    parse_cpp_table(table)
}

/// Decodes a raw TOML `[cpp]` table-like value with field-level diagnostics.
pub(crate) fn parse_cpp_table(table: &dyn toml_edit::TableLike) -> CppSection {
    let mut warnings = Vec::new();
    let mut invalid_tests = Vec::new();
    let build_dir = read_string(table, "build_dir", "cpp.build_dir", &mut warnings);
    let configuration = read_string(table, "configuration", "cpp.configuration", &mut warnings);
    let lint = read_string(table, "lint", "cpp.lint", &mut warnings);
    let typecheck = read_string(table, "typecheck", "cpp.typecheck", &mut warnings);
    let tests = read_string(table, "tests", "cpp.tests", &mut warnings);
    let test = read_test_sections(table, &mut warnings, &mut invalid_tests);
    CppSection {
        build_dir,
        configuration,
        lint,
        typecheck,
        tests,
        test,
        parse_warnings: warnings,
        parse_invalid_tests: invalid_tests,
    }
}

fn read_string(
    table: &dyn toml_edit::TableLike,
    key: &str,
    field: &str,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let item = table.get(key)?;
    if let Some(value) = item.as_str() {
        return Some(value.to_owned());
    }
    warnings.push(format!("{field} must be a string; ignoring it"));
    None
}

fn read_mapping_string(
    table: &dyn toml_edit::TableLike,
    key: &str,
    field: &str,
    warnings: &mut Vec<String>,
) -> (Option<String>, bool) {
    let Some(item) = table.get(key) else {
        return (None, false);
    };
    if let Some(value) = item.as_str() {
        return (Some(value.to_owned()), false);
    }
    warnings.push(format!("{field} must be a string; skipping mapping"));
    (None, true)
}

fn read_string_list(
    table: &dyn toml_edit::TableLike,
    key: &str,
    warnings: &mut Vec<String>,
) -> Vec<String> {
    let Some(item) = table.get(key) else {
        return Vec::new();
    };
    let Some(array) = item.as_array() else {
        warnings.push(format!(
            "cpp.test.{key} must be an array of strings; ignoring it"
        ));
        return Vec::new();
    };
    let mut out = Vec::new();
    for value in array {
        if let Some(text) = value.as_str() {
            out.push(text.to_owned());
        } else {
            warnings.push(format!(
                "cpp.test.{key} entry must be a string; ignoring it"
            ));
        }
    }
    out
}

fn read_test_sections(
    table: &dyn toml_edit::TableLike,
    warnings: &mut Vec<String>,
    invalid_tests: &mut Vec<InvalidCppTestMapping>,
) -> Option<Vec<CppTestSection>> {
    let item = table.get("test")?;
    if let Some(entries) = item.as_array_of_tables() {
        return Some(
            entries
                .iter()
                .map(|entry| read_one_test_section(entry, warnings))
                .collect(),
        );
    }
    if let Some(array) = item.as_array() {
        let mut out = Vec::with_capacity(array.len());
        for value in array {
            if let Some(inline) = value.as_inline_table() {
                out.push(read_one_test_section(inline, warnings));
            } else {
                let reason = "cpp.test entry must be a table";
                warnings.push(format!("{reason}; ignoring it"));
                invalid_tests.push(InvalidCppTestMapping {
                    sources: Vec::new(),
                    applies_to_all: true,
                    reason: reason.into(),
                });
            }
        }
        return Some(out);
    }
    let reason = "cpp.test must be an array of tables";
    warnings.push(format!("{reason}; ignoring it"));
    invalid_tests.push(InvalidCppTestMapping {
        sources: Vec::new(),
        applies_to_all: true,
        reason: reason.into(),
    });
    None
}

struct SelectorList {
    raw: Vec<String>,
    fallback_safe: Vec<PathBuf>,
    error: Option<String>,
}

fn read_selector_list(
    table: &dyn toml_edit::TableLike,
    key: &str,
    warnings: &mut Vec<String>,
) -> SelectorList {
    let Some(item) = table.get(key) else {
        return SelectorList {
            raw: Vec::new(),
            fallback_safe: Vec::new(),
            error: None,
        };
    };
    let Some(array) = item.as_array() else {
        let reason = format!("cpp.test.{key} must be an array of strings");
        warnings.push(format!("{reason}; skipping mapping"));
        let mut fallback_safe = Vec::new();
        if let Some(single) = item.as_str() {
            let path = PathBuf::from(single.trim());
            if is_safe_relative_path(&path) {
                fallback_safe.push(path);
            }
        }
        return SelectorList {
            raw: Vec::new(),
            fallback_safe,
            error: Some(reason),
        };
    };
    let mut raw = Vec::new();
    let mut error = None;
    for value in array {
        if let Some(text) = value.as_str() {
            raw.push(text.to_owned());
        } else {
            let reason = format!("cpp.test.{key} entry must be a string");
            warnings.push(format!("{reason}; skipping mapping"));
            if error.is_none() {
                error = Some(reason);
            }
        }
    }
    SelectorList {
        raw,
        fallback_safe: Vec::new(),
        error,
    }
}

fn read_one_test_section(
    entry: &dyn toml_edit::TableLike,
    warnings: &mut Vec<String>,
) -> CppTestSection {
    let (target, target_invalid) =
        read_mapping_string(entry, "target", "cpp.test.target", warnings);
    let (executable, executable_invalid) =
        read_mapping_string(entry, "executable", "cpp.test.executable", warnings);
    let sources = read_selector_list(entry, "sources", warnings);
    let test_sources = read_selector_list(entry, "test_sources", warnings);
    let mut fallback_sources = sources.fallback_safe;
    fallback_sources.extend(test_sources.fallback_safe);
    CppTestSection {
        sources: sources.raw,
        test_sources: test_sources.raw,
        target,
        executable,
        names: read_string_list(entry, "names", warnings),
        target_invalid,
        executable_invalid,
        sources_invalid: sources.error,
        test_sources_invalid: test_sources.error,
        fallback_sources,
    }
}
