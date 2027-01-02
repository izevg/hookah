//! Resolve edit targets and group commands in first-seen translation unit order.

use std::collections::{BTreeMap, btree_map::Entry};
use std::path::{Path, PathBuf};

use hookah_domain::project::Project;
use hookah_domain::toolchain::{
    CommandSpec, SkippedTargets, Specialization, SpecializedTool, Tool,
};

use crate::config::cpp::CppConfig;
use crate::config::env::{self, Host};
use crate::ecosystems::cpp::compilation::database::{
    CompilationDatabase, LookupResult, canonical_key,
};
use crate::ecosystems::cpp::compilation::driver::{build_syntax_command, resolve_clang_driver};
use crate::ecosystems::cpp::compilation::headers::{
    HeaderProbeContext, ResolvedTarget, TargetResolution, resolve_target,
};
use crate::ecosystems::cpp::detect::{ValidatedDb, path_dirs_from_host, resolve_valid_database};

use super::{CppCaches, TidyHeaderFilterMode, all_skipped, push_skipped};

pub(super) struct TranslationUnits<'a> {
    root: &'a Path,
    pub(super) db: CompilationDatabase,
    pub(super) path_dirs: Vec<PathBuf>,
    cfg: CppConfig,
    host: &'a Host,
}

impl<'a> TranslationUnits<'a> {
    pub(super) fn load(root: &'a Path, host: &'a Host) -> Result<Self, String> {
        let (cfg, _) = env::resolve_cpp(root, host);
        let db = match resolve_valid_database(root, &cfg) {
            ValidatedDb::Ready(ready) => ready.1,
            ValidatedDb::Unavailable(reason) => return Err(reason),
        };
        Ok(Self {
            root,
            db,
            cfg,
            host,
            path_dirs: path_dirs_from_host(host),
        })
    }

    pub(super) fn probe<'b>(
        &'b self,
        tool: &'b Tool,
        caches: CppCaches<'b>,
    ) -> HeaderProbeContext<'b> {
        HeaderProbeContext::new(
            self.root,
            self.host,
            &self.path_dirs,
            &tool.command.env,
            tool.command.timeout,
            caches.probe_cache,
        )
        .with_request_cache(caches.request_probes)
        .with_request_budget(caches.request_budget)
    }

    pub(super) fn group_targets<G>(
        &self,
        targets: &[String],
        probe: &HeaderProbeContext<'_>,
        mut add: impl FnMut(&mut Groups<G>, &str, ResolvedTarget) -> Result<(), String>,
    ) -> (Vec<G>, Vec<SkippedTargets>) {
        let mut groups = Groups {
            ordered: Vec::new(),
            index: BTreeMap::new(),
        };
        let mut skipped = Vec::new();
        for target in targets {
            let result = match resolve_target(self.root, target, &self.cfg, &self.db, probe) {
                TargetResolution::Resolved(resolved) => add(&mut groups, target, resolved),
                TargetResolution::Uncovered(reason) | TargetResolution::Inconclusive(reason) => {
                    Err(reason)
                }
            };
            if let Err(reason) = result {
                push_skipped(&mut skipped, target.clone(), reason);
            }
        }
        (groups.ordered, skipped)
    }
}

pub(super) struct Groups<G> {
    ordered: Vec<G>,
    index: BTreeMap<PathBuf, usize>,
}

impl<G> Groups<G> {
    pub(super) fn for_tu(
        &mut self,
        path: &Path,
        create: impl FnOnce() -> Result<G, String>,
    ) -> Result<&mut G, String> {
        let idx = match self.index.entry(canonical_key(path)) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                let group = create()?;
                let idx = self.ordered.len();
                self.ordered.push(group);
                entry.insert(idx);
                idx
            }
        };
        Ok(&mut self.ordered[idx])
    }
}

pub(super) fn record_coverage(
    covered: &mut Vec<String>,
    uncertified: &mut Vec<String>,
    target: &str,
    partial: bool,
) {
    if !covered.iter().any(|path| path == target) {
        covered.push(target.to_owned());
    }
    if partial && !uncertified.iter().any(|path| path == target) {
        uncertified.push(target.to_owned());
    }
}

struct ClangGroup {
    tu_path: PathBuf,
    cmd: CommandSpec,
    covered: Vec<String>,
    uncertified_targets: Vec<String>,
}

fn clang_group(
    units: &TranslationUnits<'_>,
    tool: &Tool,
    target: &str,
    tu: &Path,
) -> Result<ClangGroup, String> {
    let LookupResult::Unique(entry) = units.db.lookup(tu) else {
        return Err(format!(
            "{target} has no unique entry in compile_commands.json"
        ));
    };
    let program = entry
        .arguments
        .first()
        .and_then(|prog| resolve_clang_driver(prog, &entry.directory, &units.path_dirs))
        .ok_or_else(|| {
            format!("{target} has no available Clang driver for compile_commands.json entry")
        })?;
    let cmd = build_syntax_command(entry, tu, &program, tool.command.timeout).ok_or_else(|| {
        format!("{target} compile_commands.json command cannot be safely replayed with clang")
    })?;
    Ok(ClangGroup {
        tu_path: tu.to_path_buf(),
        cmd: cmd.with_env(tool.command.env.clone()),
        covered: Vec::new(),
        uncertified_targets: Vec::new(),
    })
}

pub(super) fn specialize_clang(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    caches: CppCaches<'_>,
) -> Specialization {
    if targets.is_empty() {
        return Specialization::default();
    }
    let units = match TranslationUnits::load(&project.root, host) {
        Ok(units) => units,
        Err(reason) => return all_skipped(targets, reason),
    };
    let probe = units.probe(tool, caches);
    let (groups, skipped) = units.group_targets(targets, &probe, |groups, target, resolved| {
        let group = groups.for_tu(&resolved.tu_path, || {
            clang_group(&units, tool, target, &resolved.tu_path)
        })?;
        record_coverage(
            &mut group.covered,
            &mut group.uncertified_targets,
            target,
            resolved.uncertified_probe,
        );
        Ok(())
    });

    let commands = groups
        .into_iter()
        .map(|group| {
            if let Some(cache) = caches.aliases {
                cache.record(
                    &project.root,
                    &group.tu_path,
                    &group.covered,
                    TidyHeaderFilterMode::Passthrough,
                    group.uncertified_targets,
                );
            }
            SpecializedTool {
                tool: Tool {
                    name: tool.name.clone(),
                    kind: tool.kind,
                    command: group.cmd,
                },
                covered: group.covered,
            }
        })
        .collect();

    Specialization { commands, skipped }
}
