//! Build clang-tidy invocations with a single effective configuration per translation unit.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hookah_application::ports::CheckRunner;
use hookah_domain::project::Project;
use hookah_domain::toolchain::{Arg, Specialization, SpecializedTool, Tool};

use crate::config::env::Host;
use crate::ecosystems::cpp::compilation::database::{
    CandidateEntry, CompilationDatabase, CompileEntry,
};
use crate::ecosystems::cpp::compilation::driver::{has_unsafe_flags, validate_sole_input};
use crate::ecosystems::cpp::compilation::headers::{ResolvedTarget, TidyProbeConfig};

use super::config::distinct_spelling_directories;
use super::semantic::{Groups, TranslationUnits, record_coverage};
use super::{
    CppCaches, EffectiveHeaderFilter, RequestTidyFailureCache, TargetAliasCache, TidyConfigLookup,
    TidyHeaderFilterMode, all_skipped, literal_tool, push_skipped,
    resolve_unique_effective_tidy_config,
};

pub(super) mod database;
use database::prepare_tidy_db;

pub(super) struct TidyGroup {
    pub(super) tu_path: PathBuf,
    pub(super) entry_dir: PathBuf,
    pub(super) entry: CompileEntry,
    pub(super) spellings: Vec<PathBuf>,
    pub(super) covered: Vec<String>,
    pub(super) header_filters: BTreeSet<String>,
    pub(super) uncertified_targets: Vec<String>,
}

pub(super) struct TidyServices<'a> {
    pub(super) caches: CppCaches<'a>,
    pub(super) probe_runner: Option<&'a dyn CheckRunner>,
}

pub(super) fn specialize_tidy(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    caches: CppCaches<'_>,
) -> Specialization {
    let services = TidyServices {
        caches,
        probe_runner: None,
    };
    specialize_tidy_with_services(project, host, tool, targets, &services)
}

pub(super) fn specialize_tidy_with_services(
    project: &Project,
    host: &Host,
    tool: &Tool,
    targets: &[String],
    services: &TidyServices<'_>,
) -> Specialization {
    if targets.is_empty() {
        return Specialization::default();
    }
    let units = match TranslationUnits::load(&project.root, host) {
        Ok(units) => units,
        Err(reason) => return all_skipped(targets, reason),
    };
    let local_tidy_failures = RequestTidyFailureCache::default();
    let request_tidy_failures = services
        .caches
        .request_tidy_failures
        .unwrap_or(&local_tidy_failures);
    let mut probe = units
        .probe(tool, services.caches)
        .with_tidy_config(TidyProbeConfig {
            tool,
            cache: services.caches.tidy_configs,
            request_failures: Some(request_tidy_failures),
        });
    if let Some(runner) = services.probe_runner {
        probe = probe.with_runner(runner);
    }
    let (groups, mut skipped) = units.group_targets(targets, &probe, |groups, target, resolved| {
        add_tidy_target(groups, &units.db, target, resolved)
    });

    let budget = probe.budget();
    let config_ctx = TidyConfigLookup {
        project_root: &project.root,
        tool,
        host,
        path_dirs: &units.path_dirs,
        tidy_configs: services.caches.tidy_configs,
        request_failures: Some(request_tidy_failures),
        budget: Some(&budget),
    };
    let mut commands = Vec::with_capacity(groups.len());
    for mut group in groups {
        match tidy_command(
            &mut group,
            &config_ctx,
            &units.db.location.build_dir,
            services.caches.aliases,
        ) {
            Ok(tool) => commands.push(SpecializedTool {
                tool,
                covered: group.covered,
            }),
            Err(reason) => {
                for target in group.covered {
                    push_skipped(&mut skipped, target, reason.clone());
                }
            }
        }
    }
    Specialization { commands, skipped }
}

fn add_tidy_target(
    groups: &mut Groups<TidyGroup>,
    db: &CompilationDatabase,
    target: &str,
    resolved: ResolvedTarget,
) -> Result<(), String> {
    let Some(CandidateEntry::Unique { entry, spellings }) =
        db.lookup_with_spellings(&resolved.tu_path)
    else {
        return Err(format!(
            "{target} has no unique entry in compile_commands.json"
        ));
    };
    if has_unsafe_flags(&entry.arguments) {
        return Err(format!(
            "{target} uses disallowed compiler flags in compile_commands.json"
        ));
    }
    if !validate_sole_input(&entry.directory, &entry.arguments, &resolved.tu_path) {
        return Err(format!(
            "{target} compile_commands.json command does not match a sole valid input"
        ));
    }
    let group = groups.for_tu(&resolved.tu_path, || {
        Ok(TidyGroup {
            tu_path: resolved.tu_path.clone(),
            entry_dir: entry.directory.clone(),
            entry: entry.clone(),
            spellings: spellings.to_vec(),
            covered: Vec::new(),
            header_filters: BTreeSet::new(),
            uncertified_targets: Vec::new(),
        })
    })?;
    record_coverage(
        &mut group.covered,
        &mut group.uncertified_targets,
        target,
        resolved.uncertified_probe,
    );
    if let Some(filter) = resolved.header_filter {
        group.header_filters.insert(filter);
    }
    Ok(())
}

fn tidy_command(
    group: &mut TidyGroup,
    ctx: &TidyConfigLookup<'_>,
    build_dir: &Path,
    aliases: Option<&TargetAliasCache>,
) -> Result<Tool, String> {
    let header_plan = resolve_tidy_header_plan(group, ctx)?;
    let (db_dir_arg, tu_arg, cwd) = prepare_tidy_db(ctx.project_root, build_dir, group)?;
    if let Some(cache) = aliases {
        cache.record(
            ctx.project_root,
            Path::new(&tu_arg),
            &group.covered,
            header_plan.filter_mode,
            std::mem::take(&mut group.uncertified_targets),
        );
    }
    let mut args = vec![Arg::Literal("-p".into()), Arg::Literal(db_dir_arg)];
    if let Some(filter_arg) = header_plan.header_filter_arg {
        args.push(Arg::Literal(format!("--header-filter={filter_arg}")));
    }
    args.push(Arg::Literal(tu_arg));
    Ok(literal_tool(ctx.tool, &cwd, args))
}

pub(super) struct TidyHeaderPlan {
    header_filter_arg: Option<String>,
    filter_mode: TidyHeaderFilterMode,
}

pub(super) fn resolve_tidy_header_plan(
    group: &TidyGroup,
    ctx: &TidyConfigLookup<'_>,
) -> Result<TidyHeaderPlan, String> {
    if group.header_filters.is_empty() {
        if distinct_spelling_directories(&group.entry, &group.spellings, ctx.project_root).len() > 1
        {
            let _ = resolve_unique_effective_tidy_config(&group.entry, &group.spellings, ctx)?;
        }
        return Ok(TidyHeaderPlan {
            header_filter_arg: None,
            filter_mode: TidyHeaderFilterMode::Passthrough,
        });
    }
    let effective = resolve_unique_effective_tidy_config(&group.entry, &group.spellings, ctx)?;
    match effective.header_filter {
        EffectiveHeaderFilter::All => Ok(TidyHeaderPlan {
            header_filter_arg: Some(".*".into()),
            filter_mode: TidyHeaderFilterMode::Passthrough,
        }),
        EffectiveHeaderFilter::Empty => Ok(TidyHeaderPlan {
            header_filter_arg: merge_header_filters(&group.header_filters),
            filter_mode: TidyHeaderFilterMode::OnlyCoveredAndTu,
        }),
        EffectiveHeaderFilter::Custom(user_regex) => {
            let mut filters = group.header_filters.clone();
            filters.insert(user_regex);
            Ok(TidyHeaderPlan {
                header_filter_arg: merge_header_filters(&filters),
                filter_mode: TidyHeaderFilterMode::Passthrough,
            })
        }
    }
}

pub(super) fn merge_header_filters(filters: &BTreeSet<String>) -> Option<String> {
    let items: Vec<&str> = filters.iter().map(String::as_str).collect();
    match items.as_slice() {
        [] => None,
        [single] => Some((*single).to_owned()),
        many => Some(format!("({})", many.join("|"))),
    }
}
