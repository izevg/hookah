use super::{literal, report::cache};
use crate::config::env::Host;
use crate::ecosystems::python::detect::env::{exe_names, is_executable};
use hookah_application::ports::CheckRunner;
use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, Tool, Toolchain};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(in crate::ecosystems::swift) fn program(host: &Host, name: &str) -> Option<String> {
    let path = (host.var)("PATH")?;
    let names = exe_names(name, host.windows);
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| is_executable(p))
        .map(|p| p.to_string_lossy().into_owned())
}

struct Discovery<'a> {
    root: &'a Path,
    dirs: Vec<&'a Path>,
    host: &'a Host,
}

impl<'a> Discovery<'a> {
    fn new(root: &'a Path, host: &'a Host) -> Self {
        let home = (host.var)(if host.windows { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
        let mut dirs = vec![root];
        for dir in root.ancestors() {
            if home.as_deref() == Some(dir) {
                break;
            }
            if dir.join(".git").exists() {
                dirs = root
                    .ancestors()
                    .take_while(|p| *p != dir)
                    .chain([dir])
                    .collect();
                break;
            }
        }
        Self { root, dirs, host }
    }

    fn config(&self, names: &[&str]) -> Option<PathBuf> {
        self.dirs
            .iter()
            .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
            .find(|p| p.is_file())
    }

    fn tool(&self, name: &str, kind: CheckKind, program: &str, args: &[&str]) -> Tool {
        let seconds = match kind {
            CheckKind::Format | CheckKind::Lint => 15,
            CheckKind::Test => 300,
            CheckKind::Mutation => 480,
            _ => 120,
        };
        let args = args.iter().map(|arg| literal(*arg)).collect();
        Tool {
            name: name.into(),
            kind,
            command: CommandSpec::new(program, args, self.root, Duration::from_secs(seconds)),
        }
    }

    fn formatter(&self) -> Option<Tool> {
        let config = self.config(&[".swiftformat"])?;
        let exe = program(self.host, "swiftformat")?;
        let mut tool = self.tool(
            "swiftformat",
            CheckKind::Format,
            &exe,
            &["--cache", "ignore"],
        );
        tool.command.args.extend([
            literal("--config"),
            literal(config.to_string_lossy()),
            Arg::Targets,
        ]);
        Some(tool)
    }

    fn lint(&self) -> Option<Tool> {
        let config = self.config(&[".swiftlint.yml", ".swiftlint.yaml"])?;
        let exe = program(self.host, "swiftlint")?;
        let mut tool = self.tool(
            "swiftlint",
            CheckKind::Lint,
            &exe,
            &["lint", "--reporter", "json", "--quiet", "--cache-path"],
        );
        tool.command.args.extend([
            literal(cache(self.root)?.to_string_lossy()),
            literal("--config"),
            literal(config.to_string_lossy()),
            Arg::Targets,
        ]);
        Some(tool)
    }

    fn apple(&self, swift: &str, runner: &dyn CheckRunner, format: bool) -> Vec<Tool> {
        let Some(config) = self.config(&[".swift-format", ".swift-format.json"]) else {
            return vec![];
        };
        let probe = CommandSpec::new(
            swift,
            vec![literal("format"), literal("--version")],
            self.root,
            Duration::from_secs(2),
        );
        if !runner.run(&probe, &[]).is_ok_and(|o| o.success()) {
            return vec![];
        }
        let mut tools = vec![];
        if format {
            tools.push(self.tool(
                "swift format",
                CheckKind::Format,
                swift,
                &["format", "format", "--in-place"],
            ));
        }
        tools.push(self.tool(
            "swift format lint",
            CheckKind::Lint,
            swift,
            &["format", "lint", "--strict"],
        ));
        for tool in &mut tools {
            tool.command.args.extend([
                literal("--configuration"),
                literal(config.to_string_lossy()),
                Arg::Targets,
            ]);
        }
        tools
    }

    fn unused(&self) -> Option<Tool> {
        let config = self.config(&[".periphery.yml"])?;
        let exe = program(self.host, "periphery")?;
        let index = self
            .root
            .join(".build")
            .join("debug")
            .join("index")
            .join("store");
        if !index.is_dir() {
            return None;
        }
        let mut tool = self.tool(
            "periphery",
            CheckKind::Unused,
            &exe,
            &[
                "scan",
                "--format",
                "json",
                "--skip-build",
                "--disable-update-check",
                "--index-store-path",
            ],
        );
        tool.command.args.extend([
            literal(index.to_string_lossy()),
            literal("--config"),
            literal(config.to_string_lossy()),
        ]);
        Some(tool)
    }

    fn mutation(&self) -> Option<Tool> {
        let config = self.config(&["muter.conf.json", "muter.conf.yml"])?;
        let exe = program(self.host, "muter")?;
        let mut tool = self.tool(
            "muter",
            CheckKind::Mutation,
            &exe,
            &[
                "run",
                "--format",
                "json",
                "--skip-update-check",
                "--skip-coverage",
                "--configuration",
            ],
        );
        tool.command.args.extend([
            literal(config.to_string_lossy()),
            literal("--files-to-mutate"),
            Arg::Targets,
        ]);
        Some(tool)
    }
}

pub(in crate::ecosystems::swift) fn detect(
    root: &Path,
    host: &Host,
    runner: &dyn CheckRunner,
) -> Toolchain {
    if !root.join("Package.swift").is_file() {
        return Toolchain::default();
    }
    let discovery = Discovery::new(root, host);
    let formatter = discovery.formatter();
    let mut tools = Vec::new();
    if let Some(swift) = program(host, "swift") {
        tools.extend(discovery.apple(&swift, runner, formatter.is_none()));
        // Hooks never opt into resolving dependencies, even before a lockfile exists.
        for (name, kind, verb) in [
            ("swift build", CheckKind::Typecheck, "build"),
            ("swift test", CheckKind::Test, "test"),
        ] {
            tools.push(discovery.tool(
                name,
                kind,
                &swift,
                &[verb, "--disable-automatic-resolution"],
            ));
        }
    }
    tools.extend(
        [
            formatter,
            discovery.lint(),
            discovery.unused(),
            discovery.mutation(),
        ]
        .into_iter()
        .flatten(),
    );
    Toolchain::new(tools)
}
