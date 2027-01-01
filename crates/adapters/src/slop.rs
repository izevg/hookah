//! Project-configured wrapper around the native sloppiness analyzer crate.

use std::path::Path;

use hookah_application::error::PortError;
use hookah_application::ports::slop::branch::{SnapshotAnalyzer, SourceSnapshot};
use hookah_application::ports::{BaselineClaim, ProcessOutput, SlopAnalyzer, SlopTarget};
use hookah_domain::project::Project;
use hookah_domain::slop::{FileSlop, NativeEvidence, ProjectSlop, SlopConfig};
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

impl SnapshotAnalyzer for ConfiguredSlopAnalyzer {
    fn analyze_snapshot(
        &self,
        snapshot: &SourceSnapshot,
        config: &SlopConfig,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        Ok(hookah_slop::analyze_snapshot(snapshot, config))
    }
}

impl SlopAnalyzer for ConfiguredSlopAnalyzer {
    fn config_for(&self, project: &Project) -> SlopConfig {
        env::resolve(&project.root, &self.host).slop.config
    }

    fn config_with_warnings(&self, project: &Project) -> (SlopConfig, Vec<String>) {
        let resolved = env::resolve(&project.root, &self.host);
        let warnings = resolved
            .warnings
            .into_iter()
            .filter(|warning| warning.contains("slop.thresholds.max_index_delta"))
            .collect();
        (resolved.slop.config, warnings)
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

    fn analyze_file_evidence(
        &self,
        project: &Project,
        path: &Path,
        is_test: bool,
        config: &SlopConfig,
    ) -> Result<(FileSlop, NativeEvidence), PortError> {
        NativeSlopAnalyzer.analyze_file_evidence(project, path, is_test, config)
    }

    fn analyze_project_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        NativeSlopAnalyzer.analyze_project_evidence(project, config)
    }

    fn analyze_project_evidence_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        NativeSlopAnalyzer.analyze_project_evidence_with_roles(project, config, is_test_override)
    }

    fn analyze_baseline_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
        claim: Option<&BaselineClaim>,
    ) -> Result<(ProjectSlop, NativeEvidence, bool), PortError> {
        NativeSlopAnalyzer.analyze_baseline_evidence(project, config, claim)
    }

    fn analyze_baseline_evidence_with_roles(
        &self,
        project: &Project,
        config: &SlopConfig,
        claim: Option<&BaselineClaim>,
        is_test_override: &dyn Fn(&Path) -> bool,
    ) -> Result<(ProjectSlop, NativeEvidence, bool), PortError> {
        NativeSlopAnalyzer.analyze_baseline_evidence_with_roles(
            project,
            config,
            claim,
            is_test_override,
        )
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
    fn configured_project_analysis_honors_explicit_test_roles() {
        let fixture = Fixture::new("explicit-role");
        let root = dunce::canonicalize(fixture.path()).unwrap();
        let path = Path::new("helper.ts");
        fs::write(root.join(path), "function helper() { return 1; }").unwrap();
        let project = Project {
            root,
            ecosystem: Ecosystem::Node,
            manifests: vec![],
        };
        let analyzer = ConfiguredSlopAnalyzer::new(Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        });
        let config = analyzer.config_for(&project);

        let result = analyzer
            .analyze_project_with_roles(&project, &config, &|candidate| candidate.ends_with(path))
            .unwrap();

        assert!(matches!(&result.files[..], [file] if file.path == path && file.is_test));
    }

    #[test]
    fn configured_analyzer_resolves_settings_and_audits_both_targets() {
        let fixture = Fixture::new("configured");
        let root = dunce::canonicalize(fixture.path()).unwrap();
        fs::write(
            root.join(".hookah.toml"),
            "[slop.rules]\ncomments = false\n[slop.thresholds]\nmax_cc = 3\nmax_index_delta = false\n",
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

        let (config, warnings) = analyzer.config_with_warnings(&project);
        assert_eq!(config.thresholds.max_cc, 3);
        assert_eq!(analyzer.config_for(&project).thresholds.max_cc, 3);
        assert!(
            matches!(&warnings[..], [warning] if warning.contains("max_index_delta was retired"))
        );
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

        let (file, file_evidence) = analyzer
            .analyze_file_evidence(&project, path, true, &config)
            .unwrap();
        let (audit, project_evidence) = analyzer
            .analyze_project_evidence(&project, &config)
            .unwrap();
        let legacy_file = analyzer
            .analyze_file(&project, path, true, &config)
            .unwrap();
        let legacy_audit = analyzer.analyze_project(&project, &config).unwrap();

        assert_eq!(file.path, path);
        assert!(file.is_test);
        assert_eq!(file.state, AnalysisState::Complete);
        assert_eq!(file.escape_count, 1);
        assert_eq!(file.slop_comment_count, 0);
        assert_eq!(file.functions[0].name, "check");
        assert_eq!(legacy_file.functions[0].name, "check");
        assert_eq!(legacy_audit.files.len(), 1);
        assert_eq!(audit.files, [file]);
        assert_eq!(
            file_evidence.get(path).and_then(|facts| facts.language),
            Some("node")
        );
        assert_eq!(
            project_evidence.get(path).and_then(|facts| facts.language),
            Some("node")
        );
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
    fn baseline_requires_a_verified_pre_edit_manifest_even_when_mtime_is_restored() {
        let fixture = Fixture::new("baseline-epoch");
        let root = dunce::canonicalize(fixture.path()).unwrap();
        let source = root.join("src.rs");
        fs::write(&source, "pub fn parse() -> u32 { 1 }\n").unwrap();
        let original_mtime = fs::metadata(&source).unwrap().modified().unwrap();
        let project = Project {
            root: root.clone(),
            ecosystem: Ecosystem::Rust,
            manifests: Vec::new(),
        };
        let config = SlopConfig::default();
        let analyzer = ConfiguredSlopAnalyzer::new(Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        });
        let claim = BaselineClaim {
            generation: "g1".into(),
            pre_edit_at: Some(std::time::SystemTime::now()),
            pre_edit_manifest: hookah_slop::capture_pre_edit_manifest(&root),
        };

        let (report, evidence, coherent) = analyzer
            .analyze_baseline_evidence(&project, &config, Some(&claim))
            .unwrap();
        assert!(coherent);
        assert_eq!(report.files.len(), 1);
        assert_eq!(
            evidence
                .get(Path::new("src.rs"))
                .and_then(|facts| facts.language),
            Some("rust")
        );
        let (_, _, unclaimed) = analyzer
            .analyze_baseline_evidence(&project, &config, None)
            .unwrap();
        assert!(!unclaimed);

        // Edit file AND restore original mtime: content hash MUST still reject coherence!
        fs::write(&source, "pub fn parse() -> u32 { 2 }\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(original_mtime)
            .unwrap();
        let (_, _, restored_mtime) = analyzer
            .analyze_baseline_evidence(&project, &config, Some(&claim))
            .unwrap();
        assert!(!restored_mtime);
    }

    #[test]
    fn configured_analyzer_returns_none_for_failed_external_health_score() {
        let score = polyscan_health_score(2, r#"{"summary":{"health_score":72}}"#);

        assert_eq!(score, None);
    }

    #[test]
    fn configured_analyzer_delegates_analyze_snapshot() {
        let analyzer = ConfiguredSlopAnalyzer::new(Host {
            var: Box::new(|_| None),
            windows: false,
        });
        let snapshot = std::collections::BTreeMap::from([(
            std::path::PathBuf::from("src/lib.rs"),
            Ok("pub fn ok(x: i32) -> i32 { x + 1 }\n".to_owned()),
        )]);
        let (report, _) = analyzer
            .analyze_snapshot(&snapshot, &SlopConfig::default())
            .unwrap();
        assert_eq!(report.files.len(), 1);
        assert_eq!(report.files[0].path, Path::new("src/lib.rs"));
    }
}
