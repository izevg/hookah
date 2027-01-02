use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::output::normalize;
use crate::store::cache_dir::project_cache_dir;
use hookah_domain::toolchain::{Arg, Tool};

use super::TidyGroup;

const TIDY_TEMP_DIR_PREFIX: &str = "tidy-db-";

/// Removes any temporary normalized `compile_commands.json` directory created for `clang-tidy`
/// inside Hookah's project cache directory.
pub(crate) fn cleanup_tidy_db(project_root: &Path, tool: &Tool) {
    let Some(db_dir) = tidy_db_dir_from_args(&tool.command.args) else {
        return;
    };
    let Some(name) = db_dir.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if !name.starts_with(TIDY_TEMP_DIR_PREFIX) {
        return;
    }
    if let Ok(cache_dir) = project_cache_dir(project_root) {
        let cache_key = canonical_key(&cache_dir);
        let dir_key = canonical_key(&db_dir);
        if dir_key.starts_with(&cache_key) && dir_key != cache_key {
            let _ = fs::remove_dir_all(&db_dir);
        }
    }
}

pub(in super::super) fn tidy_db_dir_from_args(args: &[Arg]) -> Option<PathBuf> {
    for pair in args.windows(2) {
        if let [Arg::Literal(flag), Arg::Literal(dir)] = pair
            && flag == "-p"
        {
            return Some(PathBuf::from(dir));
        }
    }
    None
}

pub(super) fn prepare_tidy_db(
    project_root: &Path,
    original_build_dir: &Path,
    group: &TidyGroup,
) -> Result<(String, String, PathBuf), String> {
    if !group.entry.directory_was_relative {
        let cwd = if group.entry_dir.is_dir() {
            group.entry_dir.clone()
        } else {
            project_root.to_path_buf()
        };
        return Ok((
            original_build_dir.to_string_lossy().into_owned(),
            group.tu_path.to_string_lossy().into_owned(),
            cwd,
        ));
    }
    let canon_dir =
        dunce::canonicalize(&group.entry_dir).unwrap_or_else(|_| normalize(&group.entry_dir));
    // Preserve the chosen absolute lexical TU path instead of canonicalizing symlinks so
    // `clang-tidy` discovers `.clang-tidy` from the exact alias directory verified above.
    let lexical_file = normalize(&group.tu_path);
    let temp_dir = allocate_tidy_db_dir(project_root)?;
    let entry_json = serde_json::json!([{
        "directory": canon_dir.to_string_lossy(),
        "file": lexical_file.to_string_lossy(),
        "arguments": group.entry.arguments,
    }]);
    if let Err(err) = fs::write(
        temp_dir.join("compile_commands.json"),
        entry_json.to_string(),
    ) {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(format!(
            "cannot write normalized compile_commands.json: {err}"
        ));
    }
    let cwd = if canon_dir.is_dir() {
        canon_dir
    } else {
        project_root.to_path_buf()
    };
    Ok((
        temp_dir.to_string_lossy().into_owned(),
        lexical_file.to_string_lossy().into_owned(),
        cwd,
    ))
}

fn allocate_tidy_db_dir(project_root: &Path) -> Result<PathBuf, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let cache = project_cache_dir(project_root).map_err(|err| {
        format!("cannot normalize relative compile_commands.json in cache: {err}")
    })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = cache.join(format!(
        "{TIDY_TEMP_DIR_PREFIX}{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).map_err(|err| {
        format!(
            "cannot create tidy cache directory {}: {err}",
            dir.display()
        )
    })?;
    Ok(dir)
}
