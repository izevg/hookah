//! PHP ecosystem integration tests through the registry and filesystem locator.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod detect;
mod output;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use hookah_adapters::ecosystems::Ecosystems;
use hookah_adapters::fs::FsLocator;
use hookah_application::ports::{ProjectLocator, ToolchainDetector};
use hookah_domain::project::{Ecosystem, Project, locate_project};
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::toolchain::{CheckKind, MutationSelection, TestSelection};

struct Tree(PathBuf);

impl Tree {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "php-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(&path).unwrap();
        Self(dunce::canonicalize(path).unwrap())
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn bin(&self, dir: &str, name: &str) {
        let name = if cfg!(windows) {
            format!("{name}.bat")
        } else {
            name.into()
        };
        let path = self.write(&format!("{dir}/{name}"), "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        drop(path);
    }

    fn project(&self) -> Project {
        Project {
            root: self.0.clone(),
            ecosystem: Ecosystem::Php,
            manifests: vec![],
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn both_php_manifests_are_discovered_in_a_polyglot_project() {
    let tree = Tree::new();
    tree.write("composer.json", "{}");
    tree.write("mago.toml", "");
    tree.write("package.json", "{}");
    let file = tree.write("src/index.phtml", "<?php");
    let manifests = FsLocator::with_home(None).manifests_above(&file).unwrap();
    let project = locate_project(&file, &manifests).unwrap();
    assert_eq!(project.ecosystem, Ecosystem::Php);
    assert_eq!(project.manifests.len(), 3);
}

#[test]
fn detects_configured_tools_in_priority_order_and_uses_custom_bin_dir() {
    let tree = Tree::new();
    tree.write("composer.json", r#"{"config":{"bin-dir":"tools/bin"},"require-dev":{"laravel/pint":"*","pestphp/pest":"*","infection/infection":"*","phpmd/phpmd":"*","shipmonk/dead-code-detector":"*","phpstan/phpstan":"*","squizlabs/php_codesniffer":"*","deptrac/deptrac":"*","phpunit/phpunit":"*","vimeo/psalm":"*"}}"#);
    tree.write("mago.toml", "[guard]\n");
    tree.write("psalm.xml", r#"<psalm findUnusedCode="false"/>"#);
    for name in [
        "mago",
        "pint",
        "phpstan",
        "psalm",
        "deptrac",
        "pest",
        "phpunit",
        "infection",
        "phpmd",
        "phpcs",
        "phpcbf",
    ] {
        tree.bin("tools/bin", name);
    }
    let adapter = Ecosystems::from_env();
    let chain = adapter.detect(&tree.project()).unwrap();
    assert!(chain.missing().is_empty());
    let got = chain
        .tools()
        .iter()
        .map(|tool| (tool.kind, tool.name.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        got,
        [
            (CheckKind::Format, "mago"),
            (CheckKind::Lint, "mago"),
            (CheckKind::Typecheck, "phpstan"),
            (CheckKind::Architecture, "mago"),
            (CheckKind::Test, "pest"),
            (CheckKind::Mutation, "infection")
        ]
    );
    let format = &chain.tools()[0];
    assert!(Path::new(&format.command.program).starts_with(tree.0.join("tools/bin")));
    assert_eq!(
        format.command.expand_args(&["src/Order.php".into()]),
        ["fmt", "--", "src/Order.php"]
    );
}

#[test]
fn psalm_typecheck_and_unused_share_one_pass() {
    let tree = Tree::new();
    let adapter = Ecosystems::from_env();
    tree.bin("vendor/bin", "psalm");
    for (xml, force_unused) in [
        ("<psalm/>", true),
        ("<psalm findUnusedCode = 'true'/>", false),
        ("<psalm findUnusedCode = 'false'/>", false),
        ("<psalm findUnusedVariablesAndParams = 'false'/>", false),
        ("<!-- <psalm findUnusedCode='false'/> --><psalm/>", true),
    ] {
        tree.write("psalm.xml", xml);
        let chain = adapter.detect(&tree.project()).unwrap();
        assert!(chain.of_kind(CheckKind::Unused).next().is_none(), "{xml}");
        let psalm = chain.of_kind(CheckKind::Typecheck).next().unwrap();
        assert_eq!(psalm.name, "psalm", "{xml}");
        assert_eq!(
            psalm
                .command
                .expand_args(&[])
                .contains(&"--find-dead-code".into()),
            force_unused,
            "{xml}"
        );
    }
}

#[test]
fn phpstan_can_run_with_a_dedicated_psalm_unused_check() {
    let tree = Tree::new();
    let adapter = Ecosystems::from_env();
    tree.bin("vendor/bin", "psalm");
    tree.bin("vendor/bin", "phpstan");
    tree.write("phpstan.neon", "parameters: {}");
    for (xml, unused) in [
        ("<psalm/>", true),
        ("<psalm findUnusedCode='true'/>", true),
        ("<psalm findUnusedCode='false'/>", false),
        ("<psalm findUnusedVariablesAndParams='0'/>", false),
    ] {
        tree.write("psalm.xml", xml);
        let chain = adapter.detect(&tree.project()).unwrap();
        let typecheck = chain.of_kind(CheckKind::Typecheck).next().unwrap();
        assert_eq!(typecheck.name, "phpstan");
        let separate = chain.of_kind(CheckKind::Unused).next();
        assert_eq!(separate.is_some(), unused, "{xml}");
        if let Some(psalm) = separate {
            assert_eq!(psalm.name, "psalm");
            assert_eq!(
                psalm.command.expand_args(&[]),
                ["--find-dead-code", "--output-format=json", "--no-progress"]
            );
        }
    }
}

#[test]
fn pest_bootstrap_is_classified_as_test_support_and_never_run_as_a_target() {
    let tree = Tree::new();
    let bootstrap = tree.write("tests/Pest.php", r"<?php use Shop\Order;");
    let order = tree.write("src/Order.php", r"<?php namespace Shop; class Order {}");
    let runnable = tree.write(
        "tests/OrderTest.php",
        "<?php test('tracks an order', fn () => true);",
    );
    let adapter = Ecosystems::from_env();
    let p = tree.project();

    assert_eq!(
        adapter.classify(&p, &bootstrap, &ChangedLines::All),
        FileRole::Test
    );
    assert_eq!(
        adapter
            .select_tests(&p, std::slice::from_ref(&bootstrap))
            .unwrap(),
        TestSelection::None
    );
    assert_eq!(
        adapter.select_mutants(&p, std::slice::from_ref(&bootstrap), &[]),
        MutationSelection::None
    );
    assert_eq!(
        adapter
            .select_tests(&p, &[bootstrap, order, runnable])
            .unwrap(),
        TestSelection::Targets(vec!["tests/OrderTest.php".into()])
    );
}

#[test]
fn test_selection_uses_psr4_mirrors_and_php_references() {
    let tree = Tree::new();
    tree.write(
        "composer.json",
        r#"{"autoload":{"psr-4":{"Shop\\":"lib/"}}}"#,
    );
    let invoice = tree.write(
        "lib/Billing/Invoice.php",
        "<?php namespace Shop\\Billing; class Invoice {}",
    );
    let other = tree.write(
        "lib/Orders/Invoice.php",
        "<?php namespace Shop\\Orders; class Invoice {}",
    );
    let unrelated = tree.write("lib/Other.php", "<?php class Other {}");
    let mirror = tree.write(
        "tests/Unit/Billing/InvoiceTest.php",
        "<?php class InvoiceTest {}",
    );
    let reference = tree.write(
        "tests/Feature/Payments.php",
        "<?php use Shop\\Billing\\Invoice as Bill; test('charges', fn () => new Bill);",
    );
    let grouped = tree.write(
        "tests/Feature/Grouped.php",
        r"<?php use Shop\Billing\{Invoice, Charge}; test('charges', fn () => new Invoice);",
    );
    tree.write(
        "tests/Unit/Orders/InvoiceTest.php",
        "<?php class InvoiceTest {}",
    );
    tree.write(
        "tests/Ignore.php",
        "<?php // use Shop\\Billing\\Invoice;\n $x = 'Invoice';",
    );
    let adapter = Ecosystems::from_env();
    let p = tree.project();
    assert_eq!(
        adapter.classify(&p, &invoice, &ChangedLines::All),
        FileRole::Source
    );
    assert_eq!(
        adapter.classify(&p, &reference, &ChangedLines::All),
        FileRole::Test
    );
    assert_eq!(
        adapter.select_tests(&p, &[invoice]).unwrap(),
        TestSelection::Targets(vec![
            "tests/Feature/Grouped.php".into(),
            "tests/Feature/Payments.php".into(),
            "tests/Unit/Billing/InvoiceTest.php".into()
        ])
    );
    assert_eq!(
        adapter.select_tests(&p, &[unrelated]).unwrap(),
        TestSelection::None
    );
    assert_eq!(
        adapter.select_mutants(&p, &[mirror, reference, grouped], &[other]),
        MutationSelection::Targets(vec!["lib/Billing/Invoice.php".into()])
    );
}
