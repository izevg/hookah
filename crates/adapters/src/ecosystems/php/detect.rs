use std::time::Duration;

use hookah_domain::toolchain::{Arg, CheckKind, CommandSpec, MissingTool, Tool, Toolchain};

use super::config::{Config, PsalmUnused};

pub(super) fn toolchain(config: &Config<'_>) -> Toolchain {
    let mut checks = Checks {
        config,
        tools: Vec::new(),
        missing: Vec::new(),
    };
    let mago = config.file(&["mago.toml"]).is_some();
    checks.style(mago);
    checks.typecheck(mago);
    checks.architecture(mago);
    checks.tests();
    checks.mutation();
    Toolchain::new(checks.tools).with_missing(checks.missing)
}

struct Checks<'a> {
    config: &'a Config<'a>,
    tools: Vec<Tool>,
    missing: Vec<MissingTool>,
}

impl Checks<'_> {
    fn style(&mut self, mago: bool) {
        let config = self.config;
        let phpcs = config.phpcs().is_some() || config.package(&["squizlabs/php_codesniffer"]);
        self.choose(
            CheckKind::Format,
            &[
                Candidate::files(mago, "mago", &["fmt"], "carthage-software/mago"),
                Candidate::files(
                    config.file(&["pint.json"]).is_some() || config.package(&["laravel/pint"]),
                    "pint",
                    &["--quiet"],
                    "laravel/pint",
                ),
                Candidate::files(
                    config
                        .file(&[".php-cs-fixer.php", ".php-cs-fixer.dist.php"])
                        .is_some()
                        || config.package(&["friendsofphp/php-cs-fixer"]),
                    "php-cs-fixer",
                    &["fix", "--quiet", "--using-cache=yes"],
                    "friendsofphp/php-cs-fixer",
                ),
                Candidate::files(
                    config.file(&["ecs.php"]).is_some()
                        || config.package(&["symplify/easy-coding-standard"]),
                    "ecs",
                    &["check", "--fix", "--no-progress-bar"],
                    "symplify/easy-coding-standard",
                ),
                Candidate::files(phpcs, "phpcbf", &[], "squizlabs/php_codesniffer"),
            ],
        );
        self.choose(
            CheckKind::Lint,
            &[
                Candidate::files(
                    mago,
                    "mago",
                    &["lint", "--reporting-format=json"],
                    "carthage-software/mago",
                ),
                Candidate::files(
                    phpcs,
                    "phpcs",
                    &["--report=json", "-q"],
                    "squizlabs/php_codesniffer",
                ),
            ],
        );
    }

    fn typecheck(&mut self, mago: bool) {
        let config = self.config;
        let phpstan_config =
            config.file(&["phpstan.neon", "phpstan.neon.dist", "phpstan.dist.neon"]);
        let phpstan =
            phpstan_config.is_some() || config.package(&["phpstan/phpstan", "larastan/larastan"]);
        let psalm_config = config.file(&["psalm.xml", "psalm.xml.dist"]);
        let psalm = psalm_config.is_some() || config.package(&["vimeo/psalm"]);

        // PHPStan loads configured extensions such as shipmonk/dead-code-detector and phpat/phpat
        // itself. Keep its configured paths for project-wide symbol and dependency analysis.
        let mut stan = Candidate::project(
            phpstan,
            "phpstan",
            &["analyse", "--error-format=json", "--no-progress"],
            "phpstan/phpstan",
        );
        if let Some(path) = phpstan_config {
            stan = stan.option(format!("--configuration={path}"));
        }
        if !phpstan_config.is_some_and(|path| config.phpstan_uses_configured_paths(path)) {
            stan = stan.with_targets();
        }
        let psalm_unused =
            psalm_config.map_or(PsalmUnused::Disabled, |path| config.psalm_unused(path));
        let mut psalm_typecheck = Candidate::project(
            psalm,
            "psalm",
            &["--output-format=json", "--no-progress"],
            "vimeo/psalm",
        );
        if psalm_unused == PsalmUnused::Implicit {
            // Psalm 5 defaults to disabled, while Psalm 6 enables unused-code detection.
            psalm_typecheck = psalm_typecheck.option("--find-dead-code".into());
        }
        let typecheck = self.choose(
            CheckKind::Typecheck,
            &[
                stan,
                psalm_typecheck,
                Candidate::project(
                    mago,
                    "mago",
                    &["analyze", "--reporting-format=json"],
                    "carthage-software/mago",
                ),
            ],
        );
        if typecheck != Some("psalm") && psalm_unused != PsalmUnused::Disabled {
            self.choose(
                CheckKind::Unused,
                &[Candidate::project(
                    true,
                    "psalm",
                    &["--find-dead-code", "--output-format=json", "--no-progress"],
                    "vimeo/psalm",
                )],
            );
        }
    }

    fn architecture(&mut self, mago: bool) {
        let config = self.config;
        let deptrac_config = config.file(&["deptrac.yaml", "deptrac.yml", "deptrac.php"]);
        let mut deptrac = Candidate::project(
            deptrac_config.is_some() || config.package(&["deptrac/deptrac", "qossmic/deptrac"]),
            "deptrac",
            &["analyse", "--formatter=json", "--no-progress"],
            "deptrac/deptrac",
        );
        if let Some(path) = deptrac_config {
            deptrac = deptrac.option(format!("--config-file={path}"));
        }
        self.choose(
            CheckKind::Architecture,
            &[
                Candidate::project(
                    mago && config.guard(),
                    "mago",
                    &["guard", "--reporting-format=json"],
                    "carthage-software/mago",
                ),
                deptrac,
            ],
        );
    }

    fn tests(&mut self) {
        let config = self.config;
        self.choose(
            CheckKind::Test,
            &[
                Candidate::files(
                    config.package(&["pestphp/pest"])
                        || (config.root.join("tests/Pest.php").is_file()
                            && config.local("pest").is_some()),
                    "pest",
                    &["--colors=never"],
                    "pestphp/pest",
                ),
                Candidate::files(
                    config.file(&["phpunit.xml", "phpunit.xml.dist"]).is_some()
                        || config.package(&["phpunit/phpunit"]),
                    "phpunit",
                    &["--colors=never"],
                    "phpunit/phpunit",
                ),
            ],
        );
    }

    fn mutation(&mut self) {
        let config = self.config;
        let infection_config =
            config.file(&["infection.json5", "infection.json", "infection.json.dist"]);
        // Infection's diff and file filters are mutually exclusive. The file filter also covers
        // test-only changes, where Git has no changed production lines to mutate.
        let mut infection = Candidate::project(
            infection_config.is_some() || config.package(&["infection/infection"]),
            "infection",
            &[
                "--no-interaction",
                "--threads=max",
                "--show-mutations",
                "--logger-json=php://stdout",
            ],
            "infection/infection",
        );
        if let Some(path) = infection_config {
            infection = infection.option(format!("--configuration={path}"));
        }
        infection.args.push(Arg::TargetsJoined {
            prefix: "--filter=".into(),
            separator: ",".into(),
        });
        self.choose(CheckKind::Mutation, &[infection]);
    }

    fn choose(&mut self, kind: CheckKind, candidates: &[Candidate]) -> Option<&'static str> {
        for candidate in candidates.iter().filter(|candidate| candidate.configured) {
            if let Some(program) = self.config.binary(candidate.name) {
                let timeout = match kind {
                    CheckKind::Format | CheckKind::Slop => 30,
                    CheckKind::Lint => 60,
                    CheckKind::Typecheck | CheckKind::Architecture | CheckKind::Unused => 120,
                    CheckKind::Test => 300,
                    CheckKind::Mutation => 480,
                };
                self.tools.push(Tool {
                    kind,
                    name: candidate.name.into(),
                    command: CommandSpec::new(
                        program.to_string_lossy(),
                        candidate.args.clone(),
                        self.config.root,
                        Duration::from_secs(timeout),
                    ),
                });
                return Some(candidate.name);
            }
            self.missing.push(MissingTool::new(
                candidate.name, kind,
                if candidate.name == "mago" {
                    "provide a native mago binary on PATH or initialize the project's Composer Mago installation".into()
                } else if self.config.package(&[candidate.package]) {
                    "run composer install".into()
                } else {
                    format!("provide {} on PATH or add {} to Composer", candidate.name, candidate.package)
                },
            ));
        }
        None
    }
}

struct Candidate {
    configured: bool,
    name: &'static str,
    args: Vec<Arg>,
    package: &'static str,
}

impl Candidate {
    fn project(configured: bool, name: &'static str, args: &[&str], package: &'static str) -> Self {
        Self {
            configured,
            name,
            package,
            args: args.iter().map(|arg| Arg::Literal((*arg).into())).collect(),
        }
    }

    fn files(configured: bool, name: &'static str, args: &[&str], package: &'static str) -> Self {
        Self::project(configured, name, args, package).with_targets()
    }

    fn option(mut self, option: String) -> Self {
        self.args.push(Arg::Literal(option));
        self
    }

    fn with_targets(mut self) -> Self {
        self.args.extend([Arg::Literal("--".into()), Arg::Targets]);
        self
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-php-detect-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        fn bin(&self, name: &str) {
            let name = if cfg!(windows) {
                format!("{name}.bat")
            } else {
                name.to_owned()
            };
            let path = self.write(&format!("vendor/bin/{name}"), "");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            #[cfg(not(unix))]
            drop(path);
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn mago_guard_requires_guard_section_and_pest_requires_both_bootstrap_and_binary() {
        let dir = Dir::new();
        dir.write("mago.toml", "");
        dir.bin("mago");
        dir.write("tests/Pest.php", "<?php");
        let chain = toolchain(&Config::without_path(&dir.0));
        assert!(chain.of_kind(CheckKind::Architecture).next().is_none());
        assert!(chain.of_kind(CheckKind::Test).next().is_none());
        assert!(chain.missing().is_empty());

        let bin_only = Dir::new();
        bin_only.bin("pest");
        let chain = toolchain(&Config::without_path(&bin_only.0));
        assert!(chain.of_kind(CheckKind::Test).next().is_none());
    }

    #[test]
    fn configured_tools_keep_their_priority_and_execution_order() {
        let dir = Dir::new();
        dir.write("mago.toml", "[guard]\n");
        dir.write("pint.json", "{}");
        dir.write("phpstan.neon", "parameters:\n    paths: [src]\n");
        dir.write("psalm.xml", r#"<psalm findUnusedCode="true"/>"#);
        dir.write("deptrac.yaml", "{}");
        dir.write("phpunit.xml", "<phpunit/>");
        dir.write("infection.json", "{}");
        dir.write("composer.json", r#"{"require-dev":{"pestphp/pest":"*"}}"#);
        [
            "mago",
            "pint",
            "phpstan",
            "psalm",
            "deptrac",
            "pest",
            "phpunit",
            "infection",
        ]
        .into_iter()
        .for_each(|name| dir.bin(name));

        let chain = toolchain(&Config::without_path(&dir.0));
        let ordered: Vec<_> = chain
            .tools()
            .iter()
            .map(|tool| (tool.kind, tool.name.as_str()))
            .collect();

        assert_eq!(
            ordered,
            [
                (CheckKind::Format, "mago"),
                (CheckKind::Lint, "mago"),
                (CheckKind::Typecheck, "phpstan"),
                (CheckKind::Unused, "psalm"),
                (CheckKind::Architecture, "mago"),
                (CheckKind::Test, "pest"),
                (CheckKind::Mutation, "infection"),
            ]
        );
        assert!(chain.missing().is_empty());
    }

    #[test]
    fn missing_tool_hints_distinguish_mago_from_composer_packages() {
        let dir = Dir::new();
        dir.write("mago.toml", "");
        dir.write(
            "composer.json",
            r#"{"require-dev":{"phpstan/phpstan":"*"}}"#,
        );
        let chain = toolchain(&Config::without_path(&dir.0));
        let mago = chain
            .missing()
            .iter()
            .find(|item| item.name == "mago")
            .unwrap();
        let phpstan = chain
            .missing()
            .iter()
            .find(|item| item.name == "phpstan")
            .unwrap();
        assert!(mago.hint.contains("native mago binary"));
        assert_eq!(phpstan.hint, "run composer install");
    }
}
