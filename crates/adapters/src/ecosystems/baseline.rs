//! Whole-project targets for the session baseline.
//!
//! The baseline runs each Lint, Typecheck, and Architecture tool once over the whole project.
//! A tool that takes file targets (eslint, biome, ruff) gets the project root `.`. A tool whose
//! command already names the whole project gets no targets, because extra ones would add files
//! twice or sweep in generated directories:
//!
//! - Rust: `cargo clippy -p <package> ...` covers the package and its dependents; there is no
//!   target placeholder, so the targets are ignored.
//! - TypeScript: `tsc` runs by `tsconfig.json`, not by target, so the targets are ignored. The
//!   architecture tool (dependency-cruiser) gets `src` when the package has one, else `.`: it
//!   follows imports, and a bare `.` would walk `node_modules` and build output in projects whose
//!   config does not exclude them.
//! - Java: the lint and typecheck commands name the module and take no file targets, so the
//!   targets are ignored.
//! - Python: mypy already lists the top-level packages in its command; ty checks the whole
//!   project when invoked without file targets; import-linter reads its contracts from the config
//!   file. All three get no targets.

//! - C/C++: single-file TU tools (`clang-tidy`, `clang`) must never receive `.`; returns up to
//!   32 project-owned TUs from a validated `compile_commands.json`, or empty when none/over limit.

use hookah_application::ports::ToolchainDetector;
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::toolchain::Tool;

use crate::config::env::Host;

use super::node::detect::DEPCRUISE;
use super::python::detect::{IMPORT_LINTER, MYPY, TY};

/// The targets that make `tool` cover all of `project`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn targets(project: &Project, tool: &Tool) -> Vec<String> {
    targets_with_host(project, tool, &Host::from_process())
}

/// The targets that make `tool` cover all of `project`, resolving layered config via `host`.
pub fn targets_with_host(project: &Project, tool: &Tool, host: &Host) -> Vec<String> {
    match project.ecosystem {
        Ecosystem::Python if is_python_whole_project_tool(&tool.name) => vec![],
        Ecosystem::Node => node_targets(project, tool),
        Ecosystem::Cpp => super::cpp::CppEcosystem::baseline_targets_with_host(project, tool, host),
        Ecosystem::CSharp => super::csharp::CSharpEcosystem.baseline_targets(project, tool),
        Ecosystem::Php => super::php::PhpEcosystem::baseline_targets(project, tool),
        Ecosystem::Swift => super::swift::SwiftEcosystem::baseline(&project.root, tool).targets,
        Ecosystem::Java | Ecosystem::Rust | Ecosystem::Python => vec![".".to_string()],
    }
}

fn node_targets(project: &Project, tool: &Tool) -> Vec<String> {
    let target = if tool.name == DEPCRUISE && project.root.join("src").is_dir() {
        "src"
    } else {
        "."
    };
    vec![target.to_string()]
}

fn is_python_whole_project_tool(name: &str) -> bool {
    name == MYPY || name == TY || name == IMPORT_LINTER
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use hookah_domain::toolchain::{CheckKind, CommandSpec};

    use super::*;

    fn tool(name: &str, kind: CheckKind) -> Tool {
        Tool {
            name: name.into(),
            kind,
            command: CommandSpec::new(name, vec![], "/r", Duration::from_secs(1)),
        }
    }

    fn project(root: &std::path::Path, ecosystem: Ecosystem) -> Project {
        Project {
            root: root.into(),
            ecosystem,
            manifests: vec![],
        }
    }

    #[test]
    fn file_tools_get_the_project_root() {
        let p = project("/r".as_ref(), Ecosystem::Python);
        assert_eq!(targets(&p, &tool("ruff", CheckKind::Lint)), ["."]);
        let p = project("/r".as_ref(), Ecosystem::Node);
        assert_eq!(targets(&p, &tool("eslint", CheckKind::Lint)), ["."]);
        assert_eq!(targets(&p, &tool("tsc", CheckKind::Typecheck)), ["."]);
        let p = project("/r".as_ref(), Ecosystem::Rust);
        assert_eq!(targets(&p, &tool("clippy", CheckKind::Lint)), ["."]);
    }

    #[test]
    fn python_project_wide_tools_get_no_targets() {
        let p = project("/r".as_ref(), Ecosystem::Python);
        assert!(targets(&p, &tool("mypy", CheckKind::Typecheck)).is_empty());
        assert!(targets(&p, &tool("ty", CheckKind::Typecheck)).is_empty());
        assert!(targets(&p, &tool("import-linter", CheckKind::Architecture)).is_empty());
        // Another ecosystem's project with a tool of the same name is not special.
        let p = project("/r".as_ref(), Ecosystem::Node);
        assert_eq!(targets(&p, &tool("mypy", CheckKind::Typecheck)), ["."]);
        assert_eq!(targets(&p, &tool("ty", CheckKind::Typecheck)), ["."]);
    }

    #[test]
    fn dependency_cruiser_gets_src_when_it_exists() {
        let dir = std::env::temp_dir().join(format!("hookah-bt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let depcruise = tool("depcruise", CheckKind::Architecture);
        let p = project(&dir, Ecosystem::Node);
        assert_eq!(targets(&p, &depcruise), ["."]);
        fs::create_dir(dir.join("src")).unwrap();
        assert_eq!(targets(&p, &depcruise), ["src"]);
        assert_eq!(targets(&p, &tool("eslint", CheckKind::Lint)), ["."]);
        let p = project(&dir, Ecosystem::Python);
        assert_eq!(targets(&p, &depcruise), ["."]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cpp_tools_never_receive_project_root_dot_as_baseline_target() {
        let p = project("/r".as_ref(), Ecosystem::Cpp);

        let tidy_targets = targets(&p, &tool("clang-tidy", CheckKind::Lint));
        let clang_targets = targets(&p, &tool("clang", CheckKind::Typecheck));

        assert!(tidy_targets.is_empty());
        assert!(clang_targets.is_empty());
    }

    #[test]
    fn cpp_baseline_returns_bounded_project_tus_and_skips_when_over_limit() {
        let dir = std::env::temp_dir().join(format!("hookah-bt-cpp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("build")).unwrap();
        let root = dunce::canonicalize(&dir).unwrap();
        let build = root.join("build");
        let small = serde_json::json!([
            {
                "directory": build.to_string_lossy(),
                "file": root.join("src/b.cpp").to_string_lossy(),
                "arguments": ["clang++", "src/b.cpp"]
            },
            {
                "directory": build.to_string_lossy(),
                "file": root.join("src/a.cpp").to_string_lossy(),
                "arguments": ["clang++", "src/a.cpp"]
            }
        ]);
        fs::write(build.join("compile_commands.json"), small.to_string()).unwrap();
        let p = project(&root, Ecosystem::Cpp);

        let tidy_small = targets(&p, &tool("clang-tidy", CheckKind::Lint));
        let fmt_small = targets(&p, &tool("clang-format", CheckKind::Format));

        let large: Vec<_> = (0..33)
            .map(|i| {
                serde_json::json!({
                    "directory": build.to_string_lossy(),
                    "file": root.join(format!("src/f{i}.cpp")).to_string_lossy(),
                    "arguments": ["clang++", format!("src/f{i}.cpp")]
                })
            })
            .collect();
        fs::write(
            build.join("compile_commands.json"),
            serde_json::Value::Array(large).to_string(),
        )
        .unwrap();
        let tidy_large = targets(&p, &tool("clang-tidy", CheckKind::Lint));
        let _ = fs::remove_dir_all(&root);

        assert_eq!(tidy_small, vec!["src/a.cpp", "src/b.cpp"]);
        assert!(fmt_small.is_empty());
        assert!(tidy_large.is_empty());
    }
}
