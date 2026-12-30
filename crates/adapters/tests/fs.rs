//! Integration tests of the filesystem locator and the content hasher on real temp dirs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use hookah_adapters::fs::{FileHasher, FsLocator};
use hookah_application::ports::{ContentHasher, ProjectLocator};

fn temp_dir(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "fs-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dunce::canonicalize(dir).unwrap()
}

fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "").unwrap();
}

fn paths(found: Vec<hookah_domain::project::Manifest>) -> Vec<PathBuf> {
    found.into_iter().map(|m| m.path).collect()
}

#[test]
fn nested_roots_finds_manifest_directories_shallowest_first_within_the_depth() {
    let root = temp_dir("nested");
    touch(&root.join("Cargo.toml")); // the root itself is not nested
    touch(&root.join("b/package.json"));
    touch(&root.join("a/Cargo.toml"));
    touch(&root.join("a/deep/inner/Cargo.toml"));
    touch(&root.join("a/deep/inner/more/pyproject.toml")); // 4 levels down
    touch(&root.join("c/src/readme.md"));
    touch(&root.join("c/src/pkg/pyproject.toml")); // 3 levels down
    for skipped in ["node_modules", "target", ".hidden", "venv", "vendor"] {
        touch(&root.join(skipped).join("Cargo.toml"));
    }

    let loc = FsLocator::with_home(None);
    let found = loc.nested_roots(&root, 3).unwrap();
    assert_eq!(
        found,
        vec![
            root.join("a"),
            root.join("b"),
            root.join("a/deep/inner"),
            root.join("c/src/pkg"),
        ]
    );
    assert_eq!(
        loc.nested_roots(&root, 1).unwrap(),
        vec![root.join("a"), root.join("b")]
    );
    assert!(loc.nested_roots(&root, 0).unwrap().is_empty());
    assert!(
        loc.nested_roots(&root.join("missing"), 3)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn collects_manifests_up_to_the_git_root_inclusive() {
    let root = temp_dir("git");
    fs::create_dir_all(root.join("outer/.git")).unwrap();
    touch(&root.join("outer/package.json"));
    touch(&root.join("outer/pkg/pyproject.toml"));
    touch(&root.join("outer/pkg/src/Cargo.toml"));
    touch(&root.join("outer/pkg/src/lib.rs"));
    touch(&root.join("Cargo.toml")); // above the boundary

    let loc = FsLocator::with_home(None);
    let found = paths(
        loc.manifests_above(&root.join("outer/pkg/src/lib.rs"))
            .unwrap(),
    );
    assert_eq!(
        found,
        vec![
            root.join("outer/pkg/src/Cargo.toml"),
            root.join("outer/pkg/pyproject.toml"),
            root.join("outer/package.json"),
        ]
    );
}

#[test]
fn stops_before_home() {
    let home = temp_dir("home");
    touch(&home.join("package.json"));
    touch(&home.join("proj/Cargo.toml"));
    touch(&home.join("proj/a.rs"));

    let loc = FsLocator::with_home(Some(home.clone()));
    let found = paths(loc.manifests_above(&home.join("proj/a.rs")).unwrap());
    assert_eq!(found, vec![home.join("proj/Cargo.toml")]);
}

#[test]
fn deleted_file_walks_from_nearest_existing_ancestor() {
    let home = temp_dir("gone");
    touch(&home.join("proj/Cargo.toml"));

    let loc = FsLocator::with_home(Some(home.clone()));
    let found = paths(
        loc.manifests_above(&home.join("proj/removed/dir/x.rs"))
            .unwrap(),
    );
    assert_eq!(found, vec![home.join("proj/Cargo.toml")]);
}

#[test]
fn directory_named_like_a_manifest_is_ignored() {
    let home = temp_dir("dirname");
    fs::create_dir_all(home.join("proj/package.json")).unwrap();
    touch(&home.join("proj/a.ts"));

    let loc = FsLocator::with_home(Some(home.clone()));
    assert!(
        loc.manifests_above(&home.join("proj/a.ts"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn hash_is_stable_and_tracks_content() {
    let dir = temp_dir("hash");
    let file = dir.join("a.txt");
    fs::write(&file, "one").unwrap();
    let h = FileHasher.content_hash(&file).unwrap();
    assert_eq!(h, FileHasher.content_hash(&file).unwrap());
    fs::write(&file, "two").unwrap();
    assert_ne!(h, FileHasher.content_hash(&file).unwrap());
    fs::write(&file, "one").unwrap();
    assert_eq!(h, FileHasher.content_hash(&file).unwrap());
}

#[test]
fn hash_of_missing_file_is_an_error() {
    let dir = temp_dir("hash-missing");
    assert!(FileHasher.content_hash(&dir.join("nope")).is_err());
}

fn assert_nested_fragment_does_not_shadow_root(
    label: &str,
    manifest: &str,
    root_content: &str,
    nested_content: &str,
    source_rel: &str,
) {
    let root = temp_dir(label);
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(manifest), root_content).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src").join(manifest), nested_content).unwrap();
    fs::write(root.join(source_rel), "int main() { return 0; }\n").unwrap();

    let loc = FsLocator::with_home(None);
    let found = paths(loc.manifests_above(&root.join(source_rel)).unwrap());

    assert_eq!(found, vec![root.join(manifest)]);
}

#[test]
fn cmake_fragment_without_project_does_not_shadow_root_project() {
    assert_nested_fragment_does_not_shadow_root(
        "cmake-fragment",
        "CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.20)\nproject(demo)\nadd_subdirectory(src)\n",
        "add_library(demo_lib foo.cpp)\n",
        "src/foo.cpp",
    );
}

#[test]
fn meson_fragment_without_project_is_ignored_while_root_is_recognized() {
    assert_nested_fragment_does_not_shadow_root(
        "meson-fragment",
        "meson.build",
        "project('demo', 'cpp')\n",
        "executable('app', 'main.cpp')\n",
        "src/main.cpp",
    );
}

#[test]
fn hookah_toml_with_cpp_section_acts_as_standalone_manifest_only_without_stronger_cpp_manifest() {
    let standalone = temp_dir("cpp-hookah-standalone");
    fs::create_dir_all(standalone.join(".git")).unwrap();
    fs::write(
        standalone.join(".hookah.toml"),
        "[cpp]\nbuild_dir = \"build\"\n",
    )
    .unwrap();
    fs::write(standalone.join("foo.hpp"), "struct Foo {};\n").unwrap();

    let with_cmake = temp_dir("cpp-hookah-with-cmake");
    fs::create_dir_all(with_cmake.join(".git")).unwrap();
    fs::write(with_cmake.join("CMakeLists.txt"), "project(demo)\n").unwrap();
    fs::write(
        with_cmake.join(".hookah.toml"),
        "[cpp]\nbuild_dir = \"build\"\n",
    )
    .unwrap();
    fs::write(with_cmake.join("foo.cpp"), "int x = 1;\n").unwrap();

    let without_cpp = temp_dir("cpp-hookah-generic");
    fs::create_dir_all(without_cpp.join(".git")).unwrap();
    fs::write(
        without_cpp.join(".hookah.toml"),
        "[slop]\nmode = \"warn\"\n",
    )
    .unwrap();
    fs::write(without_cpp.join("foo.cpp"), "int x = 1;\n").unwrap();

    let loc = FsLocator::with_home(None);
    let standalone_found = loc.manifests_above(&standalone.join("foo.hpp")).unwrap();
    let with_cmake_found = loc.manifests_above(&with_cmake.join("foo.cpp")).unwrap();
    let without_cpp_found = loc.manifests_above(&without_cpp.join("foo.cpp")).unwrap();

    assert_eq!(
        paths(standalone_found),
        vec![standalone.join(".hookah.toml")]
    );
    assert_eq!(
        paths(with_cmake_found),
        vec![with_cmake.join("CMakeLists.txt")]
    );
    assert!(without_cpp_found.is_empty());
}

#[test]
fn nested_roots_skips_generated_cpp_build_directories() {
    let root = temp_dir("cpp-build-skip");
    fs::create_dir_all(root.join("cmake-build-debug")).unwrap();
    fs::write(root.join("cmake-build-debug/compile_commands.json"), "[]\n").unwrap();
    fs::create_dir_all(root.join("CMakeFiles")).unwrap();
    fs::write(root.join("CMakeFiles/compile_commands.json"), "[]\n").unwrap();
    fs::create_dir_all(root.join("_deps/gtest")).unwrap();
    fs::write(root.join("_deps/gtest/CMakeLists.txt"), "project(gtest)\n").unwrap();
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub/CMakeLists.txt"), "project(sub)\n").unwrap();

    let loc = FsLocator::with_home(None);
    let found = loc.nested_roots(&root, 3).unwrap();

    assert_eq!(found, vec![root.join("sub")]);
}

#[test]
fn nested_roots_skips_configured_custom_cpp_build_dir_and_keeps_sibling_project() {
    let root = temp_dir("cpp-custom-build-skip");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join("CMakeLists.txt"), "project(parent)\n").unwrap();
    fs::write(
        root.join(".hookah.toml"),
        "[cpp]\nbuild_dir = \"out/debug\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("out/debug")).unwrap();
    fs::write(root.join("out/debug/compile_commands.json"), "[]\n").unwrap();
    fs::create_dir_all(root.join("out/sibling")).unwrap();
    fs::write(
        root.join("out/sibling/CMakeLists.txt"),
        "project(sibling)\n",
    )
    .unwrap();

    let loc = FsLocator::with_home(None);
    let found = loc.nested_roots(&root, 3).unwrap();

    assert_eq!(found, vec![root.join("out/sibling")]);
}

#[test]
fn cmake_child_with_project_only_inside_function_does_not_claim_nested_root() {
    let root = temp_dir("cpp-fn-child");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(
        root.join("CMakeLists.txt"),
        "set(VAR foo\\()\nproject(parent LANGUAGES NONE)\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(
        root.join("sub/CMakeLists.txt"),
        "function(helper)\n  project(Other)\nendfunction()\n",
    )
    .unwrap();
    let src = root.join("sub/main.cpp");
    fs::write(&src, "int main() { return 0; }\n").unwrap();

    let loc = FsLocator::with_home(None);
    let manifests = loc.manifests_above(&src).unwrap();

    assert_eq!(paths(manifests), vec![root.join("CMakeLists.txt")]);
}
