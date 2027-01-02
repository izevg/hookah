use std::borrow::Cow;

use super::{Args, assignment, operands, option_values, short_flags};

pub(super) fn in_place(command: &str, args: &Args<'_>, found: &mut dyn FnMut(&str)) {
    let awk = matches!(command, "awk" | "gawk");
    let mut edit = InPlace::default();
    let mut positionals = Vec::new();
    let mut args = args.iter().map(Cow::as_ref).peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            positionals.extend(args);
            break;
        }
        match long_edit_option(command, awk, arg) {
            EditOption::Program { inline } => {
                edit.has_program = true;
                if !inline {
                    args.next();
                }
            }
            EditOption::InPlace => edit.inplace = true,
            EditOption::Include => edit.inplace |= args.next() == Some("inplace"),
            EditOption::Value => {
                args.next();
            }
            EditOption::Other => {
                if let Some(flags) = short_flags(arg) {
                    edit.short_options(command, awk, flags, &mut args);
                } else {
                    positionals.extend(Some(arg).filter(|arg| !arg.starts_with("--")));
                }
            }
        }
    }
    edit.targets(positionals, awk, found);
}

enum EditOption {
    Program { inline: bool },
    InPlace,
    Include,
    Value,
    Other,
}

fn long_edit_option(command: &str, awk: bool, arg: &str) -> EditOption {
    match arg.split_once('=').map_or(arg, |(name, _)| name) {
        "--expression" | "--file" if arg.contains('=') => {
            return EditOption::Program { inline: true };
        }
        "--in-place" if command == "sed" => return EditOption::InPlace,
        _ => {}
    }
    if awk {
        awk_option(arg)
    } else {
        program_option(command, arg)
    }
}

fn awk_option(arg: &str) -> EditOption {
    match arg {
        "-iinplace" | "--include=inplace" => EditOption::InPlace,
        "-i" | "--include" => EditOption::Include,
        "-l" | "--load" | "-v" => EditOption::Value,
        _ => program_option("awk", arg),
    }
}

fn program_option(command: &str, arg: &str) -> EditOption {
    match arg {
        "--expression" | "--file" | "-e" | "-f" => EditOption::Program { inline: false },
        "-E" if command == "perl" => EditOption::Program { inline: false },
        _ => EditOption::Other,
    }
}

#[derive(Default)]
struct InPlace {
    inplace: bool,
    has_program: bool,
}

impl InPlace {
    fn targets(&self, positionals: Vec<&str>, awk: bool, found: &mut dyn FnMut(&str)) {
        if self.inplace {
            positionals
                .into_iter()
                .skip(usize::from(!self.has_program))
                .filter(|arg| !awk || !assignment(arg))
                .for_each(found);
        }
    }

    fn short_options<'a>(
        &mut self,
        command: &str,
        awk: bool,
        flags: &str,
        args: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
    ) {
        for (index, flag) in flags.char_indices() {
            let trailing = index + 1 == flags.len();
            if flag == 'i' && !awk {
                self.inplace = true;
                if command == "sed"
                    && trailing
                    && args
                        .peek()
                        .is_some_and(|value| value.is_empty() || value.starts_with('.'))
                {
                    args.next();
                }
                break;
            }
            if matches!(flag, 'e' | 'f') {
                self.has_program = true;
                if trailing {
                    args.next();
                }
                break;
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn run_in_place(command: &str, args: &[&str]) -> Vec<String> {
        let args: Vec<_> = args.iter().copied().map(Cow::Borrowed).collect();
        let mut found = Vec::new();
        in_place(command, &args, &mut |path| found.push(path.to_owned()));
        found
    }

    fn run_editor(command: &str, args: &[&str], stdin: Option<&str>) -> Vec<String> {
        let args: Vec<_> = args.iter().copied().map(Cow::Borrowed).collect();
        let mut found = Vec::new();
        editor(command, &args, stdin, &mut |path| {
            found.push(path.to_owned())
        });
        found
    }

    #[test]
    fn in_place_handles_program_options_for_sed_and_perl() {
        assert_eq!(
            run_in_place(
                "sed",
                &[
                    "-i",
                    "--expression",
                    "s/a/b/",
                    "--expression",
                    "s/c/d/",
                    "a.rs",
                ],
            ),
            ["a.rs"]
        );
        assert_eq!(
            run_in_place("sed", &["-E", "-i", "", "s/a/b/", "a.rs"]),
            ["a.rs"]
        );
        assert_eq!(
            run_in_place("perl", &["-i", "-E", "p1", "-E", "p2", "a.rs"]),
            ["a.rs"]
        );
        assert_eq!(
            run_in_place("sed", &["-i", "--expression=s/a/b/", "a.rs"]),
            ["a.rs"]
        );
        assert_eq!(
            run_in_place("sed", &["-i", "--file=script.sed", "a.rs"]),
            ["a.rs"]
        );
    }

    #[test]
    fn in_place_handles_awk_include_and_variable_assignments() {
        assert!(run_in_place("gawk", &["-v", "inplace", "{print}", "a.rs"]).is_empty());
        assert!(run_in_place("gawk", &["-i", "other", "{print}", "a.rs"]).is_empty());
        assert!(run_in_place("gawk", &["-xi", "{print}", "a.rs"]).is_empty());
        assert_eq!(
            run_in_place("gawk", &["-i", "inplace", "{print}", "x=1", "a.rs"]),
            ["a.rs"]
        );
    }

    #[test]
    fn perl_does_not_recognize_the_sed_long_in_place_option() {
        let args = ["--in-place", "p", "a.rs"];

        let targets = run_in_place("perl", &args);

        assert!(targets.is_empty());
    }

    #[test]
    fn awk_in_place_skips_variable_option_values() {
        let args = ["-i", "inplace", "-v", "x=1", "{print}", "a.rs"];

        let targets = run_in_place("gawk", &args);

        assert_eq!(targets, ["a.rs"]);
    }

    #[test]
    fn in_place_handles_short_flag_suffixes_and_bundled_expressions() {
        assert!(run_in_place("sed", &["-n", "s/a/b/", "a.rs"]).is_empty());
        assert_eq!(
            run_in_place("perl", &["-e", "s/a/b/", "-i", "./a.rs"]),
            ["./a.rs"]
        );
        assert_eq!(
            run_in_place("sed", &["-ni", ".bak", "-e", "s/a/b/", "a.rs"]),
            ["a.rs"]
        );
        assert_eq!(
            run_in_place("sed", &["-i", "", "-e", "s/a/b/", "a.rs"]),
            ["a.rs"]
        );
        assert_eq!(
            run_in_place("sed", &["-e", "s/a/b/", "-i.bak", "./a.rs"]),
            ["./a.rs"]
        );
        assert_eq!(
            run_in_place("sed", &["-i", "-ne", "s/a/b/", "a.rs"]),
            ["a.rs"]
        );
        assert_eq!(run_in_place("sed", &["-i", "-es/a/b/", "a.rs"]), ["a.rs"]);
    }

    #[test]
    fn editor_writes_distinguishes_files_pipes_and_appends() {
        assert_eq!(
            run_editor("vim", &["-c", "w out.rs", "a.rs"], None),
            ["out.rs"]
        );
        assert!(run_editor("vim", &["-c", "w !cat", "a.rs"], None).is_empty());
        assert_eq!(
            run_editor("vim", &["-c", "w >> out.rs", "a.rs"], None),
            ["out.rs"]
        );
    }
}
