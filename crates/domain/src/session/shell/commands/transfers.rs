use std::borrow::Cow;

use super::{Args, operands, option_values, short_flags, tokens, wrapper_args};

pub(super) fn targets(
    command: &str,
    args: &Args<'_>,
    segment: &tokens::Segment<'_>,
    pipe: Option<&str>,
    found: &mut dyn FnMut(&str),
) -> bool {
    match command {
        "tee" | "sponge" => operands(args, &[], &[]).into_iter().for_each(found),
        "cp" | "mv" | "install" | "rsync" => copy(command, args, found),
        "dd" => args
            .iter()
            .filter_map(|arg| arg.strip_prefix("of="))
            .for_each(found),
        "curl" | "wget" => download(args, command, found),
        "truncate" => operands(args, &["-s", "--size", "-r", "--reference"], &['s', 'r'])
            .into_iter()
            .for_each(found),
        "patch" => patch(args, segment, pipe, found),
        "git" => git_patch(args, segment, pipe, found),
        _ => return false,
    }
    true
}

struct DownloadOptions {
    output: &'static str,
    short: char,
    valueless_short: &'static [char],
    takes_value: &'static [&'static str],
}

fn download_options(command: &str) -> DownloadOptions {
    let (output, short, valueless_short, takes_value): (_, _, &[_], &[_]) = if command == "curl" {
        (
            "--output",
            'o',
            &['s', 'S', 'L', 'f', 'k', 'v', 'g'],
            &[
                "-H",
                "--header",
                "-d",
                "--data",
                "--data-raw",
                "--data-binary",
                "-F",
                "--form",
                "-X",
                "--request",
                "-u",
                "--user",
                "-A",
                "--user-agent",
                "-b",
                "--cookie",
                "-e",
                "--referer",
                "-w",
                "--write-out",
                "--url",
                "-x",
                "--proxy",
                "-T",
                "--upload-file",
                "-K",
                "--config",
                "--output-dir",
                "--stderr",
            ],
        )
    } else {
        (
            "--output-document",
            'O',
            &['q', 'v', 'c', 'N'],
            &[
                "-o",
                "--output-file",
                "-a",
                "--append-output",
                "--header",
                "--post-data",
                "--post-file",
                "--body-data",
                "--body-file",
                "-P",
                "--directory-prefix",
                "-i",
                "--input-file",
                "-U",
                "--user-agent",
                "--user",
                "--password",
            ],
        )
    };
    DownloadOptions {
        output,
        short,
        valueless_short,
        takes_value,
    }
}

fn download(args: &Args<'_>, command: &str, found: &mut dyn FnMut(&str)) {
    let options = download_options(command);
    let mut args = args.iter().map(Cow::as_ref);
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if options.takes_value.contains(&arg) {
            args.next();
        } else if let Some(path) = download_output(arg, &options) {
            path.or_else(|| args.next())
                .into_iter()
                .for_each(&mut *found);
        }
    }
}

fn download_output<'a>(arg: &'a str, options: &DownloadOptions) -> Option<Option<&'a str>> {
    if arg == options.output {
        return Some(None);
    }
    if let Some(value) = arg
        .strip_prefix(options.output)
        .and_then(|text| text.strip_prefix('='))
    {
        return Some(Some(value));
    }
    // Skip only known valueless options before a combined output flag.
    let value = short_flags(arg)?
        .trim_start_matches(options.valueless_short)
        .strip_prefix(options.short)?;
    Some((!value.is_empty()).then_some(value))
}

fn copy(command: &str, args: &Args<'_>, found: &mut dyn FnMut(&str)) {
    if command == "rsync" && rsync_dry_run(args) {
        return;
    }
    let (explicit_dir, paths) = copy_operands(command, args);
    let destination = explicit_dir
        .map(|dir| (dir, paths.as_slice()))
        .or_else(|| paths.split_last().map(|(&dest, sources)| (dest, sources)));
    let Some((destination, sources)) = destination else {
        return;
    };
    if sources.is_empty()
        || destination.contains("://")
        || command == "rsync" && rsync_remote(destination)
    {
        return;
    }
    if explicit_dir.is_some() || copy_directory(destination, sources.len()) {
        let directory = destination.trim_end_matches(['/', '\\']);
        for base in sources.iter().filter_map(|source| {
            source
                .rsplit(['/', '\\'])
                .next()
                .filter(|base| !base.is_empty())
        }) {
            found(&format!("{directory}/{base}"));
        }
    } else {
        found(destination);
    }
}

fn rsync_dry_run(args: &Args<'_>) -> bool {
    args.iter()
        .any(|arg| arg == "--dry-run" || short_flags(arg).is_some_and(|flags| flags.contains('n')))
}

fn copy_directory(destination: &str, sources: usize) -> bool {
    destination.ends_with(['/', '\\']) || matches!(destination, "." | "..") || sources > 1
}

fn copy_operands<'a>(command: &str, args: &'a Args<'_>) -> (Option<&'a str>, Vec<&'a str>) {
    let value_options = copy_value_options(command);
    let mut explicit_dir = None;
    let mut paths = Vec::new();
    let mut args = args.iter().map(Cow::as_ref);
    while let Some(arg) = args.next() {
        match arg {
            "--" => {
                paths.extend(args);
                break;
            }
            "-t" | "--target-directory" => explicit_dir = args.next(),
            _ if value_options.contains(&arg) => {
                args.next();
            }
            _ if let Some(dir) = target_directory(command, arg) => explicit_dir = Some(dir),
            _ if !arg.starts_with('-') => paths.push(arg),
            _ => {}
        }
    }
    (explicit_dir, paths)
}

fn copy_value_options(command: &str) -> &'static [&'static str] {
    match command {
        "install" => &["-m", "--mode", "-o", "--owner", "-g", "--group"],
        "rsync" => &[
            "-e",
            "--rsh",
            "--exclude",
            "--include",
            "--filter",
            "--files-from",
        ],
        _ => &[],
    }
}

fn target_directory<'a>(command: &str, arg: &'a str) -> Option<&'a str> {
    if let Some(dir) = arg.strip_prefix("--target-directory=") {
        return Some(dir);
    }
    (command != "rsync").then_some(())?;
    short_flags(arg)?.strip_prefix('t')
}

fn rsync_remote(path: &str) -> bool {
    rsync_remote_for_platform(path, cfg!(windows))
}

fn rsync_remote_for_platform(path: &str, windows: bool) -> bool {
    let Some((host, _)) = path.split_once(':') else {
        return false;
    };
    !host.contains('/') && !(windows && host.len() == 1)
}

pub(super) fn patch(
    args: &Args<'_>,
    segment: &tokens::Segment<'_>,
    pipe: Option<&str>,
    found: &mut dyn FnMut(&str),
) {
    if args
        .iter()
        .any(|arg| matches!(arg.as_ref(), "--dry-run" | "--check" | "-C"))
    {
        return;
    }
    let files = operands(
        args,
        &[
            "-d",
            "--directory",
            "-i",
            "--input",
            "-o",
            "--output",
            "-p",
            "--strip",
        ],
        &['d', 'i', 'o', 'p'],
    );
    let mut output = false;
    option_values(args, &["--output"], Some('o'), &mut |path| {
        found(path);
        output = true;
    });
    if !output {
        if let Some(path) = files.first() {
            found(path);
        } else {
            patch_text(segment, pipe, found);
        }
    }
}

pub(super) fn git_patch(
    args: &Args<'_>,
    segment: &tokens::Segment<'_>,
    pipe: Option<&str>,
    found: &mut dyn FnMut(&str),
) {
    let args = wrapper_args(
        args,
        &["-C", "-c", "--git-dir", "--work-tree", "--config-env"],
    );
    if !matches!(args.first().map(Cow::as_ref), Some("apply")) {
        return;
    }
    let args = &args[1..];
    let mutating = args.iter().any(|arg| arg == "--apply")
        || !args.iter().any(|arg| {
            matches!(
                arg.as_ref(),
                "--check" | "--stat" | "--numstat" | "--summary"
            )
        });
    if mutating && !args.iter().any(|arg| arg == "--cached") {
        patch_text(segment, pipe, found);
    }
}

fn patch_text(segment: &tokens::Segment<'_>, pipe: Option<&str>, found: &mut dyn FnMut(&str)) {
    if let Some(text) = segment.stdin(pipe) {
        for line in text.lines() {
            if let Some(path) = line.trim_start_matches('\t').strip_prefix("+++ ") {
                let path = path.split('\t').next().unwrap_or(path).trim_end();
                let path = path.trim_matches('"');
                found(path.strip_prefix("b/").unwrap_or(path));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_download(command: &str, args: &[&str]) -> Vec<String> {
        let args: Vec<_> = args.iter().copied().map(Cow::Borrowed).collect();
        let mut found = Vec::new();
        download(&args, command, &mut |path| found.push(path.to_owned()));
        found
    }

    fn run_copy(command: &str, args: &[&str]) -> Vec<String> {
        let args: Vec<_> = args.iter().copied().map(Cow::Borrowed).collect();
        let mut found = Vec::new();
        copy(command, &args, &mut |path| found.push(path.to_owned()));
        found
    }

    fn run_git_patch(args: &[&str], stdin: &str) -> Vec<String> {
        let args: Vec<_> = args.iter().copied().map(Cow::Borrowed).collect();
        let segment = tokens::Segment::default();
        let mut found = Vec::new();
        git_patch(&args, &segment, Some(stdin), &mut |path| {
            found.push(path.to_owned())
        });
        found
    }

    #[test]
    fn download_strips_command_specific_short_flags() {
        assert_eq!(
            run_download("curl", &["-sLo", "a.rs", "https://example.invalid/x"]),
            ["a.rs"]
        );
        assert_eq!(
            run_download("wget", &["-qO", "a.rs", "https://example.invalid/x"]),
            ["a.rs"]
        );
    }

    #[test]
    fn copy_handles_double_dash_command_options_and_target_directories() {
        assert_eq!(
            run_copy("cp", &["--", "-src.txt", "-dest.rs"]),
            ["-dest.rs"]
        );
        assert_eq!(run_copy("rsync", &["-o", "src.txt", "a.rs"]), ["a.rs"]);
        assert_eq!(
            run_copy("rsync", &["-e", "ssh", "src.txt", "a.rs"]),
            ["a.rs"]
        );
        assert_eq!(run_copy("cp", &["-e", "src.txt", "a.rs"]), ["a.rs"]);
        assert_eq!(
            run_copy("cp", &["--target-directory=out", "src/a.rs"]),
            ["out/a.rs"]
        );
        assert_eq!(run_copy("cp", &["-tout", "src/a.rs"]), ["out/a.rs"]);
        assert_eq!(run_copy("rsync", &["-tv", "src.txt", "a.rs"]), ["a.rs"]);
    }

    #[test]
    fn copy_skips_missing_sources_urls_and_rsync_remotes_and_expands_directories() {
        assert!(run_copy("cp", &["a.rs"]).is_empty());
        assert!(run_copy("cp", &["a.rs", "https://example.invalid/b.rs"]).is_empty());
        assert!(run_copy("rsync", &["src.txt", "host:a.rs"]).is_empty());
        assert_eq!(run_copy("cp", &["src.txt", "host:a.rs"]), ["host:a.rs"]);
        assert_eq!(run_copy("cp", &["src/a.rs", "."]), ["./a.rs"]);
        assert_eq!(run_copy("cp", &["src/a.rs", ".."]), ["../a.rs"]);
        assert_eq!(
            run_copy("cp", &["src/a.rs", "src/b.rs", "out"]),
            ["out/a.rs", "out/b.rs"]
        );
    }

    #[test]
    fn rsync_remote_distinguishes_unix_hosts_paths_and_windows_drives() {
        assert!(rsync_remote_for_platform("host:a.rs", false));
        assert!(rsync_remote_for_platform("host:a.rs", true));
        assert!(rsync_remote_for_platform("a:b.rs", false));
        assert!(!rsync_remote_for_platform("C:a.rs", true));
        assert!(!rsync_remote_for_platform("dir/a:b.rs", false));
        assert!(!rsync_remote_for_platform("a.rs", false));
    }

    #[test]
    fn git_patch_skips_cached_and_applies_with_non_cached_flags() {
        let patch = "--- a/a.rs\n+++ b/a.rs\n";
        assert!(run_git_patch(&["apply", "--cached"], patch).is_empty());
        assert_eq!(run_git_patch(&["apply", "-p1"], patch), ["a.rs"]);
    }
}
