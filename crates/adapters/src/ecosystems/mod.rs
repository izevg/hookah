//! Ecosystem adapters.
//!
//! [`Ecosystems`] is the registry: it sends each [`ToolchainDetector`] call to the module of the
//! project's ecosystem. Each module implements toolchain detection, tool-output parsing into
//! findings, and related-test selection.
//!
//! Rust toolchain detection goes through the detection [`cache`]: the result is kept between hook
//! calls until one of the inputs that the Rust module declares changes.

mod baseline;
pub mod cpp;
pub mod csharp;
pub mod java;
pub mod node;
pub(crate) mod output;
pub mod php;
pub mod python;
pub mod rust;
pub mod swift;
#[cfg(test)]
mod testing;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hookah_application::error::PortError;
use hookah_application::ports::{
    BaselineTargets, ParseOutcome, ProcessOutput, TestSelectionOutcome, ToolchainDetector,
};
use hookah_domain::finding::Finding;
use hookah_domain::project::{Ecosystem, Project};
use hookah_domain::session::{ChangedLines, FileRole};
use hookah_domain::toolchain::{
    CheckKind, MutationSelection, Specialization, TestPreparation, TestSelection, Tool, Toolchain,
};

use crate::config::env::{self, Host};
pub use crate::slop::external as external_slop;
pub use crate::store::detection_cache as cache;
use cache::{CacheConfig, Origin, detect_cached};
use cpp::CppEcosystem;
use csharp::CSharpEcosystem;
use java::JavaEcosystem;
use node::NodeEcosystem;
use php::PhpEcosystem;
use python::PythonEcosystem;
use rust::RustEcosystem;
use swift::SwiftEcosystem;

/// Registry of all ecosystem detectors.
pub struct Ecosystems {
    cpp: CppEcosystem,
    csharp: CSharpEcosystem,
    java: JavaEcosystem,
    node: NodeEcosystem,
    python: PythonEcosystem,
    php: PhpEcosystem,
    rust: RustEcosystem,
    swift: SwiftEcosystem,
    cache: CacheConfig,
    host: Arc<Host>,
}

impl fmt::Debug for Ecosystems {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ecosystems")
            .field("cache", &self.cache)
            .finish_non_exhaustive()
    }
}

impl Ecosystems {
    /// Creates the registry for the running process; the cache follows the environment (`HOOKAH_NO_CACHE`).
    pub fn from_env() -> Self {
        Self::with_cache(CacheConfig::from_env())
    }

    /// Creates the registry with an explicit cache configuration.
    pub fn with_cache(cache: CacheConfig) -> Self {
        Self::with_cache_and_host(cache, Host::from_process())
    }

    /// Creates the registry with explicit cache and host environment lookup.
    pub fn with_cache_and_host(cache: CacheConfig, host: Host) -> Self {
        let host = Arc::new(host);
        Self {
            cpp: CppEcosystem::with_host(Arc::clone(&host)),
            csharp: CSharpEcosystem,
            java: JavaEcosystem::new(),
            node: NodeEcosystem::new(),
            python: PythonEcosystem::new(),
            php: PhpEcosystem,
            rust: RustEcosystem::with_cache(cache.clone()),
            swift: SwiftEcosystem::new(Arc::clone(&host), cache.clone()),
            cache,
            host,
        }
    }

    /// Like [`ToolchainDetector::detect`], and says whether the result came from the cache. Only
    /// Rust detection is cached (it runs `cargo`, about 40 ms); Node, Python, Java, and PHP detection
    /// reads a few small files and costs about as much as starting the process, so caching it
    /// would add risk for no gain. To cache
    /// another ecosystem, give it a `detection_inputs` and `derived_inputs` like Rust's and add an
    /// arm here.
    pub fn detect_traced(&self, project: &Project) -> Result<(Toolchain, Origin), PortError> {
        let extra = self.detect_external_slop_for(project);
        let primary = if project.ecosystem != Ecosystem::Rust || !self.cache.enabled() {
            self.detect_uncached(project)
                .map(|toolchain| (toolchain, Origin::Off))
        } else {
            detect_cached(
                &self.cache,
                project,
                &self.rust.detection_inputs(project),
                || {
                    let toolchain = self.detect_uncached(project)?;
                    Ok((toolchain, self.rust.derived_inputs(project)))
                },
            )
        };
        match primary {
            Ok((mut toolchain, origin)) => {
                toolchain.extend(extra.tools, extra.missing);
                Ok((toolchain, origin))
            }
            Err(err) if extra.tools.is_empty() && extra.missing.is_empty() => Err(err),
            Err(err) => {
                let toolchain = Toolchain::new(extra.tools)
                    .with_missing(extra.missing)
                    .with_detection_error(format!("primary toolchain detection failed: {err}"));
                Ok((toolchain, Origin::Off))
            }
        }
    }

    fn detect_external_slop_for(&self, project: &Project) -> external_slop::DetectedExternal {
        let external_config = env::resolve(&project.root, &self.host).slop.config.external;
        let path_dirs = (self.host.var)("PATH")
            .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
            .unwrap_or_default();
        let uv_env = (self.host.var)("UV_PROJECT_ENVIRONMENT")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        external_slop::detect(project, &external_config, &path_dirs, uv_env.as_deref())
    }

    fn detector(&self, ecosystem: Ecosystem) -> &dyn ToolchainDetector {
        match ecosystem {
            Ecosystem::Cpp => &self.cpp,
            Ecosystem::CSharp => &self.csharp,
            Ecosystem::Java => &self.java,
            Ecosystem::Rust => &self.rust,
            Ecosystem::Node => &self.node,
            Ecosystem::Python => &self.python,
            Ecosystem::Php => &self.php,
            Ecosystem::Swift => &self.swift,
        }
    }

    fn detect_uncached(&self, project: &Project) -> Result<Toolchain, PortError> {
        if project.ecosystem == Ecosystem::CSharp {
            return Ok(CSharpEcosystem::detect_with_host(project, &self.host));
        }
        self.detector(project.ecosystem).detect(project)
    }
}

impl ToolchainDetector for Ecosystems {
    fn detect(&self, project: &Project) -> Result<Toolchain, PortError> {
        self.detect_traced(project).map(|(toolchain, _)| toolchain)
    }

    fn detect_external_slop(&self, project: &Project) -> Result<Toolchain, PortError> {
        let extra = self.detect_external_slop_for(project);
        Ok(Toolchain::new(extra.tools).with_missing(extra.missing))
    }

    fn classify(&self, project: &Project, file: &Path, changed: &ChangedLines) -> FileRole {
        self.detector(project.ecosystem)
            .classify(project, file, changed)
    }

    fn select_mutants(
        &self,
        project: &Project,
        changed_tests: &[PathBuf],
        changed_sources: &[PathBuf],
    ) -> MutationSelection {
        self.detector(project.ecosystem)
            .select_mutants(project, changed_tests, changed_sources)
    }

    fn select_tests(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelection, PortError> {
        self.detector(project.ecosystem)
            .select_tests(project, changed)
    }

    fn select_tests_with_coverage(
        &self,
        project: &Project,
        changed: &[PathBuf],
    ) -> Result<TestSelectionOutcome, PortError> {
        self.detector(project.ecosystem)
            .select_tests_with_coverage(project, changed)
    }

    fn baseline_targets(&self, project: &Project, tool: &Tool) -> Vec<String> {
        if project.ecosystem == Ecosystem::Cpp {
            return self.cpp.baseline_targets(project, tool);
        }
        baseline::targets_with_host(project, tool, &self.host)
    }

    fn baseline_targets_with_coverage(&self, project: &Project, tool: &Tool) -> BaselineTargets {
        if project.ecosystem == Ecosystem::Swift {
            return self.swift.baseline_targets_with_coverage(project, tool);
        }
        if project.ecosystem == Ecosystem::Cpp {
            return self.cpp.baseline_targets_with_coverage(project, tool);
        }
        BaselineTargets {
            targets: baseline::targets_with_host(project, tool, &self.host),
            incomplete: false,
        }
    }

    fn specialize(&self, project: &Project, tool: &Tool, targets: &[String]) -> Vec<Tool> {
        self.detector(project.ecosystem)
            .specialize(project, tool, targets)
    }

    fn specialize_with_coverage(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Specialization {
        self.detector(project.ecosystem)
            .specialize_with_coverage(project, tool, targets)
    }

    fn prepare_tests(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Result<TestPreparation, PortError> {
        self.detector(project.ecosystem)
            .prepare_tests(project, tool, targets)
    }

    fn post_build_repairs(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
    ) -> Result<Vec<Tool>, PortError> {
        self.detector(project.ecosystem)
            .post_build_repairs(project, tool, targets)
    }

    fn finalize_tests(
        &self,
        project: &Project,
        tool: &Tool,
        targets: &[String],
        inspect_outputs: &[ProcessOutput],
    ) -> Result<Vec<Tool>, PortError> {
        self.detector(project.ecosystem)
            .finalize_tests(project, tool, targets, inspect_outputs)
    }

    fn parse(
        &self,
        project: &Project,
        tool: &Tool,
        output: &ProcessOutput,
    ) -> Result<Vec<Finding>, PortError> {
        if tool.kind == CheckKind::Slop && external_slop::is_external_tool(&tool.name) {
            return external_slop::parse(project, tool, output);
        }
        self.detector(project.ecosystem)
            .parse(project, tool, output)
    }

    fn parse_with_coverage(
        &self,
        project: &Project,
        tool: &Tool,
        output: &ProcessOutput,
    ) -> Result<ParseOutcome, PortError> {
        if tool.kind == CheckKind::Slop && external_slop::is_external_tool(&tool.name) {
            return Ok(ParseOutcome {
                findings: external_slop::parse(project, tool, output)?,
                incomplete: None,
            });
        }
        self.detector(project.ecosystem)
            .parse_with_coverage(project, tool, output)
    }

    fn cleanup_tool(&self, project: &Project, tool: &Tool) {
        self.detector(project.ecosystem).cleanup_tool(project, tool);
    }

    fn begin_request(&self) {
        self.cpp.clear_request_caches();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn project(ecosystem: Ecosystem) -> Project {
        Project {
            root: "/r".into(),
            ecosystem,
            manifests: vec![],
        }
    }

    #[test]
    fn every_ecosystem_keeps_a_tool_it_does_not_specialize() {
        use hookah_domain::toolchain::{CheckKind, CommandSpec};
        use std::time::Duration;

        let tool = Tool {
            name: "x".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new("x", vec![], "/r", Duration::from_secs(1)),
        };
        let reg = Ecosystems::from_env();
        let expected = std::slice::from_ref(&tool);

        assert_eq!(
            reg.specialize(&project(Ecosystem::Cpp), &tool, &["a".into()]),
            expected
        );
        assert_eq!(
            reg.specialize(&project(Ecosystem::Java), &tool, &["a".into()]),
            expected
        );
        assert_eq!(
            reg.specialize(&project(Ecosystem::Node), &tool, &["a".into()]),
            expected
        );
        assert_eq!(
            reg.specialize(&project(Ecosystem::Php), &tool, &["a".into()]),
            expected
        );
        assert_eq!(
            reg.specialize(&project(Ecosystem::Python), &tool, &["a".into()]),
            expected
        );
        assert_eq!(
            reg.specialize(&project(Ecosystem::Rust), &tool, &["a".into()]),
            expected
        );
    }

    #[test]
    fn baseline_targets_come_from_the_ecosystem_rules() {
        use hookah_domain::toolchain::{CheckKind, CommandSpec};
        use std::time::Duration;

        let tool = |name: &str| Tool {
            name: name.into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(name, vec![], "/r", Duration::from_secs(1)),
        };
        let reg = Ecosystems::from_env();
        let py = project(Ecosystem::Python);
        assert_eq!(reg.baseline_targets(&py, &tool("ruff")), ["."]);
        assert!(reg.baseline_targets(&py, &tool("mypy")).is_empty());
        let php = project(Ecosystem::Php);
        assert!(reg.baseline_targets(&php, &tool("mago")).is_empty());
    }

    #[test]
    fn registry_preserves_incomplete_cpp_baseline_discovery() {
        use crate::ecosystems::node::detect::package::scratch::Scratch;
        use hookah_domain::toolchain::{CheckKind, CommandSpec};
        use std::time::Duration;

        let scratch = Scratch::new();
        let root = scratch.path("");
        scratch.write("a.cpp", "");
        scratch.write("a.hpp", "");
        scratch.write(
            "compile_commands.json",
            &serde_json::json!([{
                "directory": root,
                "file": root.join("a.cpp"),
                "arguments": ["clang++", "a.cpp"],
            }])
            .to_string(),
        );
        let project = Project {
            root: root.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let tool = Tool {
            name: "clang-tidy".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new("clang-tidy", vec![], root, Duration::ZERO),
        };
        let registry = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| None),
            Host {
                var: Box::new(|_| None),
                windows: cfg!(windows),
            },
        );

        let baseline = registry.baseline_targets_with_coverage(&project, &tool);

        assert_eq!(baseline.targets, ["a.cpp"]);
        assert!(baseline.incomplete);
    }

    #[test]
    fn python_projects_go_to_the_python_adapter() {
        let reg = Ecosystems::from_env();
        let p = project(Ecosystem::Python);
        let changed = ChangedLines::All;
        assert_eq!(
            reg.classify(&p, Path::new("/r/tests/test_a.py"), &changed),
            FileRole::Test
        );
        assert_eq!(
            reg.classify(&p, Path::new("/r/pkg/a.py"), &changed),
            FileRole::Source
        );
    }

    #[test]
    fn node_and_php_detection_are_never_cached() {
        use crate::ecosystems::node::detect::package::scratch::Scratch;

        let dir = std::env::temp_dir().join(format!("hookah-reg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let reg = Ecosystems::with_cache(CacheConfig::from_lookup(|_| None).in_dir(dir.clone()));
        let s = Scratch::new();
        s.write("package.json", "{}");
        s.write("composer.json", "{}");
        for ecosystem in [Ecosystem::Node, Ecosystem::Php] {
            let p = Project {
                root: s.path(""),
                ecosystem,
                manifests: vec![],
            };
            let (chain, origin) = reg.detect_traced(&p).unwrap();
            assert_eq!(origin, Origin::Off);
            assert!(chain.is_empty());
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn debug_format_includes_ecosystems_type_and_cache() {
        let reg = Ecosystems::with_cache(CacheConfig::from_lookup(|_| Some("1".into())));

        let formatted = format!("{reg:?}");

        assert!(formatted.contains("Ecosystems"));
        assert!(formatted.contains("cache"));
    }

    #[test]
    fn detect_traced_returns_primary_error_when_no_external_slop_is_configured() {
        use crate::ecosystems::node::detect::package::scratch::Scratch;

        let s = Scratch::new();
        s.write("Cargo.toml", "[package\nbroken");
        let reg = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            Host {
                var: Box::new(|_| None),
                windows: cfg!(windows),
            },
        );
        let p = Project {
            root: s.path(""),
            ecosystem: Ecosystem::Rust,
            manifests: vec![],
        };

        let result = reg.detect_traced(&p);

        assert!(result.is_err());
    }

    #[test]
    fn parse_routes_non_external_slop_tool_to_ecosystem_adapter() {
        use hookah_domain::toolchain::{CheckKind, CommandSpec};
        use std::time::Duration;

        let reg = Ecosystems::from_env();
        let proj = project(Ecosystem::Rust);
        let tool = Tool {
            name: "rustfmt".into(),
            kind: CheckKind::Slop,
            command: CommandSpec::new("rustfmt", vec![], "/r", Duration::from_secs(1)),
        };
        let out = ProcessOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = reg.parse(&proj, &tool, &out).unwrap();

        assert!(findings.is_empty());
    }

    #[test]
    fn parse_routes_non_slop_tool_named_like_external_engine_to_ecosystem_adapter() {
        use hookah_domain::toolchain::{CheckKind, CommandSpec};
        use std::time::Duration;

        let reg = Ecosystems::from_env();
        let proj = project(Ecosystem::Rust);
        let tool = Tool {
            name: external_slop::POLYSCAN.into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(
                external_slop::POLYSCAN,
                vec![],
                "/r",
                Duration::from_secs(1),
            ),
        };
        let out = ProcessOutput {
            exit_code: Some(0),
            stdout: r#"{"summary":{"health_score":100}}"#.into(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let result = reg.parse(&proj, &tool, &out);
        let coverage = reg.parse_with_coverage(&proj, &tool, &out);

        assert!(result.is_err());
        assert!(coverage.is_err());
    }

    #[test]
    fn cpp_prepare_tests_and_finalize_tests_delegate_through_registry() {
        use hookah_domain::toolchain::{CheckKind, CommandSpec};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("hookah-reg-cpp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("build")).unwrap();
        let exe = dir.join("build/math_unit");
        std::fs::write(&exe, "").unwrap();
        std::fs::write(
            dir.join("build/CMakeCache.txt"),
            "CMAKE_GENERATOR:INTERNAL=Ninja\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("build/build.ninja"),
            "build math_unit: CXX_EXECUTABLE_LINKER__math_unit_ math.o\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".hookah.toml"),
            r#"
[cpp]
build_dir = "build"
tests = "ctest"
[[cpp.test]]
sources = ["src/math.cpp"]
target = "math_unit"
executable = "build/math_unit"
names = ["Math.Adds"]
"#,
        )
        .unwrap();
        let reg = Ecosystems::with_cache_and_host(
            CacheConfig::from_lookup(|_| Some("1".into())),
            Host {
                var: Box::new(|_| None),
                windows: cfg!(windows),
            },
        );
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let tool = Tool {
            name: "ctest".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new("ctest", vec![], &dir, Duration::from_secs(1)),
        };
        let inspect_out = ProcessOutput {
            exit_code: Some(0),
            stdout: serde_json::json!({
                "tests": [{"name": "Math.Adds", "command": [exe.to_string_lossy()]}]
            })
            .to_string(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let prep = reg
            .prepare_tests(&proj, &tool, &["Math.Adds".into()])
            .unwrap();
        let targets = ["Math.Adds".into()];
        let repairs = reg.post_build_repairs(&proj, &tool, &targets).unwrap();
        let cached = reg
            .cpp
            .take_post_build_verification(&dir, &dir.join("build"));
        let invalid = reg.post_build_repairs(&proj, &tool, &["Unknown".into()]);
        reg.post_build_repairs(&proj, &tool, &targets).unwrap();
        reg.cpp.begin_request();
        let after_cpp_reset = reg
            .cpp
            .take_post_build_verification(&dir, &dir.join("build"));
        reg.post_build_repairs(&proj, &tool, &targets).unwrap();
        reg.begin_request();
        let after_registry_reset = reg
            .cpp
            .take_post_build_verification(&dir, &dir.join("build"));
        let finalized = reg
            .finalize_tests(&proj, &tool, &["Math.Adds".into()], &[inspect_out])
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(matches!(
            prep,
            TestPreparation::Ordered { ref builds, ref inspect }
                if builds.len() == 1 && inspect.len() == 1
        ));
        assert_eq!(finalized.len(), 1);
        assert!(repairs.is_empty());
        assert!(cached.is_some());
        assert!(invalid.is_err());
        assert!(after_cpp_reset.is_none());
        assert!(after_registry_reset.is_none());
        let args = finalized[0].command.expand_args(&[]);
        assert!(args.contains(&r"^(Math\.Adds)$".to_owned()));
        assert!(args.contains(&"--output-junit".to_owned()));
    }
}
