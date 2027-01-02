mod symbols;

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use hookah_domain::project::Ecosystem;
use hookah_domain::toolchain::{MutationSelection, TestSelection};

use super::config::Config;
use symbols::Symbols;

pub(super) fn is_test(path: &Path) -> bool {
    hookah_domain::session::is_test_path(path, Ecosystem::Php)
}

fn is_pest_bootstrap(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == "Pest.php")
}

pub(super) fn tests(root: &Path, changed: &[PathBuf]) -> TestSelection {
    let config = Config::load(root);
    let changed = changed
        .iter()
        .filter_map(|file| relative(root, file))
        .filter(|path| !is_pest_bootstrap(path));
    let (tests, sources): (Vec<_>, Vec<_>) = changed.partition(|file| is_test(file));
    let mut selected: BTreeSet<_> = tests
        .into_iter()
        .filter(|path| root.join(path).is_file())
        .collect();
    if !sources.is_empty() {
        let source_roots = source_roots(&config);
        let sources: Vec<_> = sources
            .into_iter()
            .map(|path| PhpFile::read(root, path))
            .collect();
        for path in test_files(&config)
            .into_iter()
            .filter(|path| !is_pest_bootstrap(path))
        {
            let test = PhpFile::read(root, path);
            if sources
                .iter()
                .any(|source| related(source, &test, &source_roots))
            {
                selected.insert(test.path);
            }
        }
    }
    TestSelection::from_targets(selected.into_iter().map(render).collect())
}

pub(super) fn mutants(root: &Path, changed_tests: &[PathBuf]) -> MutationSelection {
    let config = Config::load(root);
    let tests: Vec<_> = changed_tests
        .iter()
        .filter_map(|file| relative(root, file))
        .filter(|file| is_test(file) && !is_pest_bootstrap(file) && root.join(file).is_file())
        .map(|file| PhpFile::read(root, file))
        .collect();
    if tests.is_empty() {
        return MutationSelection::None;
    }
    let source_roots = source_roots(&config);
    let source_paths = php_files(&config, &[PathBuf::new()]);
    let selected = source_paths
        .into_iter()
        .filter(|path| !is_test(path))
        .filter_map(|path| {
            let source = PhpFile::read(root, path);
            tests
                .iter()
                .any(|test| related(&source, test, &source_roots))
                .then_some(source.path)
        })
        .map(render)
        .filter(|path| !path.contains(','))
        .collect();
    MutationSelection::from_targets(selected)
}

pub(super) fn project_paths(root: &Path) -> Vec<String> {
    php_files(&Config::load(root), &[PathBuf::new()])
        .into_iter()
        .map(render)
        .collect()
}

fn relative(root: &Path, path: &Path) -> Option<PathBuf> {
    let path = if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };
    if !Ecosystem::Php.can_check(path) {
        return None;
    }
    super::config::project_relative(path.to_str()?)
}

fn render(path: PathBuf) -> String {
    path.iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn source_roots(config: &Config<'_>) -> Vec<PathBuf> {
    let mut roots: Vec<_> = config.psr4_roots(false).collect();
    roots.extend(["src", "app", "lib"].map(PathBuf::from));
    roots.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    roots
}

fn test_files(config: &Config<'_>) -> BTreeSet<PathBuf> {
    let mut roots: Vec<_> = config.psr4_roots(true).collect();
    roots.extend(["tests", "test"].map(PathBuf::from));
    let mut files = php_files(config, &roots);
    // Also allow conventional *Test.php files in a flat project.
    if let Ok(entries) = fs::read_dir(config.root) {
        files.extend(entries.flatten().filter_map(|entry| {
            let path = PathBuf::from(entry.file_name());
            (is_test(&path) && entry.file_type().is_ok_and(|kind| kind.is_file())).then_some(path)
        }));
    }
    files
}

fn php_files(config: &Config<'_>, roots: &[PathBuf]) -> BTreeSet<PathBuf> {
    let vendor = config
        .composer
        .pointer("/config/vendor-dir")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("vendor");
    let vendor = super::config::project_relative(vendor).filter(|p| !p.as_os_str().is_empty());
    let bin = config
        .bin_dir
        .strip_prefix(config.root)
        .ok()
        .filter(|p| !p.as_os_str().is_empty());
    let mut directories = roots.to_vec();
    let mut visited = BTreeSet::new();
    let mut files = BTreeSet::new();
    while let Some(dir) = directories.pop() {
        if !visited.insert(dir.clone()) {
            continue;
        }
        for (entry, path) in directory_entries(config.root, &dir, vendor.as_deref(), bin) {
            if let Ok(kind) = entry.file_type() {
                if kind.is_dir()
                    && descend(config.root, &path, &entry.file_name().to_string_lossy())
                {
                    directories.push(path);
                } else if kind.is_file() && Ecosystem::Php.can_check(&path) {
                    files.insert(path);
                }
            }
        }
    }
    files
}

fn directory_entries<'a>(
    root: &Path,
    dir: &'a Path,
    vendor: Option<&'a Path>,
    bin: Option<&'a Path>,
) -> impl Iterator<Item = (fs::DirEntry, PathBuf)> + 'a {
    fs::read_dir(root.join(dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(move |entry| {
            let name = entry.file_name();
            let path = dir.join(&name);
            let visible = !name.to_string_lossy().starts_with('.');
            (visible && vendor != Some(&path) && bin != Some(&path)).then_some((entry, path))
        })
}

fn descend(root: &Path, path: &Path, name: &str) -> bool {
    let directory = root.join(path);
    !matches!(name, "vendor" | "node_modules" | "build" | "coverage")
        && !directory.join("composer.json").is_file()
        && !directory.join("mago.toml").is_file()
}

struct PhpFile {
    path: PathBuf,
    symbols: Symbols,
}

impl PhpFile {
    fn read(root: &Path, path: PathBuf) -> Self {
        let symbols = fs::read_to_string(root.join(&path))
            .ok()
            .map_or_else(Symbols::default, |text| Symbols::read(&text));
        Self { path, symbols }
    }
}

fn related(source: &PhpFile, test: &PhpFile, roots: &[PathBuf]) -> bool {
    let Some(stem) = source.path.file_stem().and_then(|name| name.to_str()) else {
        return false;
    };
    let suffix = roots
        .iter()
        .find_map(|root| source.path.strip_prefix(root).ok())
        .unwrap_or(&source.path);
    let expected = suffix.with_file_name(format!("{stem}Test.php"));
    let test_path = test
        .path
        .iter()
        .skip_while(|part| *part != "test" && *part != "tests")
        .skip(1)
        .collect::<PathBuf>();
    let test_path = if test_path.as_os_str().is_empty() {
        &test.path
    } else {
        &test_path
    };
    let mirror = test_path == &expected
        || ["Unit", "Feature"].iter().any(|tier| {
            test_path
                .strip_prefix(tier)
                .is_ok_and(|path| path == expected)
        })
        || ["", "Unit", "Feature"]
            .iter()
            .any(|tier| test_path == &Path::new(tier).join(format!("{stem}Test.php")));
    mirror || test.symbols.references(&source.symbols, stem)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "hookah-php-select-{}-{}",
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
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn is_test_recognizes_root_test_files_and_pest_bootstrap() {
        assert!(is_test(Path::new("OrderTest.php")));
        assert!(is_test(Path::new("Pest.php")));
        assert!(!is_test(Path::new("src/Order.php")));
    }

    #[test]
    fn test_files_includes_flat_test_files_and_excludes_sources_and_dirs() {
        let dir = Dir::new();
        dir.write("OrderTest.php", "<?php class OrderTest {}");
        dir.write("Order.php", "<?php class Order {}");
        fs::create_dir_all(dir.0.join("DirTest.php")).unwrap();
        let config = Config::load(&dir.0);
        assert_eq!(
            test_files(&config),
            BTreeSet::from([PathBuf::from("OrderTest.php")])
        );
    }

    #[test]
    fn php_files_skips_hidden_custom_vendor_and_custom_bin_dirs() {
        let dir = Dir::new();
        dir.write(
            "composer.json",
            r#"{"config":{"vendor-dir":"deps","bin-dir":"tools/bin"}}"#,
        );
        dir.write("src/App.php", "<?php class App {}");
        dir.write(".hidden/Secret.php", "<?php class Secret {}");
        dir.write("deps/Pkg.php", "<?php class Pkg {}");
        dir.write("tools/bin/cli.php", "<?php echo 1;");
        let config = Config::load(&dir.0);
        assert_eq!(
            php_files(&config, &[PathBuf::new()]),
            BTreeSet::from([PathBuf::from("src/App.php")])
        );
    }

    #[test]
    fn related_matches_nested_test_roots_without_stripping_non_matching_dirs() {
        let roots = vec![PathBuf::from("src")];
        let source = PhpFile {
            path: PathBuf::from("src/Billing/Invoice.php"),
            symbols: Symbols::read("<?php namespace Shop\\Billing; class Invoice {}"),
        };
        let make_test = |path: &str| PhpFile {
            path: PathBuf::from(path),
            symbols: Symbols::read(""),
        };

        assert!(related(
            &source,
            &make_test("packages/billing/tests/Billing/InvoiceTest.php"),
            &roots
        ));
        assert!(related(
            &source,
            &make_test("packages/billing/test/Billing/InvoiceTest.php"),
            &roots
        ));
        assert!(!related(
            &source,
            &make_test("tests/Orders/InvoiceTest.php"),
            &roots
        ));
        assert!(!related(
            &source,
            &make_test("test/Orders/InvoiceTest.php"),
            &roots
        ));
    }
}
