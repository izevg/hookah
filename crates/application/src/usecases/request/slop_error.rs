use hookah_domain::slop::SlopMode;
use hookah_domain::verdict::{CheckStatus, Notice, ReportingFilter};

use super::RunLog;

impl RunLog {
    pub fn report_slop_analysis_error(
        &mut self,
        filter: &ReportingFilter,
        config: &hookah_domain::slop::SlopConfig,
        mode: SlopMode,
        duration: u64,
        scope: Vec<String>,
        error: &crate::PortError,
    ) {
        use hookah_domain::slop::{PROJECT_SCOPE, compare};

        let comparison = compare(
            filter.slop_prior(),
            [],
            &Default::default(),
            config,
            PROJECT_SCOPE,
            mode,
        );
        self.report_slop_diagnostics(mode, &comparison);
        self.record_slop_check(
            CheckStatus::Error,
            duration,
            scope,
            0,
            Some(format!("slop: {error}")),
        );
    }

    pub fn report_slop_diagnostics(
        &mut self,
        mode: SlopMode,
        comparison: &hookah_domain::slop::SlopComparison,
    ) {
        if mode != SlopMode::Block {
            return;
        }
        self.notices
            .extend(comparison.diagnostics.iter().map(|(reason, path)| {
                let message = reason.message();
                Notice::Advisory(match path {
                    Some(path) => {
                        format!("slop comparison skipped for {}: {message}", path.display())
                    }
                    None => format!("slop comparison skipped: {message}"),
                })
            }));
    }
}
