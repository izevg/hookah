//! Typed `[cpp]` project configuration loaded from `.hookah.toml`.
//!
//! All paths are validated as project-relative without traversal, and build targets exclude
//! empty, option-like, and broad pseudo-targets. Invalid values emit warnings and are ignored
//! to preserve the fail-open invariant.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

macro_rules! cpp_tool_enum {
    ($(#[$meta:meta])* pub enum $name:ident { $(#[$vmeta:meta])* $variant:ident => $lit:literal }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $(#[$vmeta])*
            $variant,
        }

        impl $name {
            /// Stable configuration identifier.
            pub fn name(self) -> &'static str {
                match self {
                    Self::$variant => $lit,
                }
            }

            /// Parses a tool identifier from configuration.
            pub fn from_name(name: &str) -> Option<Self> {
                (name == $lit).then_some(Self::$variant)
            }
        }
    };
}

cpp_tool_enum! {
    /// Supported C/C++ lint tool configured under `[cpp].lint`.
    pub enum CppLintTool {
        /// `clang-tidy` semantic linter.
        ClangTidy => "clang-tidy"
    }
}

cpp_tool_enum! {
    /// Supported C/C++ typecheck tool configured under `[cpp].typecheck`.
    pub enum CppTypecheckTool {
        /// Clang driver syntax/typecheck pass (`-fsyntax-only`).
        Clang => "clang"
    }
}

cpp_tool_enum! {
    /// Supported C/C++ test runner configured under `[cpp].tests`.
    pub enum CppTestRunner {
        /// CMake/CTest runner with ordered build barrier.
        Ctest => "ctest"
    }
}

/// Explicit related-test mapping from `[[cpp.test]]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CppTestMapping {
    /// Project-relative production source or header paths mapped to these tests.
    pub sources: Vec<PathBuf>,
    /// Project-relative test source paths mapped to these tests.
    pub test_sources: Vec<PathBuf>,
    /// Single concrete build target owning the test executable.
    pub target: String,
    /// Optional project-relative expected test executable path.
    pub executable: Option<PathBuf>,
    /// Exact registered test names to run.
    pub names: Vec<String>,
}

/// Structured validation failure for a malformed `[[cpp.test]]` entry or `cpp.test` table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvalidCppTestMapping {
    /// Safe project-relative source or test source paths parsed from the rejected entry.
    pub sources: Vec<PathBuf>,
    /// True when the invalid entry cannot be scoped to specific source paths (for example
    /// `test = ["not-a-table"]`, `test = "bad"`, or a rejected entry without valid paths).
    pub applies_to_all: bool,
    /// Human-readable validation failure reason.
    pub reason: String,
}

/// Validated `[cpp]` configuration for a project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CppConfig {
    /// Project-relative build directory containing `compile_commands.json` / CMake build tree.
    pub build_dir: Option<PathBuf>,
    /// Multi-config generator configuration name (e.g. `Debug`, `Release`).
    pub configuration: Option<String>,
    /// Configured C/C++ linter.
    pub lint: Option<CppLintTool>,
    /// Configured C/C++ typecheck driver.
    pub typecheck: Option<CppTypecheckTool>,
    /// Configured C/C++ test runner.
    pub tests: Option<CppTestRunner>,
    /// Explicit source-to-test mappings.
    pub test: Vec<CppTestMapping>,
    /// Structured validation failures for rejected or malformed `[[cpp.test]]` entries.
    pub invalid_tests: Vec<InvalidCppTestMapping>,
}

/// Effective C/C++ settings and the highest-precedence config source that set a value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CppSetting {
    /// Resolved typed configuration.
    pub config: CppConfig,
    /// Config source that last contributed a valid `[cpp]` field.
    pub source: Option<String>,
    /// Validation and parse warnings emitted while resolving `[cpp]` layers.
    pub warnings: Vec<String>,
}

impl CppSetting {
    /// Merges one raw `[cpp]` layer into `self`, recording warnings for invalid entries.
    pub fn apply(&mut self, section: CppSection, source: &str, warnings: &mut Vec<String>) {
        let start = warnings.len();
        if section.apply(&mut self.config, source, warnings) {
            self.source = Some(source.to_owned());
        }
        for warning in &warnings[start..] {
            if !self.warnings.contains(warning) {
                self.warnings.push(warning.clone());
            }
        }
    }
}

/// Raw deserialized `[cpp]` table from one TOML config layer.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CppSection {
    /// Optional project-relative build directory.
    pub build_dir: Option<String>,
    /// Optional build configuration name.
    pub configuration: Option<String>,
    /// Optional linter identifier.
    pub lint: Option<String>,
    /// Optional typecheck identifier.
    pub typecheck: Option<String>,
    /// Optional test runner identifier.
    pub tests: Option<String>,
    /// Optional explicit test mappings.
    pub test: Option<Vec<CppTestSection>>,
    /// Field-level parse diagnostics collected when decoding the raw TOML item.
    #[serde(skip)]
    pub parse_warnings: Vec<String>,
    /// Structured parse failures for malformed `cpp.test` tables or elements.
    #[serde(skip)]
    pub parse_invalid_tests: Vec<InvalidCppTestMapping>,
}

/// Raw deserialized `[[cpp.test]]` entry.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CppTestSection {
    /// Project-relative source paths.
    pub sources: Vec<String>,
    /// Project-relative test source paths.
    pub test_sources: Vec<String>,
    /// Build target name.
    pub target: Option<String>,
    /// Optional project-relative executable path.
    pub executable: Option<String>,
    /// Registered test names.
    pub names: Vec<String>,
    /// Set when `target` was present with a non-string TOML value.
    #[serde(skip)]
    pub target_invalid: bool,
    /// Set when `executable` was present with a non-string TOML value.
    #[serde(skip)]
    pub executable_invalid: bool,
    /// First selector parse failure on `sources` (wrong type or non-string element).
    #[serde(skip)]
    pub sources_invalid: Option<String>,
    /// First selector parse failure on `test_sources` (wrong type or non-string element).
    #[serde(skip)]
    pub test_sources_invalid: Option<String>,
    /// Usable safe relative paths recovered from a wrongly typed string selector for scoped skips.
    #[serde(skip)]
    pub fallback_sources: Vec<PathBuf>,
}

impl CppSection {
    /// Validates and applies fields from `self` onto `target`, warning on invalid values.
    pub fn apply(self, target: &mut CppConfig, source: &str, warnings: &mut Vec<String>) -> bool {
        for raw in self.parse_warnings {
            warnings.push(format!("{source}: {raw}"));
        }
        let mut applied = apply_field(
            self.build_dir,
            "cpp.build_dir",
            parse_relative_path,
            &mut target.build_dir,
            source,
            warnings,
        );
        applied |= apply_field(
            self.configuration,
            "cpp.configuration",
            parse_configuration,
            &mut target.configuration,
            source,
            warnings,
        );
        applied |= apply_field(
            self.lint,
            "cpp.lint",
            CppLintTool::from_name,
            &mut target.lint,
            source,
            warnings,
        );
        applied |= apply_field(
            self.typecheck,
            "cpp.typecheck",
            CppTypecheckTool::from_name,
            &mut target.typecheck,
            source,
            warnings,
        );
        applied |= apply_field(
            self.tests,
            "cpp.tests",
            CppTestRunner::from_name,
            &mut target.tests,
            source,
            warnings,
        );
        if let Some(entries) = self.test {
            let mut accepted: Vec<CppTestMapping> = Vec::new();
            let mut invalid = self.parse_invalid_tests;
            let mut owners: HashMap<String, (String, Option<PathBuf>)> = HashMap::new();
            for entry in entries {
                let mapping = match validate_test_mapping(entry, source, warnings) {
                    Ok(mapping) => mapping,
                    Err(failure) => {
                        invalid.push(failure);
                        continue;
                    }
                };
                if let Some(conflict) = conflicting_test_name(&owners, &mapping) {
                    let reason = format!(
                        "conflicting [[cpp.test]] owner for CTest name {conflict:?} (target {:?})",
                        mapping.target
                    );
                    warnings.push(format!("{source}: {reason}; skipping mapping"));
                    let mut entry_sources = mapping.sources;
                    entry_sources.extend(mapping.test_sources);
                    let applies_to_all = entry_sources.is_empty();
                    invalid.push(InvalidCppTestMapping {
                        sources: entry_sources,
                        applies_to_all,
                        reason,
                    });
                    continue;
                }
                for name in &mapping.names {
                    owners
                        .entry(name.clone())
                        .or_insert_with(|| (mapping.target.clone(), mapping.executable.clone()));
                }
                accepted.push(mapping);
            }
            target.test = accepted;
            target.invalid_tests = invalid;
            applied = true;
        } else if !self.parse_invalid_tests.is_empty() {
            target.invalid_tests.extend(self.parse_invalid_tests);
        }
        applied
    }
}

fn conflicting_test_name<'a>(
    owners: &HashMap<String, (String, Option<PathBuf>)>,
    candidate: &'a CppTestMapping,
) -> Option<&'a str> {
    for name in &candidate.names {
        if let Some((prev_target, prev_exe)) = owners.get(name)
            && (prev_target != &candidate.target || prev_exe != &candidate.executable)
        {
            return Some(name.as_str());
        }
    }
    None
}

/// Returns `true` when `path` is a safe project-relative path (non-empty, non-absolute, no `..`
/// traversal, no raw backslashes, and no Windows drive or root prefix).
pub fn is_safe_relative_path(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    if raw.is_empty() || raw.contains(['\\', '\0']) || has_windows_drive_prefix(raw) {
        return false;
    }
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            _ => return false,
        }
    }
    has_normal
}

/// Returns `true` when `target` is a single concrete build target token (non-empty, no
/// whitespace, control characters, path separators, or CMake list separators `;`, not starting
/// with `-`, not an intermediate object/assembly/preprocessed output such as `*.o` or `*.obj`,
/// and not a CMake/generator pseudo-target or housekeeping rule such as `all`, `ALL_BUILD`,
/// `help`, `test`, `install`, `clean`, `edit_cache`, or `cmake_check_build_system`).
pub fn is_safe_build_target(target: &str) -> bool {
    if target.is_empty()
        || target.starts_with('-')
        || target
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, ';' | '/' | '\\'))
    {
        return false;
    }
    !is_cmake_pseudo_target(target) && !is_intermediate_artifact_target(target)
}

const CMAKE_PSEUDO_TARGETS: &[&str] = &[
    "all",
    "all_build",
    "build_all",
    "clean",
    "default_target",
    "help",
    "test",
    "run_tests",
    "install",
    "preinstall",
    "edit_cache",
    "rebuild_cache",
    "list_install_components",
    "depend",
    "package",
    "package_source",
    "zero_check",
    "cmake_check_build_system",
    "cmake_force",
    "cmake_echo_color",
    "cmake_progress_start",
    "cmake_binary_dir",
    "cmake_source_dir",
    "continuous",
    "experimental",
    "nightly",
    "continuousbuild",
    "continuousconfigure",
    "continuouscoverage",
    "continuousmemcheck",
    "continuousstart",
    "continuoussubmit",
    "continuoustest",
    "continuousupdate",
    "experimentalbuild",
    "experimentalconfigure",
    "experimentalcoverage",
    "experimentalmemcheck",
    "experimentalstart",
    "experimentalsubmit",
    "experimentaltest",
    "experimentalupdate",
    "nightlybuild",
    "nightlyconfigure",
    "nightlycoverage",
    "nightlymemcheck",
    "nightlymemorycheck",
    "nightlystart",
    "nightlysubmit",
    "nightlytest",
    "nightlyupdate",
];

const INTERMEDIATE_TARGET_SUFFIXES: &[&str] = &[
    ".o", ".obj", ".s", ".i", ".ii", ".d", ".lo", ".bc", ".pch", ".gch",
];

fn is_cmake_pseudo_target(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with("cmakefiles") || CMAKE_PSEUDO_TARGETS.contains(&lower.as_str())
}

fn is_intermediate_artifact_target(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    INTERMEDIATE_TARGET_SUFFIXES
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

/// Returns `true` when `path` is a readable TOML file containing a `[cpp]` table.
pub fn has_cpp_section(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return false;
    };
    doc.get("cpp")
        .is_some_and(|item| item.as_table_like().is_some())
}

/// Loads and validates `[cpp]` settings directly from `<root>/.hookah.toml`.
///
/// Missing or unreadable files return default configuration without warnings; malformed TOML or
/// invalid field values emit warnings and leave valid defaults in place.
pub fn load_project(root: &Path) -> (CppConfig, Vec<String>) {
    let path = root.join(super::env::PROJECT_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return (CppConfig::default(), Vec::new());
    };
    parse_project_toml(&text, &path.display().to_string())
}

/// Parses and validates `[cpp]` settings from TOML text, ignoring invalid entries with warnings.
pub fn parse_project_toml(text: &str, source: &str) -> (CppConfig, Vec<String>) {
    let doc = match text.parse::<toml_edit::DocumentMut>() {
        Ok(doc) => doc,
        Err(err) => {
            let reason = err.to_string().replace('\n', " ");
            return (
                CppConfig::default(),
                vec![format!("{source}: invalid TOML ({reason}); ignoring [cpp]")],
            );
        }
    };
    let Some(cpp_item) = doc.get("cpp") else {
        return (CppConfig::default(), Vec::new());
    };
    let section = parse_cpp_item(cpp_item);
    let mut warnings = Vec::new();
    let mut config = CppConfig::default();
    section.apply(&mut config, source, &mut warnings);
    (config, warnings)
}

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

fn has_windows_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn parse_relative_path(raw: &str) -> Option<PathBuf> {
    let path = PathBuf::from(raw);
    is_safe_relative_path(&path).then_some(path)
}

fn parse_configuration(raw: &str) -> Option<String> {
    let valid = !raw.is_empty() && !raw.starts_with('-') && !raw.contains(['/', '\\', '\0']);
    valid.then(|| raw.to_owned())
}

fn apply_field<T>(
    raw: Option<String>,
    field: &str,
    parse: fn(&str) -> Option<T>,
    slot: &mut Option<T>,
    source: &str,
    warnings: &mut Vec<String>,
) -> bool {
    let Some(raw) = raw else {
        return false;
    };
    if let Some(value) = parse(raw.trim()) {
        *slot = Some(value);
        return true;
    }
    warnings.push(format!("{source}: invalid {field} {raw:?}; ignoring it"));
    false
}

fn validate_test_mapping(
    entry: CppTestSection,
    source: &str,
    warnings: &mut Vec<String>,
) -> Result<CppTestMapping, InvalidCppTestMapping> {
    let all_sources = collect_entry_safe_sources(&entry);
    let make_invalid = |reason: String| InvalidCppTestMapping {
        applies_to_all: all_sources.is_empty(),
        sources: all_sources.clone(),
        reason,
    };

    let target = validate_mapping_target(&entry, source, warnings).map_err(make_invalid)?;
    let executable = validate_mapping_executable(&entry, source, warnings).map_err(make_invalid)?;
    let (sources, test_sources) =
        validate_mapping_selectors(&entry, &target, source, warnings).map_err(make_invalid)?;
    let names = filter_non_empty_names(entry.names, source, warnings);
    if names.is_empty() {
        let reason = format!("cpp.test entry for target {target:?} has no valid test names");
        warnings.push(format!("{source}: {reason}; skipping mapping"));
        return Err(make_invalid(reason));
    }
    Ok(CppTestMapping {
        sources,
        test_sources,
        target,
        executable,
        names,
    })
}

fn collect_entry_safe_sources(entry: &CppTestSection) -> Vec<PathBuf> {
    let mut all_sources = collect_safe_paths(&entry.sources);
    all_sources.extend(collect_safe_paths(&entry.test_sources));
    for extra in &entry.fallback_sources {
        if !all_sources.contains(extra) {
            all_sources.push(extra.clone());
        }
    }
    all_sources
}

fn validate_mapping_target(
    entry: &CppTestSection,
    source: &str,
    warnings: &mut Vec<String>,
) -> Result<String, String> {
    if entry.target_invalid {
        return Err("cpp.test.target must be a string".into());
    }
    let target = entry.target.clone().unwrap_or_default();
    if !is_safe_build_target(&target) {
        let reason = format!("invalid cpp.test.target {target:?}");
        warnings.push(format!("{source}: {reason}; skipping mapping"));
        return Err(reason);
    }
    Ok(target)
}

fn validate_mapping_executable(
    entry: &CppTestSection,
    source: &str,
    warnings: &mut Vec<String>,
) -> Result<Option<PathBuf>, String> {
    if entry.executable_invalid {
        return Err("cpp.test.executable must be a string".into());
    }
    match &entry.executable {
        Some(raw) => {
            let path = PathBuf::from(raw.trim());
            if !is_safe_relative_path(&path) {
                let reason = format!("invalid cpp.test.executable {raw:?}");
                warnings.push(format!("{source}: {reason}; skipping mapping"));
                return Err(reason);
            }
            Ok(Some(path))
        }
        None => Ok(None),
    }
}

fn validate_mapping_selectors(
    entry: &CppTestSection,
    target: &str,
    source: &str,
    warnings: &mut Vec<String>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    if let Some(reason) = entry
        .sources_invalid
        .as_ref()
        .or(entry.test_sources_invalid.as_ref())
    {
        return Err(reason.clone());
    }
    let (sources, src_err) =
        validate_selector_paths(&entry.sources, "cpp.test.sources", source, warnings);
    let (test_sources, test_src_err) = validate_selector_paths(
        &entry.test_sources,
        "cpp.test.test_sources",
        source,
        warnings,
    );
    if let Some(reason) = src_err.or(test_src_err) {
        return Err(reason);
    }
    if sources.is_empty() && test_sources.is_empty() {
        let reason =
            format!("cpp.test entry for target {target:?} has no valid sources or test_sources");
        warnings.push(format!("{source}: {reason}; skipping mapping"));
        return Err(reason);
    }
    Ok((sources, test_sources))
}

fn collect_safe_paths(raw_paths: &[String]) -> Vec<PathBuf> {
    raw_paths
        .iter()
        .map(|raw| PathBuf::from(raw.trim()))
        .filter(|path| is_safe_relative_path(path))
        .collect()
}

fn validate_selector_paths(
    raw_paths: &[String],
    field: &str,
    source: &str,
    warnings: &mut Vec<String>,
) -> (Vec<PathBuf>, Option<String>) {
    let mut out = Vec::new();
    let mut first_error = None;
    for raw in raw_paths {
        let path = PathBuf::from(raw.trim());
        if is_safe_relative_path(&path) {
            out.push(path);
        } else {
            let reason = format!("invalid {field} path {raw:?}");
            warnings.push(format!("{source}: {reason}; skipping mapping"));
            if first_error.is_none() {
                first_error = Some(reason);
            }
        }
    }
    (out, first_error)
}

fn filter_non_empty_names(
    raw_names: Vec<String>,
    source: &str,
    warnings: &mut Vec<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for raw in raw_names {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            warnings.push(format!("{source}: empty cpp.test.names entry; ignoring it"));
        } else {
            out.push(trimmed.to_owned());
        }
    }
    out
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn cpp_scalar_emits_a_table_warning() {
        let (_, warnings) = parse_project_toml("cpp = false", "hookah.toml");

        assert_eq!(warnings, ["hookah.toml: cpp must be a table; ignoring it"]);
    }

    #[test]
    fn ctest_names_conflict_when_either_owner_attribute_changes() {
        let base = CppTestMapping {
            target: "unit".into(),
            executable: Some("build/unit".into()),
            names: vec!["Unit.Passes".into()],
            ..CppTestMapping::default()
        };
        let owners = HashMap::from([(
            "Unit.Passes".into(),
            (base.target.clone(), base.executable.clone()),
        )]);
        let different_target = CppTestMapping {
            target: "other".into(),
            ..base.clone()
        };
        let different_exe = CppTestMapping {
            executable: Some("build/other".into()),
            ..base.clone()
        };

        let collisions = [&base, &different_target, &different_exe]
            .map(|mapping| conflicting_test_name(&owners, mapping));

        assert_eq!(collisions, [None, Some("Unit.Passes"), Some("Unit.Passes")]);
    }

    #[test]
    fn cpp_apply_preserves_invalid_entries_even_without_a_test_array() {
        let invalid = InvalidCppTestMapping {
            sources: vec!["src/a.cpp".into()],
            applies_to_all: false,
            reason: "invalid mapping".into(),
        };
        let section = CppSection {
            parse_invalid_tests: vec![invalid.clone()],
            ..CppSection::default()
        };
        let mut config = CppConfig::default();

        section.apply(&mut config, "hookah.toml", &mut Vec::new());

        assert_eq!(config.invalid_tests, [invalid]);
    }

    #[test]
    fn parses_valid_cpp_config_and_test_mapping() {
        let toml = r#"
[cpp]
build_dir = "out/debug"
configuration = "Debug"
lint = "clang-tidy"
typecheck = "clang"
tests = "ctest"

[[cpp.test]]
sources = ["src/foo.cpp", "include/foo.hpp"]
test_sources = ["tests/foo_test.cpp"]
target = "foo_unit"
executable = "out/debug/bin/foo_check"
names = ["FooTest.DoesX", "FooTest.DoesY"]
"#;

        let (cfg, warnings) = parse_project_toml(toml, ".hookah.toml");

        assert!(warnings.is_empty());
        assert_eq!(cfg.build_dir, Some(PathBuf::from("out/debug")));
        assert_eq!(cfg.configuration.as_deref(), Some("Debug"));
        assert_eq!(cfg.lint, Some(CppLintTool::ClangTidy));
        assert_eq!(cfg.typecheck, Some(CppTypecheckTool::Clang));
        assert_eq!(cfg.tests, Some(CppTestRunner::Ctest));
        assert_eq!(
            cfg.test,
            vec![CppTestMapping {
                sources: vec![
                    PathBuf::from("src/foo.cpp"),
                    PathBuf::from("include/foo.hpp")
                ],
                test_sources: vec![PathBuf::from("tests/foo_test.cpp")],
                target: "foo_unit".into(),
                executable: Some(PathBuf::from("out/debug/bin/foo_check")),
                names: vec!["FooTest.DoesX".into(), "FooTest.DoesY".into()],
            }]
        );
    }

    #[test]
    fn safe_relative_path_rejects_absolute_traversal_and_drive_prefixes() {
        let valid = (
            is_safe_relative_path(Path::new("build")),
            is_safe_relative_path(Path::new("out/debug/bin/test")),
            is_safe_relative_path(Path::new("./build")),
        );
        let invalid = (
            is_safe_relative_path(Path::new("")),
            is_safe_relative_path(Path::new(".")),
            is_safe_relative_path(Path::new("/etc/passwd")),
            is_safe_relative_path(Path::new("../escape")),
            is_safe_relative_path(Path::new("out/../escape")),
            is_safe_relative_path(Path::new(r"C:\build")),
            is_safe_relative_path(Path::new(r"\root\build")),
        );

        assert_eq!(valid, (true, true, true));
        assert_eq!(invalid, (false, false, false, false, false, false, false));
    }

    #[test]
    fn safe_build_target_rejects_empty_option_like_and_broad_targets() {
        let valid = (
            is_safe_build_target("foo_unit"),
            is_safe_build_target("core-tests"),
        );
        let invalid = (
            is_safe_build_target(""),
            is_safe_build_target("  "),
            is_safe_build_target("-j8"),
            is_safe_build_target("--clean-first"),
            is_safe_build_target("all"),
            is_safe_build_target("ALL_BUILD"),
            is_safe_build_target("test"),
            is_safe_build_target("install"),
            is_safe_build_target("clean"),
        );

        assert_eq!(valid, (true, true));
        assert_eq!(
            invalid,
            (
                false, false, false, false, false, false, false, false, false
            )
        );
    }

    #[test]
    fn invalid_values_emit_warnings_without_breaking_valid_fields() {
        let toml = r#"
[cpp]
build_dir = "../outside"
configuration = "-bad"
lint = "unknown-linter"
typecheck = "msvc"
tests = "gtest"

[[cpp.test]]
sources = ["src/ok.cpp", "/abs/bad.cpp"]
test_sources = ["../bad_test.cpp"]
target = "all"
names = ["A"]

[[cpp.test]]
sources = ["src/good.cpp"]
test_sources = ["tests/good_test.cpp"]
target = "good_unit"
executable = "build/good_unit"
names = ["Good.Case", "  "]
"#;

        let (cfg, warnings) = parse_project_toml(toml, ".hookah.toml");

        assert_eq!(cfg.build_dir, None);
        assert_eq!(cfg.configuration, None);
        assert_eq!(cfg.lint, None);
        assert_eq!(cfg.typecheck, None);
        assert_eq!(cfg.tests, None);
        assert_eq!(cfg.test.len(), 1);
        assert_eq!(cfg.test[0].target, "good_unit");
        assert_eq!(cfg.test[0].sources, vec![PathBuf::from("src/good.cpp")]);
        assert_eq!(cfg.test[0].names, vec!["Good.Case"]);
        assert_eq!(warnings.len(), 7);
    }

    #[test]
    fn invalid_scalar_selector_rejects_mapping_into_scoped_invalid_tests() {
        let string_src = r#"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = "a.cpp"
target = "unit"
names = ["Two"]
"#;

        let (cfg_str, warn_str) = parse_project_toml(string_src, ".hookah.toml");

        assert!(cfg_str.test.is_empty());
        assert_eq!(cfg_str.invalid_tests.len(), 1);
        assert!(!cfg_str.invalid_tests[0].applies_to_all);
        assert_eq!(
            cfg_str.invalid_tests[0].sources,
            vec![PathBuf::from("a.cpp")]
        );
        assert!(!warn_str.is_empty());
    }

    #[test]
    fn invalid_traversal_selector_rejects_mapping_into_global_invalid_tests() {
        let traversal = r#"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = ["../a.cpp"]
target = "unit"
names = ["Two"]
"#;

        let (cfg_trav, warn_trav) = parse_project_toml(traversal, ".hookah.toml");

        assert!(cfg_trav.test.is_empty());
        assert_eq!(cfg_trav.invalid_tests.len(), 1);
        assert!(cfg_trav.invalid_tests[0].applies_to_all);
        assert!(cfg_trav.invalid_tests[0].sources.is_empty());
        assert!(!warn_trav.is_empty());
    }

    #[test]
    fn invalid_mixed_selector_rejects_mapping_retaining_valid_scope() {
        let partial = r#"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = ["src/good.cpp", "../escape.cpp"]
test_sources = ["tests/good_test.cpp"]
target = "good_unit"
names = ["Good.Case"]
"#;

        let (cfg_part, warn_part) = parse_project_toml(partial, ".hookah.toml");

        assert!(cfg_part.test.is_empty());
        assert_eq!(cfg_part.invalid_tests.len(), 1);
        assert!(!cfg_part.invalid_tests[0].applies_to_all);
        assert_eq!(
            cfg_part.invalid_tests[0].sources,
            vec![
                PathBuf::from("src/good.cpp"),
                PathBuf::from("tests/good_test.cpp")
            ]
        );
        assert!(!warn_part.is_empty());
    }

    #[test]
    fn unsafe_executable_skips_entire_test_mapping_with_warning() {
        let toml = r#"
[[cpp.test]]
sources = ["src/foo.cpp"]
target = "foo_unit"
executable = "/usr/bin/true"
names = ["Foo.Case"]
"#;

        let (cfg, warnings) = parse_project_toml(toml, ".hookah.toml");

        assert!(cfg.test.is_empty());
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn malformed_toml_fails_open_with_warning() {
        let (cfg, warnings) = parse_project_toml("[cpp\nbuild_dir = 1", ".hookah.toml");

        assert_eq!(cfg, CppConfig::default());
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn wrong_field_types_warn_and_preserve_sibling_fields() {
        let toml = r#"
[cpp]
build_dir = 42
lint = "clang-tidy"
"#;

        let (cfg, warnings) = parse_project_toml(toml, ".hookah.toml");

        assert_eq!(cfg.build_dir, None);
        assert_eq!(cfg.lint, Some(CppLintTool::ClangTidy));
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn tool_enums_round_trip_stable_names() {
        let round_trip = (
            CppLintTool::from_name(CppLintTool::ClangTidy.name()),
            CppTypecheckTool::from_name(CppTypecheckTool::Clang.name()),
            CppTestRunner::from_name(CppTestRunner::Ctest.name()),
            CppLintTool::from_name("other"),
            CppTypecheckTool::from_name("other"),
            CppTestRunner::from_name("other"),
        );

        assert_eq!(
            round_trip,
            (
                Some(CppLintTool::ClangTidy),
                Some(CppTypecheckTool::Clang),
                Some(CppTestRunner::Ctest),
                None,
                None,
                None,
            )
        );
    }

    fn temp_cfg_dir(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "hookah-cpp-cfg-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn has_cpp_section_recognizes_table_and_ignores_comments_and_missing_files() {
        let dir = temp_cfg_dir("section");
        let missing = dir.join("missing.toml");
        let commented = dir.join("commented.toml");
        let valid = dir.join("valid.toml");
        std::fs::write(&commented, "# [cpp]\n[slop]\nmode = \"warn\"\n").unwrap();
        std::fs::write(&valid, "[cpp]\nbuild_dir = \"build\"\n").unwrap();

        let results = (
            has_cpp_section(&missing),
            has_cpp_section(&commented),
            has_cpp_section(&valid),
        );
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(results, (false, false, true));
    }

    #[test]
    fn load_project_returns_default_when_missing_and_loads_valid_cpp_section() {
        let missing_dir = temp_cfg_dir("missing");
        let valid_dir = temp_cfg_dir("valid");
        std::fs::write(
            valid_dir.join(".hookah.toml"),
            "[cpp]\nbuild_dir = \"build\"\nlint = \"clang-tidy\"\n",
        )
        .unwrap();

        let (missing_cfg, missing_warn) = load_project(&missing_dir);
        let (loaded, warnings) = load_project(&valid_dir);
        let _ = std::fs::remove_dir_all(&missing_dir);
        let _ = std::fs::remove_dir_all(&valid_dir);

        assert_eq!(missing_cfg, CppConfig::default());
        assert!(missing_warn.is_empty());
        assert!(warnings.is_empty());
        assert_eq!(loaded.build_dir, Some(PathBuf::from("build")));
        assert_eq!(loaded.lint, Some(CppLintTool::ClangTidy));
    }

    #[test]
    fn safe_relative_path_rejects_interior_backslash_and_forward_slash_drive_prefix() {
        let single_char_ok = is_safe_relative_path(Path::new("a"));
        let interior_backslash = is_safe_relative_path(Path::new(r"out\debug"));
        let drive_forward_slash = is_safe_relative_path(Path::new("C:/build"));
        let drive_relative = is_safe_relative_path(Path::new("C:build"));

        assert!(single_char_ok);
        assert!(!interior_backslash);
        assert!(!drive_forward_slash);
        assert!(!drive_relative);
    }

    #[test]
    fn cpp_setting_apply_leaves_source_unset_for_empty_section() {
        let mut setting = CppSetting::default();
        let mut warnings = Vec::new();

        setting.apply(CppSection::default(), "empty.toml", &mut warnings);

        assert!(warnings.is_empty());
        assert_eq!(setting.source, None);
    }

    #[test]
    fn cpp_setting_apply_records_source_when_section_applies_valid_field() {
        let mut setting = CppSetting::default();
        let mut warnings = Vec::new();

        setting.apply(
            CppSection {
                build_dir: Some("build".into()),
                ..CppSection::default()
            },
            ".hookah.toml",
            &mut warnings,
        );

        assert!(warnings.is_empty());
        assert_eq!(setting.source.as_deref(), Some(".hookah.toml"));
        assert_eq!(setting.config.build_dir, Some(PathBuf::from("build")));
    }

    #[test]
    fn cpp_section_apply_returns_true_for_each_individual_scalar_field() {
        let mut warnings = Vec::new();
        let mut cfg_conf = CppConfig::default();
        let mut cfg_lint = CppConfig::default();
        let mut cfg_typecheck = CppConfig::default();
        let mut cfg_tests = CppConfig::default();

        let applied = (
            CppSection {
                configuration: Some("Release".into()),
                ..CppSection::default()
            }
            .apply(&mut cfg_conf, "a", &mut warnings),
            CppSection {
                lint: Some("clang-tidy".into()),
                ..CppSection::default()
            }
            .apply(&mut cfg_lint, "a", &mut warnings),
            CppSection {
                typecheck: Some("clang".into()),
                ..CppSection::default()
            }
            .apply(&mut cfg_typecheck, "a", &mut warnings),
            CppSection {
                tests: Some("ctest".into()),
                ..CppSection::default()
            }
            .apply(&mut cfg_tests, "a", &mut warnings),
        );

        assert!(warnings.is_empty());
        assert_eq!(applied, (true, true, true, true));
        assert_eq!(cfg_conf.configuration.as_deref(), Some("Release"));
        assert_eq!(cfg_lint.lint, Some(CppLintTool::ClangTidy));
        assert_eq!(cfg_typecheck.typecheck, Some(CppTypecheckTool::Clang));
        assert_eq!(cfg_tests.tests, Some(CppTestRunner::Ctest));
    }

    #[test]
    fn non_string_executable_skips_mapping_and_preserves_valid_sibling() {
        let toml = r#"
[cpp]
tests = "ctest"

[[cpp.test]]
sources = ["src/bad.cpp"]
target = "bad_unit"
executable = 5
names = ["Bad.Case"]

[[cpp.test]]
sources = ["src/good.cpp"]
target = "good_unit"
executable = "build/good_unit"
names = ["Good.Case"]
"#;

        let (cfg, warnings) = parse_project_toml(toml, ".hookah.toml");

        assert_eq!(cfg.test.len(), 1);
        assert_eq!(cfg.test[0].target, "good_unit");
        assert_eq!(cfg.test[0].names, vec!["Good.Case"]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("cpp.test.executable"));
    }

    #[test]
    fn safe_build_target_rejects_semicolons_spaces_slashes_and_generator_pseudo_targets() {
        let rejected = (
            is_safe_build_target("aaa;bbb"),
            is_safe_build_target("foo bar"),
            is_safe_build_target("help"),
            is_safe_build_target("HELP"),
            is_safe_build_target("edit_cache"),
            is_safe_build_target("rebuild_cache"),
            is_safe_build_target("list_install_components"),
            is_safe_build_target("install/local"),
            is_safe_build_target("ZERO_CHECK"),
            is_safe_build_target("RUN_TESTS"),
            is_safe_build_target("package"),
            is_safe_build_target("Nightly"),
        );

        assert_eq!(
            rejected,
            (
                false, false, false, false, false, false, false, false, false, false, false, false
            )
        );
    }

    #[test]
    fn safe_build_target_accepts_user_cmake_prefix_targets_and_rejects_housekeeping_rules() {
        assert!(is_safe_build_target("cmake_tests"));
        assert!(is_safe_build_target("cmake_plugin_unit"));
        assert!(!is_safe_build_target("cmake_check_build_system"));
        assert!(!is_safe_build_target("cmake_force"));
        assert!(!is_safe_build_target("CMakeFiles"));
    }
}
