use super::{Args, operands};

type WriteCondition = fn(&Args<'_>) -> bool;

pub(super) struct Rewrite {
    value_options: &'static [&'static str],
    short_values: &'static [char],
    skip: usize,
    enabled: WriteCondition,
}

impl Rewrite {
    pub(super) fn for_command(command: &str) -> Option<Self> {
        let (value_options, short_values, skip, enabled): (_, _, _, WriteCondition) = match command
        {
            "sd" => (&["-f", "--flags"][..], &['f'][..], 2, |args| {
                !args
                    .iter()
                    .any(|arg| matches!(arg.as_ref(), "--preview" | "-p"))
            }),
            "ruplacer" => (&["-t", "--type", "--type-not"], &['t'], 2, |args| {
                args.iter()
                    .take_while(|arg| *arg != "--")
                    .any(|arg| arg == "--go")
            }),
            "fastmod" => (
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
                2,
                |_| true,
            ),
            "comby" => (
                &["-matcher", "-directory", "-rule", "-exclude"],
                &[],
                2,
                comby_writes,
            ),
            "ast-grep" | "sg" => (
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
                0,
                |args| {
                    args.iter()
                        .any(|arg| matches!(arg.as_ref(), "-U" | "--update-all"))
                },
            ),
            _ => return None,
        };
        Some(Self {
            value_options,
            short_values,
            skip,
            enabled,
        })
    }

    pub(super) fn targets(&self, args: &Args<'_>, found: &mut dyn FnMut(&str)) {
        if (self.enabled)(args) {
            operands(args, self.value_options, self.short_values)
                .into_iter()
                .skip(self.skip)
                .for_each(found);
        }
    }
}

fn comby_writes(args: &Args<'_>) -> bool {
    args.iter()
        .any(|arg| matches!(arg.as_ref(), "-in-place" | "-i"))
        && !args
            .iter()
            .any(|arg| matches!(arg.as_ref(), "-match-only" | "-stdin"))
}
