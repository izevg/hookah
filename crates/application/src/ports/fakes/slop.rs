use super::*;

impl SlopAnalyzer for World {
    fn config_for(&self, _: &Project) -> SlopConfig {
        self.slop_config.clone()
    }

    fn resolve_target(&self, _: &Path, path: &Path) -> Result<SlopTarget, PortError> {
        self.slop_targets
            .get(path)
            .cloned()
            .ok_or_else(|| PortError::new("target unavailable"))
    }

    fn analyze_file(
        &self,
        _: &Project,
        file: &Path,
        is_test: bool,
        config: &SlopConfig,
    ) -> Result<FileSlop, PortError> {
        self.slop_configs_used.borrow_mut().push(config.clone());
        self.slop_file_calls
            .borrow_mut()
            .push((file.to_path_buf(), is_test));
        if self.slop_fails {
            return Err(PortError::new("analysis failed"));
        }
        Ok(self.slop_files.get(file).cloned().unwrap_or_default())
    }

    fn analyze_project(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<ProjectSlop, PortError> {
        self.slop_configs_used.borrow_mut().push(config.clone());
        self.slop_analyzed_projects
            .borrow_mut()
            .push(project.clone());
        self.slop_project_calls
            .set(self.slop_project_calls.get() + 1);
        if self.slop_fails {
            return Err(PortError::new("analysis failed"));
        }
        Ok(self.slop_project.clone())
    }

    fn analyze_baseline_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
        claim: Option<&BaselineClaim>,
    ) -> Result<(ProjectSlop, NativeEvidence, bool), PortError> {
        let (report, evidence) = self.analyze_project_evidence(project, config)?;
        let has_manifest = claim
            .is_some_and(|claim| claim.pre_edit_at.is_some() && claim.pre_edit_manifest.is_some());
        Ok((
            report,
            evidence,
            has_manifest && self.baseline_evidence_coherent,
        ))
    }

    fn analyze_file_evidence(
        &self,
        project: &Project,
        path: &Path,
        is_test: bool,
        config: &SlopConfig,
    ) -> Result<(FileSlop, NativeEvidence), PortError> {
        self.analyze_file(project, path, is_test, config)
            .map(|file| (file, self.slop_native.clone()))
    }

    fn analyze_project_evidence(
        &self,
        project: &Project,
        config: &SlopConfig,
    ) -> Result<(ProjectSlop, NativeEvidence), PortError> {
        self.analyze_project(project, config)
            .map(|report| (report, self.slop_native.clone()))
    }

    fn external_health_score(&self, tool: &Tool, _: &ProcessOutput) -> Option<u8> {
        self.external_health_scores.get(&tool.name).copied()
    }
}
