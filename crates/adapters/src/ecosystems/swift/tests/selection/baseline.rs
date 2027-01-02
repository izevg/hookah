use super::*;

#[test]
fn swift_detector_enumerates_files_for_a_lint_baseline() {
    let f = Fixture::new();
    let detector = SwiftEcosystem::new(Arc::new(offline()), CacheConfig::disabled());
    let tool = f.tool("swiftlint", CheckKind::Lint);
    f.write(&["Main.swift"], "");

    let targets = detector.baseline_targets(&f.project, &tool);

    assert_eq!(targets, ["Main.swift", "Package.swift"]);
}

#[test]
fn registry_routes_swift_lint_to_file_discovery() {
    let f = Fixture::new();
    let tool = f.tool("swift format lint", CheckKind::Lint);
    f.write(&["App.swift"], "");

    let targets = f.registry.baseline_targets(&f.project, &tool);

    assert_eq!(targets, ["App.swift", "Package.swift"]);
}

#[test]
fn custom_typecheck_has_no_swift_build_baseline() {
    let f = Fixture::new();
    let tool = f.tool("custom", CheckKind::Typecheck);

    let targets = f.registry.baseline_targets(&f.project, &tool);

    assert!(targets.is_empty());
}

#[test]
fn swift_build_name_alone_cannot_select_the_build_baseline() {
    let f = Fixture::new();
    let tool = f.tool("swift build", CheckKind::Format);

    let targets = f.registry.baseline_targets(&f.project, &tool);

    assert!(targets.is_empty());
}

#[test]
fn excluded_start_directory_is_not_traversed() {
    let f = Fixture::new();
    f.write(&["Pods", "Dependency.swift"], "");

    let paths = files::walk(&f.project.root, Path::new("Pods")).unwrap();

    assert!(paths.is_empty());
}

#[test]
fn traversal_cannot_start_outside_the_package() {
    let f = Fixture::new();
    let outside = native(&["..", "Outside"]);
    fs::create_dir(f.project.root.join(&outside)).unwrap();
    fs::write(f.project.root.join(&outside).join("X.swift"), "").unwrap();

    let paths = files::walk(&f.project.root, &outside).unwrap();

    assert!(paths.is_empty());
}

#[cfg(unix)]
#[test]
fn traversal_does_not_follow_a_symlinked_start_directory() {
    let f = Fixture::new();
    f.write(&["Real", "Source.swift"], "");
    std::os::unix::fs::symlink(f.path(&["Real"]), f.path(&["Link"])).unwrap();

    let paths = files::walk(&f.project.root, Path::new("Link")).unwrap();

    assert!(paths.is_empty());
}
