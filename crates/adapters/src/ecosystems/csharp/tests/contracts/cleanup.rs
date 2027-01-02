use super::*;

#[test]
fn cleanup_removes_a_sarif_file_from_the_project_cache() {
    let tree = Fixture::new();
    let project = tree.project("Lib");
    let build = tree.tool("Lib", CheckKind::Lint);
    let file = commands::report_path(&build).unwrap();
    fs::write(&file, "{}").unwrap();

    CSharpEcosystem.cleanup_tool(&project, &build);

    assert!(!file.exists());
}

#[test]
fn cleanup_removes_a_trx_from_the_calling_projects_cache() {
    let tree = Fixture::new();
    let target = tree.tests("");
    let project = tree.project("Lib");
    let test = tree.tool("Lib", CheckKind::Test);
    let commands =
        CSharpEcosystem.specialize(&project, &test, &[target.to_string_lossy().into_owned()]);
    let scoped = commands
        .first()
        .expect("the test project should have a VSTest command");
    let args = scoped.command.expand_args(&[]);
    let dir = &args
        .windows(2)
        .find(|w| w[0] == "--results-directory")
        .unwrap()[1];
    let name = args
        .iter()
        .find_map(|a| a.strip_prefix("trx;LogFileName="))
        .unwrap();
    let file = Path::new(dir).join(name);
    fs::write(&file, "<TestRun/>").unwrap();

    CSharpEcosystem.cleanup_tool(&project, scoped);

    assert!(!file.exists());
}

fn build_writing(tree: &Fixture, file: &Path) -> Tool {
    let mut build = tree.tool("Lib", CheckKind::Lint);
    build.command.args = vec![Arg::Literal(format!(
        "-p:ErrorLog={}%2Cversion=2.1",
        file.display()
    ))];
    build
}

#[test]
fn cleanup_preserves_other_cache_files() {
    let tree = Fixture::new();
    let project = tree.project("Lib");
    let cache = crate::store::cache_dir::project_cache_dir(&project.root).unwrap();
    let file = cache.join("other.sarif");
    fs::write(&file, "keep").unwrap();
    let build = build_writing(&tree, &file);

    CSharpEcosystem.cleanup_tool(&project, &build);

    assert_eq!(fs::read_to_string(&file).unwrap(), "keep");
    fs::remove_file(file).unwrap();
}

#[test]
fn cleanup_preserves_matching_filenames_outside_the_project_cache() {
    let tree = Fixture::new();
    let file = tree.write("csharp-other.sarif", "keep");
    let build = build_writing(&tree, &file);

    CSharpEcosystem.cleanup_tool(&tree.project("Lib"), &build);

    assert_eq!(fs::read_to_string(&file).unwrap(), "keep");
}

#[test]
fn path_stryker_cleanup_removes_only_its_private_report_directory() {
    let tree = Fixture::new();
    tree.tests("");
    tree.exe("dotnet-stryker");
    let project = tree.project("Spec");
    let tool = tree.tool("Spec", CheckKind::Mutation);
    let targets = [tree.path("Lib/Foo.cs").to_string_lossy().into_owned()];
    let scoped = &CSharpEcosystem.specialize(&project, &tool, &targets)[0];
    let args = scoped.command.expand_args(&targets);
    let dir = PathBuf::from(&args.windows(2).find(|w| w[0] == "--output").unwrap()[1]);
    fs::create_dir_all(dir.join("reports")).unwrap();
    fs::write(dir.join("reports").join("mutation-report.json"), "{}").unwrap();

    CSharpEcosystem.cleanup_tool(&project, scoped);

    assert!(!dir.exists());
    assert!(dir.parent().unwrap().is_dir());
}
