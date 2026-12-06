use std::path::Path;

use hookah_adapters::ecosystems::Ecosystems;
use hookah_application::ports::ToolchainDetector;
use hookah_domain::toolchain::CheckKind;

use super::Tree;

#[test]
fn configured_formatters_use_their_native_arguments() {
    for (config, name, args) in [
        ("pint.json", "pint", &["--quiet"][..]),
        (
            ".php-cs-fixer.dist.php",
            "php-cs-fixer",
            &["fix", "--quiet", "--using-cache=yes"],
        ),
        ("ecs.php", "ecs", &["check", "--fix", "--no-progress-bar"]),
        ("phpcs.xml.dist", "phpcbf", &[]),
    ] {
        let tree = Tree::new();
        tree.write("composer.json", "{}");
        tree.write(config, "");
        tree.bin("vendor/bin", name);
        let chain = Ecosystems::from_env().detect(&tree.project()).unwrap();
        let format = chain.of_kind(CheckKind::Format).next().unwrap();
        assert_eq!(format.name, name);
        let expected: Vec<_> = args.iter().copied().chain(["--", "src/Foo.php"]).collect();
        assert_eq!(
            format.command.expand_args(&["src/Foo.php".into()]),
            expected
        );
    }
}

#[test]
fn phpcs_phpstan_and_phpunit_keep_their_configured_scope() {
    let tree = Tree::new();
    tree.write("composer.json", "{}");
    tree.write(".phpcs.xml", "<ruleset><file>src</file></ruleset>");
    tree.write("phpstan.dist.neon", "parameters: { paths: [src] }");
    tree.write("phpunit.xml.dist", "<phpunit/>");
    tree.write("deptrac.php", "<?php");
    for binary in ["phpcs", "phpcbf", "phpstan", "phpunit", "deptrac"] {
        tree.bin("vendor/bin", binary);
    }
    let adapter = Ecosystems::from_env();
    let project = tree.project();
    let chain = adapter.detect(&project).unwrap();
    let lint = chain.of_kind(CheckKind::Lint).next().unwrap();
    let stan = chain.of_kind(CheckKind::Typecheck).next().unwrap();
    let deptrac = chain.of_kind(CheckKind::Architecture).next().unwrap();
    let test = chain.of_kind(CheckKind::Test).next().unwrap();
    assert!(adapter.baseline_targets(&project, lint).is_empty());
    assert!(adapter.baseline_targets(&project, stan).is_empty());
    assert_eq!(
        stan.command.expand_args(&["src/A.php".into()]),
        [
            "analyse",
            "--error-format=json",
            "--no-progress",
            "--configuration=phpstan.dist.neon",
        ]
    );
    assert_eq!(
        deptrac.command.expand_args(&["src/A.php".into()]),
        [
            "analyse",
            "--formatter=json",
            "--no-progress",
            "--config-file=deptrac.php",
        ]
    );
    let files = ["tests/ATest.php".into(), "tests/BTest.php".into()];
    let commands = adapter.specialize(&project, test, &files);
    assert_eq!(commands.len(), 2);
    for (tool, file) in commands.iter().zip(&files) {
        assert_eq!(
            tool.command.expand_args(&files),
            ["--colors=never", "--", file]
        );
    }
}

#[test]
fn phpcs_and_package_only_phpstan_baselines_do_not_walk_vendor() {
    let tree = Tree::new();
    tree.write("composer.json", r#"{"require-dev":{"phpstan/phpstan":"*","squizlabs/php_codesniffer":"*","phpmd/phpmd":"*"}}"#);
    tree.write("src/Foo.php", "<?php class Foo {}");
    tree.write("vendor/Package.php", "<?php class Package {}");
    tree.write("modules/nested/composer.json", "{}");
    tree.write("modules/nested/Other.php", "<?php class Other {}");
    for binary in ["phpcs", "phpcbf", "phpstan", "phpmd"] {
        tree.bin("vendor/bin", binary);
    }
    let adapter = Ecosystems::from_env();
    let project = tree.project();
    let chain = adapter.detect(&project).unwrap();
    assert_eq!(chain.tools().len(), 3);
    for kind in [CheckKind::Lint, CheckKind::Typecheck] {
        let tool = chain.of_kind(kind).next().unwrap();
        assert_eq!(adapter.baseline_targets(&project, tool), ["src/Foo.php"]);
    }
    tree.write(
        "phpstan.neon",
        "parameters:\n    level: 8\n    # paths: [vendor]\n",
    );
    let chain = adapter.detect(&project).unwrap();
    let stan = chain.of_kind(CheckKind::Typecheck).next().unwrap();
    assert_eq!(
        stan.command.expand_args(&["src/Foo.php".into()]),
        [
            "analyse",
            "--error-format=json",
            "--no-progress",
            "--configuration=phpstan.neon",
            "--",
            "src/Foo.php",
        ]
    );
}

#[test]
fn a_composer_mago_proxy_cannot_download_a_binary_during_a_hook() {
    let suffix = match std::env::consts::OS {
        "macos" => "apple-darwin",
        "linux" => "unknown-linux-musl",
        "windows" => "pc-windows-msvc",
        "freebsd" => "unknown-freebsd",
        _ => return,
    };
    let tree = Tree::new();
    tree.write("mago.toml", "");
    tree.write(
        "vendor/composer/installed.json",
        r#"{"packages":[{"name":"carthage-software/mago","version":"1.65.0"}]}"#,
    );
    tree.bin("vendor/bin", "mago");
    let proxy = tree.write(
        "vendor/bin/mago",
        "<?php // carthage-software/mago/composer/bin/mago",
    );
    let adapter = Ecosystems::from_env();
    let project = tree.project();
    let chain = adapter.detect(&project).unwrap();
    assert!(
        chain
            .tools()
            .iter()
            .all(|tool| !Path::new(&tool.command.program).starts_with(tree.0.join("vendor/bin")))
    );
    assert!(proxy.is_file());
    let arch = std::env::consts::ARCH;
    let dir =
        format!("vendor/carthage-software/mago/composer/bin/1.65.0/mago-1.65.0-{arch}-{suffix}");
    tree.bin(&dir, "mago");
    let chain = adapter.detect(&project).unwrap();
    let format = chain.of_kind(CheckKind::Format).next().unwrap();
    assert!(Path::new(&format.command.program).starts_with(tree.0.join(dir)));
}

#[test]
fn infection_filters_only_the_sources_covered_by_changed_tests() {
    let tree = Tree::new();
    let test = tree.write("tests/FooTest.php", r"<?php use App\Foo; class FooTest {}");
    let source = tree.write("src/Foo.php", r"<?php namespace App; class Foo {}");
    tree.write("infection.json5", "{}");
    tree.bin("vendor/bin", "infection");
    let adapter = Ecosystems::from_env();
    let project = tree.project();
    let chain = adapter.detect(&project).unwrap();
    let mutation = chain.of_kind(CheckKind::Mutation).next().unwrap();
    assert_eq!(
        adapter.select_mutants(&project, &[], std::slice::from_ref(&source)),
        hookah_domain::toolchain::MutationSelection::None
    );
    let hookah_domain::toolchain::MutationSelection::Targets(targets) =
        adapter.select_mutants(&project, &[test], &[source])
    else {
        panic!("expected the test's covered source")
    };
    assert_eq!(
        mutation.command.expand_args(&targets),
        [
            "--no-interaction",
            "--threads=max",
            "--show-mutations",
            "--logger-json=php://stdout",
            "--configuration=infection.json5",
            "--filter=src/Foo.php",
        ]
    );
}

#[test]
fn php_check_timeouts_cover_cold_starts_and_whole_project_checks() {
    let tree = Tree::new();
    tree.write("composer.json", r#"{"require-dev":{"laravel/pint":"*","phpunit/phpunit":"*","phpstan/phpstan":"*","deptrac/deptrac":"*","infection/infection":"*","squizlabs/php_codesniffer":"*"}}"#);
    tree.write("psalm.xml", "<psalm/>");
    for tool in [
        "pint",
        "phpcs",
        "phpstan",
        "psalm",
        "deptrac",
        "phpunit",
        "infection",
    ] {
        tree.bin("vendor/bin", tool);
    }
    let chain = Ecosystems::from_env().detect(&tree.project()).unwrap();
    for (check, seconds) in [
        (CheckKind::Format, 30),
        (CheckKind::Lint, 60),
        (CheckKind::Typecheck, 120),
        (CheckKind::Unused, 120),
        (CheckKind::Architecture, 120),
        (CheckKind::Test, 300),
        (CheckKind::Mutation, 480),
    ] {
        assert_eq!(
            chain
                .of_kind(check)
                .next()
                .unwrap()
                .command
                .timeout
                .as_secs(),
            seconds,
            "{check:?}"
        );
    }
}
