#![allow(clippy::unwrap_used, clippy::expect_used)]
mod discovery;
mod reports;
mod selection;
use super::*;
use hookah_domain::toolchain::Tool;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "hookah-csharp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join(".git")).unwrap();
        let tree = Self(dunce::canonicalize(root).unwrap());
        tree.write("Lib/Lib.csproj", "<Project/>");
        tree.write("Lib/Foo.cs", "class Foo {}");
        tree
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.0.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn project(&self, dir: &str) -> Project {
        Project {
            root: self.0.join(dir),
            ecosystem: Ecosystem::CSharp,
            manifests: vec![],
        }
    }

    fn tests(&self, features: &str) -> PathBuf {
        let xml = format!(
            r#"<Project>
            <ItemGroup>
                <ProjectReference Include="..\Lib\Lib.csproj"/>
                <PackageReference Include="xunit"/>
            </ItemGroup>
            {features}
        </Project>"#
        );
        self.write("Spec/Spec.csproj", &xml)
    }

    fn host(&self) -> Host {
        let path = self.0.to_string_lossy().into_owned();
        Host {
            windows: cfg!(windows),
            var: Box::new(move |key| (key == "PATH").then(|| path.clone())),
        }
    }

    fn exe(&self, name: &str) {
        let path = self.write(&format!("{name}{}", std::env::consts::EXE_SUFFIX), "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        #[cfg(not(unix))]
        assert!(path.is_file());
    }

    fn tool(&self, dir: &str, kind: CheckKind) -> Tool {
        self.exe("dotnet");
        let chain = commands::detect(&self.project(dir), &self.host());
        chain.of_kind(kind).next().unwrap().clone()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn missing_sdk_does_not_configure_a_build() {
    let tree = Fixture::new();

    let chain = commands::detect(&tree.project("Lib"), &tree.host());

    assert!(chain.is_empty());
}

#[test]
fn discovered_test_project_uses_the_project_role_even_for_helpers() {
    let tree = Fixture::new();
    tree.tests("");
    let project = tree.project("Spec");

    let role = CSharpEcosystem.classify(
        &project,
        &project.root.join("Helper.cs"),
        &ChangedLines::All,
    );

    assert_eq!(role, FileRole::Test);
}

#[test]
fn baseline_build_takes_no_raw_source_arguments() {
    let tree = Fixture::new();
    let project = tree.project("Lib");
    let build = tree.tool("Lib", CheckKind::Lint);

    let targets = CSharpEcosystem.baseline_targets(&project, &build);

    assert!(targets.is_empty());
}

#[test]
fn path_classification_stops_at_the_project_directory() {
    let tree = Fixture::new();
    let project = tree.project("tests/Lib");
    let source = project.root.join("Billing.cs");

    let role = CSharpEcosystem.classify(&project, &source, &ChangedLines::All);

    assert_eq!(role, FileRole::Source);
}

#[test]
fn explicit_false_overrides_an_inherited_test_flag() {
    let tree = Fixture::new();
    tree.write(
        "Directory.Build.props",
        "<Project><IsTestProject>true</IsTestProject></Project>",
    );
    tree.tests("<IsTestProject>false</IsTestProject>");

    let spec = CsProject::owner(&tree.project("Spec")).unwrap();

    assert!(!spec.test());
}

#[test]
fn path_stryker_cleanup_removes_only_its_private_report_directory() {
    let tree = Fixture::new();
    tree.tests("");
    tree.exe("dotnet-stryker");
    let project = tree.project("Spec");
    let tool = tree.tool("Spec", CheckKind::Mutation);
    let targets = [tree.0.join("Lib/Foo.cs").to_string_lossy().into_owned()];
    let scoped = &CSharpEcosystem.specialize(&project, &tool, &targets)[0];
    let dir = commands::report_path(scoped).unwrap();
    fs::create_dir_all(dir.join("reports")).unwrap();
    fs::write(dir.join("reports/mutation-report.json"), "{}").unwrap();

    CSharpEcosystem.cleanup_tool(&project, scoped);

    assert!(!dir.exists());
    assert!(dir.parent().unwrap().is_dir());
}
