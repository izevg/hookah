use std::borrow::Cow;

use super::{Args, scripts};

pub(super) fn powershell(command: &str, args: &Args<'_>, raw: &str, found: &mut dyn FnMut(&str)) {
    if command.starts_with('[') {
        scripts::writes("powershell", raw, found);
        return;
    }
    if !["Set-Content", "Add-Content", "Out-File", "sc", "ac"]
        .iter()
        .any(|name| command.eq_ignore_ascii_case(name))
    {
        return;
    }
    if args
        .iter()
        .any(|arg| arg.eq_ignore_ascii_case("-WhatIf") || arg.eq_ignore_ascii_case("-Stream"))
    {
        return;
    }
    content_paths(args, found);
}

fn content_paths(args: &Args<'_>, found: &mut dyn FnMut(&str)) {
    let mut args = args.iter().map(Cow::as_ref);
    let mut positional = None;
    let mut explicit = false;
    while let Some(arg) = args.next() {
        let (key, value) = arg
            .split_once(':')
            .map_or((arg, None), |(key, value)| (key, Some(value)));
        if ["-Path", "-LiteralPath", "-FilePath"]
            .iter()
            .any(|opt| key.eq_ignore_ascii_case(opt))
        {
            explicit = true;
            if let Some(path) = value.or_else(|| args.next()) {
                powershell_path(path, found);
            }
        } else if [
            "-Value",
            "-InputObject",
            "-Encoding",
            "-Width",
            "-Filter",
            "-Include",
            "-Exclude",
            "-Stream",
            "-ErrorAction",
            "-ErrorVariable",
        ]
        .iter()
        .any(|opt| key.eq_ignore_ascii_case(opt))
            && value.is_none()
        {
            args.next();
        } else if !arg.starts_with('-') && positional.is_none() {
            positional = Some(arg);
        }
    }
    if !explicit && let Some(path) = positional {
        powershell_path(path, found);
    }
}

fn powershell_path(path: &str, found: &mut dyn FnMut(&str)) {
    let path = path.trim_end_matches(',');
    if path.contains('\\') {
        found(&path.replace('\\', "/"));
    } else {
        found(path);
    }
}
