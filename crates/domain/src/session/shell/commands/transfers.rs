use std::borrow::Cow;

use super::{Args, operands, option_values, short_flags, tokens, wrapper_args};

pub(super) fn download(args: &Args<'_>, command: &str, found: &mut dyn FnMut(&str)) {
    let (output, short, value_options): (&str, char, &[&str]) = if command == "curl" {
        (
            "--output",
            'o',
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
    let mut args = args.iter().map(Cow::as_ref);
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if value_options.contains(&arg) {
            args.next();
        } else if arg == output {
            args.next().into_iter().for_each(&mut *found);
        } else if let Some(path) = arg
            .strip_prefix(output)
            .and_then(|text| text.strip_prefix('='))
        {
            found(path);
        } else if let Some(flags) = short_flags(arg) {
            // Only skip known valueless options before a combined output flag.
            let flags = flags.trim_start_matches(if command == "curl" {
                &['s', 'S', 'L', 'f', 'k', 'v', 'g'][..]
            } else {
                &['q', 'v', 'c', 'N'][..]
            });
            if let Some(path) = flags.strip_prefix(short) {
                if path.is_empty() {
                    args.next().into_iter().for_each(&mut *found);
                } else {
                    found(path);
                }
            }
        }
    }
}

pub(super) fn copy(command: &str, args: &Args<'_>, found: &mut dyn FnMut(&str)) {
    if command == "rsync"
        && args.iter().any(|arg| {
            arg == "--dry-run" || short_flags(arg).is_some_and(|flags| flags.contains('n'))
        })
    {
        return;
    }
    let mut explicit_dir = None;
    // Keep the borrowed directory value by parsing the options and operands together.
    let mut paths = Vec::new();
    let mut args = args.iter().map(Cow::as_ref);
    while let Some(arg) = args.next() {
        match arg {
            "--" => {
                paths.extend(args);
                break;
            }
            "-t" | "--target-directory" => explicit_dir = args.next(),
            "-m" | "--mode" | "-o" | "--owner" | "-g" | "--group" if command == "install" => {
                args.next();
            }
            "-e" | "--rsh" | "--exclude" | "--include" | "--filter" | "--files-from"
                if command == "rsync" =>
            {
                args.next();
            }
            _ if arg.starts_with("--target-directory=") => {
                explicit_dir = arg.split_once('=').map(|(_, dir)| dir)
            }
            _ if command != "rsync"
                && short_flags(arg).is_some_and(|flags| flags.starts_with('t')) =>
            {
                explicit_dir = arg.get(2..);
            }
            _ if !arg.starts_with('-') => paths.push(arg),
            _ => {}
        }
    }
    let (destination, sources) = match explicit_dir {
        Some(dir) => (dir, paths.as_slice()),
        None => {
            let Some((&dest, sources)) = paths.split_last() else {
                return;
            };
            (dest, sources)
        }
    };
    if sources.is_empty()
        || destination.contains("://")
        || command == "rsync" && rsync_remote(destination)
    {
        return;
    }
    if explicit_dir.is_some()
        || destination.ends_with(['/', '\\'])
        || matches!(destination, "." | "..")
        || sources.len() > 1
    {
        for source in sources {
            if let Some(base) = source
                .rsplit(['/', '\\'])
                .next()
                .filter(|base| !base.is_empty())
            {
                let destination = destination.trim_end_matches(['/', '\\']);
                found(&format!("{destination}/{base}"));
            }
        }
    } else {
        found(destination);
    }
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
