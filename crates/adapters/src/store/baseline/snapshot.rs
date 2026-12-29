use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use hookah_domain::slop::{FunctionKey, FunctionSnapshot, SlopSnapshot};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub(super) struct StoredSlopSnapshot {
    schema_version: String,
    rule_version: String,
    scope: String,
    policy: String,
    functions: Vec<StoredFunctionSnapshot>,
    ambiguous: BTreeSet<FunctionKey>,
    file_sloc: BTreeMap<PathBuf, u32>,
    incomplete_files: BTreeSet<PathBuf>,
    test_files: BTreeSet<PathBuf>,
    population_complete: bool,
}

#[derive(Serialize, Deserialize)]
struct StoredFunctionSnapshot {
    path: PathBuf,
    name: String,
    cc: u32,
    max_nesting: u32,
    sloc: u32,
    param_count: u32,
}

impl From<&SlopSnapshot> for StoredSlopSnapshot {
    fn from(snapshot: &SlopSnapshot) -> Self {
        Self {
            schema_version: snapshot.schema_version.clone(),
            rule_version: snapshot.rule_version.clone(),
            scope: snapshot.scope.clone(),
            policy: snapshot.policy.clone(),
            functions: snapshot
                .functions
                .iter()
                .map(|((path, name), metrics)| StoredFunctionSnapshot {
                    path: path.clone(),
                    name: name.clone(),
                    cc: metrics.cc,
                    max_nesting: metrics.max_nesting,
                    sloc: metrics.sloc,
                    param_count: metrics.param_count,
                })
                .collect(),
            ambiguous: snapshot.ambiguous.clone(),
            file_sloc: snapshot.file_sloc.clone(),
            incomplete_files: snapshot.incomplete_files.clone(),
            test_files: snapshot.test_files.clone(),
            population_complete: snapshot.population_complete,
        }
    }
}

impl From<StoredSlopSnapshot> for SlopSnapshot {
    fn from(stored: StoredSlopSnapshot) -> Self {
        Self {
            schema_version: stored.schema_version,
            rule_version: stored.rule_version,
            scope: stored.scope,
            policy: stored.policy,
            functions: stored
                .functions
                .into_iter()
                .map(|function| {
                    (
                        (function.path, function.name),
                        FunctionSnapshot {
                            cc: function.cc,
                            max_nesting: function.max_nesting,
                            sloc: function.sloc,
                            param_count: function.param_count,
                        },
                    )
                })
                .collect(),
            ambiguous: stored.ambiguous,
            file_sloc: stored.file_sloc,
            incomplete_files: stored.incomplete_files,
            test_files: stored.test_files,
            population_complete: stored.population_complete,
        }
    }
}

impl StoredSlopSnapshot {
    pub(super) fn is_consistent(&self) -> bool {
        let disjoint =
            self.file_sloc.keys().all(|path| {
                !self.incomplete_files.contains(path) && !self.test_files.contains(path)
            }) && self
                .incomplete_files
                .iter()
                .all(|path| !self.test_files.contains(path));
        if !disjoint {
            return false;
        }
        if !self
            .ambiguous
            .iter()
            .all(|(path, _)| self.file_sloc.contains_key(path))
        {
            return false;
        }
        let mut keys = BTreeSet::new();
        self.functions.iter().all(|entry| {
            let key = (entry.path.clone(), entry.name.clone());
            !entry.name.is_empty()
                && !entry.name.starts_with('<')
                && self.file_sloc.contains_key(&entry.path)
                && !self.ambiguous.contains(&key)
                && keys.insert(key)
        })
    }
}
