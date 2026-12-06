use std::borrow::Cow;

use super::{Args, assignment, operands, option_values, short_flags};

pub(super) fn in_place(command: &str, args: &Args<'_>, found: &mut dyn FnMut(&str)) {
    let awk = matches!(command, "awk" | "gawk");
    let mut inplace = false;
    let mut has_program = false;
    let mut positionals = Vec::new();
    let mut args = args.iter().map(Cow::as_ref).peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            positionals.extend(args);
            break;
        }
        if matches!(arg, "--expression" | "--file" | "-e" | "-f" | "-E")
            && (arg != "-E" || command == "perl")
        {
            has_program = true;
            args.next();
        } else if arg.starts_with("--expression=") || arg.starts_with("--file=") {
            has_program = true;
        } else if (command == "sed" && (arg == "--in-place" || arg.starts_with("--in-place=")))
            || (awk && matches!(arg, "-iinplace" | "--include=inplace"))
        {
            inplace = true;
        } else if awk && matches!(arg, "-i" | "--include" | "-l" | "--load" | "-v") {
            let value = args.next();
            inplace |= matches!(arg, "-i" | "--include") && value == Some("inplace");
        } else if let Some(flags) = short_flags(arg) {
            for (index, flag) in flags.char_indices() {
                if flag == 'i' && !awk {
                    inplace = true;
                    if command == "sed"
                        && index + 1 == flags.len()
                        && args
                            .peek()
                            .is_some_and(|value| value.is_empty() || value.starts_with('.'))
                    {
                        args.next();
                    }
                    break;
                }
                if matches!(flag, 'e' | 'f') {
                    has_program = true;
                    if index + 1 == flags.len() {
                        args.next();
                    }
                    break;
                }
            }
        } else if !arg.starts_with("--") {
            positionals.push(arg);
        }
    }
    if inplace {
        positionals
            .into_iter()
            .skip(usize::from(!has_program))
            .filter(|arg| !awk || !assignment(arg))
            .for_each(found);
    }
}

pub(super) fn editor(
    command: &str,
    args: &Args<'_>,
    stdin: Option<&str>,
    found: &mut dyn FnMut(&str),
) {
    let mut write = false;
    option_values(args, &["--cmd"], Some('c'), &mut |script| {
        write |= editor_writes(script, found)
    });
    for script in stdin
        .into_iter()
        .chain(args.iter().filter_map(|arg| arg.strip_prefix('+')))
    {
        write |= editor_writes(script, found);
    }
    if write {
        let value_options: &[&str] = if matches!(command, "vim" | "nvim") {
            &["-c", "--cmd", "-u", "-U", "-S", "-s", "-i", "-w", "-W"]
        } else {
            &["-c", "--cmd", "-p", "-t", "-w"]
        };
        operands(args, value_options, &['c'])
            .into_iter()
            .filter(|arg| !arg.starts_with('+'))
            .for_each(found);
    }
}

fn editor_writes(script: &str, found: &mut dyn FnMut(&str)) -> bool {
    let mut write = false;
    for line in script.split(['\n', '|']) {
        let line = line.trim().trim_start_matches(':');
        let (action, path) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        if matches!(
            action.trim_end_matches('!'),
            "w" | "wq" | "x" | "update" | "write" | "xit"
        ) {
            let path = path.trim();
            if path.is_empty() {
                write = true;
            } else if !path.starts_with(['!', '>']) {
                found(path.trim_matches(['\'', '"']));
            } else if let Some(path) = path.strip_prefix(">>") {
                found(path.trim().trim_matches(['\'', '"']));
            }
        }
    }
    write
}
