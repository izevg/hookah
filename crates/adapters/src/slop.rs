//! Project-configured wrapper around the native sloppiness analyzer crate.

use std::path::Path;

use hookah_application::error::PortError;
use hookah_application::ports::{ProcessOutput, SlopAnalyzer, SlopTarget};
use hookah_domain::project::Project;
use hookah_domain::slop::{FileSlop, ProjectSlop, SlopConfig};
use hookah_domain::toolchain::Tool;
pub use hookah_slop::NativeSlopAnalyzer;

use crate::config::env::{self, Host};

/// Native analyzer with configuration resolved for each project.
pub struct ConfiguredSlopAnalyzer {
    host: Host,
}

impl ConfiguredSlopAnalyzer {
    pub fn new(host: Host) -> Self {
        Self { host }
    }
}

impl SlopAnalyzer for ConfiguredSlopAnalyzer {
    fn config_for(&self, project: &Project) -> SlopConfig {
        env::resolve(&project.root, &self.host).slop.config
    }

    fn resolve_target(&self, root: &Path, path: &Path) -> Result<SlopTarget, PortError> {
        NativeSlopAnalyzer.resolve_target(root, path)
    }

    fn analyze_file(
        &self,
        project: &Project,
        file: &Path,
        is_test: bool,
        config: &SlopConfig,
    ) -> Result<FileSlop, PortError> {
        NativeSlopAnalyzer.analyze_file(project, file, is_test, config)
    }

    fn analyze_project(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<ProjectSlop, PortError> {
        NativeSlopAnalyzer.analyze_project(project, config)
    }

    fn analyze_project_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<ProjectSlop, PortError> {
        NativeSlopAnalyzer.analyze_project_with_roles(project, config, is_test_override)
    }

    fn external_health_score(&self, tool: &Tool, output: &ProcessOutput) -> Option<u8> {
        crate::ecosystems::external_slop::health_score(tool, output)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use hookah_domain::project::Ecosystem;
    use hookah_domain::slop::AnalysisState;

    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("hookah-slop-cfg-{name}-{unique}"));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn configured_analyzer_resolves_settings_and_audits_both_targets() {
        let fixture = Fixture::new("configured");
        let root = dunce::canonicalize(fixture.path()).unwrap();
        fs::write(
            root.join(".hookah.toml"),
            "[slop.rules]\ncomments = false\n[slop.thresholds]\nmax_cc = 3\n",
        )
        .unwrap();
        fs::create_dir(root.join("src")).unwrap();
        let path = Path::new("src/check.test.ts");
        fs::write(
            root.join(path),
            "// Step 1: read\nfunction check(value: any) { return value; }",
        )
        .unwrap();
        let project = Project {
            root: root.clone(),
            ecosystem: Ecosystem::Node,
            manifests: Vec::new(),
        };
        let analyzer = ConfiguredSlopAnalyzer::new(Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        });

        let config = analyzer.config_for(&project);
        assert_eq!(config.thresholds.max_cc, 3);
        assert!(!config.rules.comments);
        assert_eq!(
            analyzer.resolve_target(&root, Path::new("src")).unwrap(),
            SlopTarget::Directory("src".into())
        );
        assert_eq!(
            analyzer.resolve_target(&root, &root.join(path)).unwrap(),
            SlopTarget::File {
                path: path.into(),
                is_test: true,
            }
        );

        let file = analyzer
            .analyze_file(&project, path, true, &config)
            .unwrap();
        let audit = analyzer.analyze_project(&project, &config).unwrap();

        assert_eq!(file.path, path);
        assert!(file.is_test);
        assert_eq!(file.state, AnalysisState::Complete);
        assert_eq!(file.escape_count, 1);
        assert_eq!(file.slop_comment_count, 0);
        assert_eq!(file.functions[0].name, "check");
        assert_eq!(audit.files, [file]);
        let missing = analyzer
            .resolve_target(&root, Path::new("missing.ts"))
            .unwrap_err();
        assert!(missing.to_string().contains("Could not read"));
        assert!(missing.to_string().contains("missing.ts"));
    }

    fn polyscan_health_score(exit_code: i32, stdout: &str) -> Option<u8> {
        use std::time::Duration;

        use hookah_domain::toolchain::{CheckKind, CommandSpec};

        let analyzer = ConfiguredSlopAnalyzer::new(Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        });
        let tool = Tool {
            name: "polyscan".into(),
            kind: CheckKind::Slop,
            command: CommandSpec::new("polyscan", vec![], ".", Duration::from_secs(1)),
        };
        let output = ProcessOutput {
            exit_code: Some(exit_code),
            stdout: stdout.into(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };
        analyzer.external_health_score(&tool, &output)
    }

    #[test]
    fn configured_analyzer_extracts_external_health_score_from_valid_report() {
        let score = polyscan_health_score(0, r#"{"summary":{"health_score":72}}"#);

        assert_eq!(score, Some(72));
    }

    #[test]
    fn configured_analyzer_returns_none_for_failed_external_health_score() {
        let score = polyscan_health_score(2, r#"{"summary":{"health_score":72}}"#);

        assert_eq!(score, None);
    }
}
