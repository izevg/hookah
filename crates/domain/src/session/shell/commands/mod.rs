mod editors;
mod powershell;
mod transfers;

use std::borrow::Cow;

use super::{scripts, tokens};
use editors::{editor, in_place};
use powershell::powershell;
use transfers::{copy, download, git_patch, patch};

type Args<'a> = [Cow<'a, str>];

const MAX_SHELL_DEPTH: usize = 16;

pub(super) fn detect(command: &str, depth: usize, found: &mut dyn FnMut(&str)) {
    if depth >= MAX_SHELL_DEPTH {
        return;
    }
    let mut pipe = None;
    tokens::scan(command, |segment| {
        if segment.outputs.is_empty() {
            command_targets(&segment, pipe.as_deref(), depth, found);
        } else {
            with_redirections(&segment, pipe.as_deref(), depth, found);
        }
        pipe = pipeline_output(&segment, pipe.as_deref());
    });
}

fn with_redirections(
    segment: &tokens::Segment<'_>,
    pipe: Option<&str>,
    depth: usize,
    found: &mut dyn FnMut(&str),
) {
    let mut targets: Vec<_> = segment
        .outputs
        .iter()
        .map(|(position, path)| (2 * position, path.to_string()))
        .collect();
    command_targets(segment, pipe, depth, &mut |path| {
        let address = path.as_ptr().addr();
        let position = segment.words.iter().position(|word| {
            let start = word.as_ptr().addr();
            (start..start + word.len()).contains(&address)
        });
        targets.push((
            position.map_or(usize::MAX, |at| 2 * at + 1),
            path.to_owned(),
        ));
    });
    targets.sort_by_key(|(position, _)| *position);
    targets.iter().for_each(|(_, path)| found(path));
}

fn command_targets(
    segment: &tokens::Segment<'_>,
    pipe: Option<&str>,
    depth: usize,
    found: &mut dyn FnMut(&str),
) {
    let Some((command, args)) = unwrap_command(&segment.words) else {
        return;
    };
    match command {
        "sh" | "bash" | "zsh" | "dash" | "pwsh" | "powershell" => {
            if let Some(script) = shell_script(command, args, segment.stdin(pipe)) {
                detect(script, depth + 1, found);
            }
        }
        "tee" | "sponge" => operands(args, &[], &[]).into_iter().for_each(found),
        "sed" | "perl" | "ruby" | "awk" | "gawk" => {
            in_place(command, args, found);
            if command == "ruby" {
                interpreter(command, args, segment.stdin(pipe), found);
            }
        }
        "sd" if !args
            .iter()
            .any(|arg| matches!(arg.as_ref(), "--preview" | "-p")) =>
        {
            operands(args, &["-f", "--flags"], &['f'])
                .into_iter()
                .skip(2)
                .for_each(found);
        }
        "ruplacer"
            if args
                .iter()
                .take_while(|arg| *arg != "--")
                .any(|arg| arg == "--go") =>
        {
            operands(args, &["-t", "--type", "--type-not"], &['t'])
                .into_iter()
                .skip(2)
                .for_each(found);
        }
        "fastmod" => {
            operands(
                args,
                &[
                    "-d",
                    "--dir",
                    "--directory",
                    "--extensions",
                    "-g",
                    "--glob",
                    "--iglob",
                    "--include",
                    "--exclude",
                    "--threads",
                ],
                &['d', 'g'],
            )
            .into_iter()
            .skip(2)
            .for_each(found);
        }
        "comby"
            if args
                .iter()
                .any(|arg| matches!(arg.as_ref(), "-in-place" | "-i"))
                && !args
                    .iter()
                    .any(|arg| matches!(arg.as_ref(), "-match-only" | "-stdin")) =>
        {
            operands(args, &["-matcher", "-directory", "-rule", "-exclude"], &[])
                .into_iter()
                .skip(2)
                .for_each(found);
        }
        "ast-grep" | "sg"
            if args
                .iter()
                .any(|arg| matches!(arg.as_ref(), "-U" | "--update-all")) =>
        {
            operands(
                args,
                &[
                    "-p",
                    "--pattern",
                    "-r",
                    "--rewrite",
                    "-c",
                    "--config",
                    "-l",
                    "--lang",
                    "-g",
                    "--globs",
                    "--rule",
                    "--inline-rules",
                    "--selector",
                ],
                &['p', 'r', 'c', 'l', 'g'],
            )
            .into_iter()
            .for_each(found);
        }
        "ed" | "ex" | "vim" | "nvim" => editor(command, args, segment.stdin(pipe), found),
        "python" | "python2" | "python3" | "node" | "bun" | "deno" | "php" => {
            interpreter(command, args, segment.stdin(pipe), found);
        }
        python if python.starts_with("python3.") => {
            interpreter("python3", args, segment.stdin(pipe), found);
        }
        "cp" | "mv" | "install" | "rsync" => copy(command, args, found),
        "dd" => args
            .iter()
            .filter_map(|arg| arg.strip_prefix("of="))
            .for_each(found),
        "curl" => download(args, "curl", found),
        "wget" => download(args, "wget", found),
        "truncate" => operands(args, &["-s", "--size", "-r", "--reference"], &['s', 'r'])
            .into_iter()
            .for_each(found),
        "patch" => patch(args, segment, pipe, found),
        "git" => git_patch(args, segment, pipe, found),
        other => powershell(other, args, segment.text, found),
    }
}

fn pipeline_output(segment: &tokens::Segment<'_>, pipe: Option<&str>) -> Option<String> {
    if !segment.pipe || !segment.outputs.is_empty() {
        return None;
    }
    let (command, args) = unwrap_command(&segment.words)?;
    match (command, args) {
        ("cat", []) => segment.stdin(pipe).map(str::to_owned),
        ("printf", [format, values @ ..]) if matches!(format.as_ref(), "%s" | "%s\\n") => {
            let separator = if format == "%s" { "" } else { "\n" };
            Some(values.join(separator))
        }
        ("printf", [format]) => printf_literal(format),
        ("echo", [body]) => Some(body.to_string()),
        _ => None,
    }
}

fn printf_literal(format: &str) -> Option<String> {
    let mut body = String::with_capacity(format.len());
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next()? {
                'n' => body.push('\n'),
                't' => body.push('\t'),
                'r' => body.push('\r'),
                '\\' => body.push('\\'),
                _ => return None,
            },
            '%' => match chars.next()? {
                '%' => body.push('%'),
                _ => return None,
            },
            ch => body.push(ch),
        }
    }
    Some(body)
}

fn unwrap_command<'a>(mut words: &'a Args<'a>) -> Option<(&'a str, &'a Args<'a>)> {
    while let Some((head, tail)) = words.split_first() {
        // Static PowerShell calls can carry the opening argument in the same shell word.
        if head.starts_with('[') {
            return Some((head, tail));
        }
        let name = head.rsplit(['/', '\\']).next()?;
        let name = name.strip_suffix(".exe").unwrap_or(name);
        words = match name {
            "env" => wrapper_args(tail, &["-u", "--unset", "-C", "--chdir"]),
            "sudo" => wrapper_args(
                tail,
                &["-u", "--user", "-g", "--group", "-C", "-D", "-R", "-p"],
            ),
            "nice" => wrapper_args(tail, &["-n", "--adjustment"]),
            "time" => wrapper_args(tail, &["-f", "--format", "-o", "--output"]),
            "command" if tail.iter().any(|arg| matches!(arg.as_ref(), "-v" | "-V")) => return None,
            "command" | "nohup" => wrapper_args(tail, &[]),
            "{" | "!" | "if" | "then" | "do" | "else" | "elif" => tail,
            "uv" if tail.first().is_some_and(|word| word == "run") => {
                let rest = wrapper_args(
                    &tail[1..],
                    &["--project", "--directory", "--with", "--python", "-p"],
                );
                if !rest.first().is_some_and(|word| {
                    word.rsplit(['/', '\\'])
                        .next()
                        .is_some_and(|word| word.starts_with("python"))
                }) {
                    return None;
                }
                rest
            }
            _ if assignment(head) => tail,
            _ => return Some((name, tail)),
        };
    }
    None
}

fn assignment(word: &str) -> bool {
    let Some((key, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = key.bytes();
    chars
        .next()
        .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
        && chars.all(|b| b == b'_' || b.is_ascii_alphanumeric())
}

fn wrapper_args<'a>(mut args: &'a Args<'_>, takes_value: &[&str]) -> &'a Args<'a> {
    while let Some((head, tail)) = args.split_first() {
        if !head.starts_with('-') {
            break;
        }
        if head == "--" {
            return tail;
        }
        args = if takes_value.contains(&head.as_ref()) {
            tail.get(1..).unwrap_or_default()
        } else {
            tail
        };
    }
    args
}

fn shell_script<'a>(command: &str, args: &'a Args<'_>, stdin: Option<&'a str>) -> Option<&'a str> {
    if matches!(command, "pwsh" | "powershell") {
        let index = args.iter().position(|arg| {
            arg.eq_ignore_ascii_case("-command")
                || arg.eq_ignore_ascii_case("-c")
                || arg == "--command"
        })?;
        return args.get(index + 1).map(Cow::as_ref);
    }

    let mut command_string = false;
    let mut read_stdin = false;
    let mut args = args.iter().map(Cow::as_ref).peekable();
    while let Some(option) = args.next_if(|arg| arg.starts_with(['-', '+'])) {
        match option {
            "--" => break,
            "-" => {
                read_stdin = true;
                break;
            }
            "--command" => command_string = true,
            "--init-file" | "--rcfile" => {
                args.next();
            }
            _ if !option.starts_with("--") => {
                let flags = &option[1..];
                if option.starts_with('-') {
                    command_string |= flags.contains('c');
                    read_stdin |= flags.contains('s');
                }
                if flags.contains(['o', 'O']) {
                    args.next();
                }
            }
            _ => {}
        }
    }
    if command_string {
        args.next()
    } else if read_stdin || args.peek().is_none() {
        stdin
    } else {
        None
    }
}

fn short_flags(word: &str) -> Option<&str> {
    word.strip_prefix('-')
        .filter(|word| !word.is_empty() && !word.starts_with('-'))
}

fn operands<'a>(args: &'a Args<'_>, with_values: &[&str], attached: &[char]) -> Vec<&'a str> {
    let mut positionals = Vec::new();
    let mut args = args.iter().map(Cow::as_ref);
    while let Some(arg) = args.next() {
        if arg == "--" {
            positionals.extend(args);
            break;
        }
        if with_values.contains(&arg) {
            args.next();
        } else if !arg.starts_with('-') || arg == "-" {
            positionals.push(arg);
        } else if let Some(flags) = short_flags(arg)
            && flags.len() > 1
            && flags
                .find(|flag| attached.contains(&flag))
                .is_some_and(|at| at + 1 == flags.len())
        {
            args.next();
        }
    }
    positionals
}

fn option_values(args: &Args<'_>, long: &[&str], short: Option<char>, found: &mut dyn FnMut(&str)) {
    let mut args = args.iter().map(Cow::as_ref);
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let (key, value) = arg
            .split_once('=')
            .map_or((arg, None), |(key, value)| (key, Some(value)));
        let attached = short.and_then(|short| short_flags(arg)?.strip_prefix(short));
        if (long.contains(&key) || attached.is_some())
            && let Some(path) = value
                .or(attached.filter(|v| !v.is_empty()))
                .or_else(|| args.next())
        {
            found(path);
        }
    }
}

fn interpreter(command: &str, args: &Args<'_>, stdin: Option<&str>, found: &mut dyn FnMut(&str)) {
    let (long, short): (&[&str], char) = match command {
        "python" | "python2" | "python3" => (&[], 'c'),
        "php" => (&["--run"], 'r'),
        _ => (&["--eval"], 'e'),
    };
    if let Some(body) = inline_script(args, long, short) {
        scripts::writes(command, body, found);
    }
    if let ("deno" | "bun", [mode, script, ..]) = (command, args)
        && mode == "eval"
    {
        scripts::writes(command, script, found);
    }
    // A file or module argument makes stdin data for that program, not source.
    if args.iter().all(|arg| {
        matches!(
            arg.as_ref(),
            "-" | "-q" | "-I" | "-S" | "-B" | "--input-type=module"
        )
    }) && let Some(body) = stdin
    {
        scripts::writes(command, body, found);
    }
}

fn inline_script<'a>(args: &'a Args<'_>, long: &[&str], short: char) -> Option<&'a str> {
    let mut args = args.iter().map(Cow::as_ref);
    while let Some(arg) = args.next() {
        if arg == "-" || arg == "--" || !arg.starts_with('-') {
            return None;
        }
        if long.contains(&arg) {
            return args.next();
        }
        if let Some((name, body)) = arg.split_once('=')
            && long.contains(&name)
        {
            return Some(body);
        }
        if matches!(arg, "--require" | "--import" | "-W" | "-X" | "-d")
            || (arg == "-r" && short != 'r')
        {
            args.next();
            continue;
        }
        if let Some(flags) = short_flags(arg).and_then(|flags| flags.strip_prefix(short)) {
            return if flags.is_empty() {
                args.next()
            } else {
                Some(flags)
            };
        }
        if short == 'e' && matches!(arg, "-pe" | "-ne") {
            return args.next();
        }
    }
    None
}
