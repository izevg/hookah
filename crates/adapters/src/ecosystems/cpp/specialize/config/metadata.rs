//! Decode clang-tidy dumps strictly and read project metadata on a best-effort basis.

use std::fs;
use std::path::Path;

use super::yaml::{
    content_lines, list_item, parse_yaml_list_header, parse_yaml_scalar,
    parse_yaml_scalar_allow_empty, split_yaml_flow_entries,
};
use super::{EffectiveHeaderFilter, EffectiveTidyConfig};

#[derive(Clone, Copy)]
enum TidyListField {
    ExtraArgsBefore,
    ExtraArgs,
}

pub(in super::super) fn parse_dumped_tidy_config(stdout: &str) -> Option<EffectiveTidyConfig> {
    let mut header_filter: Option<EffectiveHeaderFilter> = None;
    let mut extra_args_before: Vec<String> = Vec::new();
    let mut extra_args: Vec<String> = Vec::new();
    let mut active_list: Option<TidyListField> = None;
    for (indent, trimmed) in content_lines(stdout) {
        if indent == 0 {
            active_list = None;
            if let Some(rest) = trimmed.strip_prefix("HeaderFilterRegex:") {
                header_filter = Some(classify_header_filter(parse_yaml_scalar_allow_empty(rest)?));
            } else if let Some(rest) = trimmed.strip_prefix("ExtraArgsBefore:") {
                active_list = (!parse_yaml_list_header(rest, &mut extra_args_before)?)
                    .then_some(TidyListField::ExtraArgsBefore);
            } else if let Some(rest) = trimmed.strip_prefix("ExtraArgs:") {
                active_list = (!parse_yaml_list_header(rest, &mut extra_args)?)
                    .then_some(TidyListField::ExtraArgs);
            }
        } else if let Some(field) = active_list {
            let val = list_item(trimmed)?;
            match field {
                TidyListField::ExtraArgsBefore => extra_args_before.push(val),
                TidyListField::ExtraArgs => extra_args.push(val),
            }
        }
    }

    Some(EffectiveTidyConfig {
        header_filter: header_filter?,
        extra_args_before,
        extra_args,
        raw_fingerprint: Some(stdout.trim().to_owned()),
    })
}

fn classify_header_filter(value: String) -> EffectiveHeaderFilter {
    if value.is_empty() {
        EffectiveHeaderFilter::Empty
    } else if value == ".*" {
        EffectiveHeaderFilter::All
    } else {
        EffectiveHeaderFilter::Custom(value)
    }
}

pub(super) fn read_project_tidy_config_fallback(
    project_root: &Path,
    tu_path: &Path,
) -> Result<EffectiveTidyConfig, String> {
    let mut chain = Vec::new();
    'ancestors: for current in tu_path.parent().unwrap_or(project_root).ancestors() {
        for name in [".clang-tidy", "_clang-tidy"] {
            let cfg_path = current.join(name);
            if cfg_path.is_file()
                && let Ok(text) = fs::read_to_string(&cfg_path)
            {
                let meta = parse_clang_tidy_meta(&text);
                let inherit = meta.inherit_parent;
                chain.push(meta);
                if !inherit {
                    break 'ancestors;
                }
                break;
            }
        }
    }
    let mut header_filter = EffectiveHeaderFilter::Empty;
    let mut extra_args_before = Vec::new();
    let mut extra_args = Vec::new();
    for meta in chain.into_iter().rev() {
        if let Some(value) = meta.header_filter {
            header_filter = classify_header_filter(value);
        }
        extra_args_before.extend(meta.extra_args_before);
        extra_args.extend(meta.extra_args);
    }
    Ok(EffectiveTidyConfig {
        header_filter,
        extra_args_before,
        extra_args,
        raw_fingerprint: None,
    })
}

pub(in super::super) struct ClangTidyMeta {
    pub(in super::super) header_filter: Option<String>,
    pub(in super::super) extra_args_before: Vec<String>,
    pub(in super::super) extra_args: Vec<String>,
    pub(in super::super) inherit_parent: bool,
}

#[cfg(test)]
pub(in super::super) fn read_project_header_filter(
    project_root: &Path,
    tu_path: &Path,
) -> Option<String> {
    match read_project_tidy_config_fallback(project_root, tu_path)
        .ok()?
        .header_filter
    {
        EffectiveHeaderFilter::Empty => None,
        EffectiveHeaderFilter::All => Some(".*".into()),
        EffectiveHeaderFilter::Custom(value) => Some(value),
    }
}

pub(in super::super) fn parse_clang_tidy_meta(yaml: &str) -> ClangTidyMeta {
    let mut meta = ClangTidyMeta {
        header_filter: None,
        extra_args_before: Vec::new(),
        extra_args: Vec::new(),
        inherit_parent: false,
    };
    let trimmed_doc = yaml.trim();
    if let Some(flow) = trimmed_doc
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
    {
        parse_flow_mapping_meta(flow, &mut meta);
        return meta;
    }
    let min_indent = content_lines(yaml)
        .map(|(indent, _)| indent)
        .min()
        .unwrap_or(0);
    let mut active_list = None;
    for (indent, trimmed) in content_lines(yaml) {
        if indent == min_indent {
            active_list = apply_tidy_key_value(trimmed, &mut meta);
        } else if let Some(field) = active_list
            && let Some(val) = list_item(trimmed)
        {
            match field {
                TidyListField::ExtraArgsBefore => meta.extra_args_before.push(val),
                TidyListField::ExtraArgs => meta.extra_args.push(val),
            }
        }
    }
    meta
}

fn parse_flow_mapping_meta(flow: &str, meta: &mut ClangTidyMeta) {
    for entry in split_yaml_flow_entries(flow) {
        let _ = apply_tidy_key_value(entry.trim(), meta);
    }
}

fn apply_tidy_key_value(entry: &str, meta: &mut ClangTidyMeta) -> Option<TidyListField> {
    if let Some(rest) = entry.strip_prefix("HeaderFilterRegex:") {
        meta.header_filter = parse_yaml_scalar(rest);
    } else if let Some(rest) = entry.strip_prefix("InheritParentConfig:") {
        meta.inherit_parent =
            parse_yaml_scalar(rest).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    } else if let Some(rest) = entry.strip_prefix("ExtraArgsBefore:") {
        if parse_yaml_list_header(rest, &mut meta.extra_args_before) == Some(false) {
            return Some(TidyListField::ExtraArgsBefore);
        }
    } else if let Some(rest) = entry.strip_prefix("ExtraArgs:")
        && parse_yaml_list_header(rest, &mut meta.extra_args) == Some(false)
    {
        return Some(TidyListField::ExtraArgs);
    }
    None
}
