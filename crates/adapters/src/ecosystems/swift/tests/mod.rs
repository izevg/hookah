#![allow(clippy::unwrap_used, clippy::expect_used)]
mod discovery;
mod reports;
mod selection;

use super::*;
use crate::ecosystems::Ecosystems;
use hookah_application::ports::CheckRunner;
use hookah_domain::{project::Ecosystem, toolchain::CommandSpec};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

const MANIFEST: &str = r#"
.target(name: "Core"),
.executableTarget(name: "CLI", dependencies: ["Core"]),
.testTarget(name: "Unit", dependencies: [.target(name: "Core")], path: "Checks"),
.testTarget(name: "OtherTests", dependencies: ["CLI"])
"#;

struct Fixture {
    temp: PathBuf,
    project: Project,
    registry: Ecosystems,
}

fn native(parts: &[&str]) -> PathBuf {
    parts.iter().collect()
}

fn offline() -> Host {
    Host {
        windows: cfg!(windows),
        var: Box::new(|_| None),
    }
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let temp = std::env::temp_dir().join(format!(
            "hookah-swift-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&temp).unwrap();
        let temp = dunce::canonicalize(temp).unwrap();
        let root = temp
            .join("Pods")
            .join("Integration")
            .join("Tests")
            .join("App");
        let project = Project {
            root,
            ecosystem: Ecosystem::Swift,
            manifests: vec![],
        };
        let registry = Ecosystems::with_cache_and_host(CacheConfig::disabled(), offline());
        let fixture = Self {
            temp,
            project,
            registry,
        };
        fixture.write(&["Package.swift"], MANIFEST);
        fixture
    }

    fn path(&self, parts: &[&str]) -> PathBuf {
        self.project.root.join(native(parts))
    }

    fn write(&self, parts: &[&str], text: &str) -> PathBuf {
        let file = self.path(parts);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
        file
    }

    fn exe(&self, name: &str) {
        let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        let file = self.write(&[&exe], "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = file;
    }

    fn host(&self) -> Host {
        let bin = self.project.root.to_string_lossy().into_owned();
        let home = self.temp.to_string_lossy().into_owned();
        Host {
            windows: cfg!(windows),
            var: Box::new(move |key| match key {
                "PATH" => Some(bin.clone()),
                "HOME" | "USERPROFILE" => Some(home.clone()),
                _ => None,
            }),
        }
    }

    fn tool(&self, name: &str, kind: CheckKind) -> Tool {
        Tool {
            name: name.into(),
            kind,
            command: CommandSpec::new(name, vec![], &self.project.root, Duration::from_secs(1)),
        }
    }

    fn specialize(&self, tool: &Tool, targets: &[&str]) -> Vec<Tool> {
        self.registry.specialize(
            &self.project,
            tool,
            &targets.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.temp);
    }
}

struct Runner {
    code: i32,
    stdout: &'static str,
    calls: std::cell::RefCell<Vec<CommandSpec>>,
}

impl Runner {
    fn new(code: i32, stdout: &'static str) -> Self {
        Self {
            code,
            stdout,
            calls: Default::default(),
        }
    }
}

impl CheckRunner for Runner {
    fn run(&self, spec: &CommandSpec, _: &[String]) -> Result<ProcessOutput, PortError> {
        self.calls.borrow_mut().push(spec.clone());
        Ok(ProcessOutput {
            exit_code: Some(self.code),
            stdout: self.stdout.into(),
            ..Default::default()
        })
    }
}
