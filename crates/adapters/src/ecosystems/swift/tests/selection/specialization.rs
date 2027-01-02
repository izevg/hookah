use super::*;

fn muter(f: &Fixture, config: &str) -> Tool {
    f.exe("muter");
    f.write(&[config], r#"{"executable":"swift","arguments":["test"]}"#);
    commands::detect(&f.project.root, &f.host(), &Runner::new(0, ""))
        .of_kind(CheckKind::Mutation)
        .next()
        .unwrap()
        .clone()
}

#[test]
fn muter_uses_a_package_relative_source_even_for_an_absolute_input() {
    let f = Fixture::new();
    let tool = muter(&f, "muter.conf.yml");
    let absolute = f.path(&["Sources", "Core", "A.swift"]);
    let rel = native(&["Sources", "Core", "A.swift"]);

    let scoped = f.specialize(&tool, &[absolute.to_str().unwrap()]);

    assert_eq!(scoped.len(), 1);
    assert_eq!(
        scoped[0].command.expand_args(&["unused.swift".into()]),
        [
            "run",
            "--format",
            "json",
            "--skip-update-check",
            "--skip-coverage",
            "--configuration",
            f.path(&["muter.conf.yml"]).to_str().unwrap(),
            "--files-to-mutate",
            rel.to_str().unwrap(),
        ]
    );
}

#[test]
fn muter_repeats_the_option_for_each_local_source() {
    let f = Fixture::new();
    let tool = muter(&f, "muter.conf.yml");
    let a = native(&["Sources", "Core", "A.swift"]);
    let b = native(&["Sources", "Core", "Second File.swift"]);
    let outside = f.temp.join("Outside.swift");
    let generated = native(&[".build", "Generated.swift"]);

    let scoped = f.specialize(
        &tool,
        &[
            a.to_str().unwrap(),
            outside.to_str().unwrap(),
            generated.to_str().unwrap(),
            b.to_str().unwrap(),
        ],
    );

    assert_eq!(scoped.len(), 1);
    assert_eq!(
        &scoped[0].command.expand_args(&[])[7..],
        [
            "--files-to-mutate",
            a.to_str().unwrap(),
            "--files-to-mutate",
            b.to_str().unwrap(),
        ]
    );
}

#[test]
fn muter_receives_a_private_yaml_copy_of_the_json_configuration() {
    let f = Fixture::new();
    let tool = muter(&f, "muter.conf.json");
    let config = f.path(&["muter.conf.json"]);

    let scoped = f.specialize(&tool, &["X.swift"]);

    let copy = PathBuf::from(&scoped[0].command.expand_args(&[])[6]);
    assert!(copy.starts_with(crate::store::cache_dir::project_cache_dir(&f.project.root).unwrap()));
    assert!(copy.ends_with("muter.conf.yml"));
    assert_eq!(fs::read(copy).unwrap(), fs::read(config).unwrap());
    f.registry.cleanup_tool(&f.project, &scoped[0]);
}

#[test]
fn muter_cleanup_removes_the_private_config_only() {
    let f = Fixture::new();
    let tool = muter(&f, "muter.conf.json");
    let scoped = f.specialize(&tool, &["X.swift"]);
    let copy = PathBuf::from(&scoped[0].command.expand_args(&[])[6]);

    f.registry.cleanup_tool(&f.project, &scoped[0]);

    assert!(!copy.exists());
    assert!(!copy.parent().unwrap().exists());
    assert!(f.path(&["muter.conf.json"]).is_file());
}

#[test]
fn muter_cleanup_does_not_remove_package_yaml() {
    let f = Fixture::new();
    let tool = muter(&f, "muter.conf.yml");
    let scoped = f.specialize(&tool, &["X.swift"]);

    f.registry.cleanup_tool(&f.project, &scoped[0]);

    assert!(f.path(&["muter.conf.yml"]).is_file());
}

#[test]
fn invalid_json_never_falls_back_to_an_unconfigured_run() {
    let f = Fixture::new();
    let tool = muter(&f, "muter.conf.json");
    f.write(&["muter.conf.json"], "{");

    let scoped = f.specialize(&tool, &["X.swift"]);

    assert!(scoped.is_empty());
}

#[test]
fn muter_never_runs_unscoped_for_empty_input() {
    let f = Fixture::new();
    let tool = muter(&f, "muter.conf.yml");

    let scoped = f.specialize(&tool, &[]);

    assert!(scoped.is_empty());
}

#[test]
fn muter_skips_an_entirely_excluded_selection() {
    let f = Fixture::new();
    let tool = muter(&f, "muter.conf.yml");
    let generated = native(&["DerivedData", "Generated.swift"]);

    let scoped = f.specialize(&tool, &[generated.to_str().unwrap(), "Notes.md"]);

    assert!(scoped.is_empty());
}

fn lint_scope(name: &str) {
    let f = Fixture::new();
    let mut tool = f.tool(name, CheckKind::Lint);
    tool.command.args = vec![Arg::Literal("lint".into()), Arg::Targets];
    let source = native(&["Sources", "Core", "X.swift"]);
    let outside = f.temp.join("External.swift");
    let excluded = native(&["Carthage", "Y.swift"]);

    let scoped = f.specialize(
        &tool,
        &[
            source.to_str().unwrap(),
            outside.to_str().unwrap(),
            excluded.to_str().unwrap(),
        ],
    );

    assert_eq!(scoped.len(), 1);
    assert_eq!(
        scoped[0].command.expand_args(&["ignored.swift".into()]),
        ["lint", f.project.root.join(source).to_str().unwrap()]
    );
}

#[test]
fn swiftlint_checks_only_local_sources() {
    lint_scope("swiftlint");
}

#[test]
fn apple_lint_checks_only_local_sources() {
    lint_scope("swift format lint");
}
