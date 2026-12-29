use hookah_domain::slop::{
    AnalysisState, CloneMeasurement, FileSlop, NativeEvidence, NativeFileEvidence,
};

use super::{CloneBucketStatus, Language, SlopEvidence};

impl SlopEvidence {
    pub(crate) fn project(self, files: &[FileSlop]) -> NativeEvidence {
        let mut observations = self.files;
        let mut facts: NativeEvidence = files
            .iter()
            .filter_map(|file| {
                let local = observations.remove(&file.path)?;
                let language = file
                    .path
                    .extension()?
                    .to_str()
                    .and_then(Language::from_extension);
                let structure_state = match language {
                    Some(Language::Ui) => AnalysisState::Unsupported,
                    _ if local.structure_incomplete => file.state.clone(),
                    _ => AnalysisState::Complete,
                };
                Some((
                    file.path.clone(),
                    NativeFileEvidence {
                        language: language.map(language_name),
                        structure_state,
                        observations: local,
                        ..NativeFileEvidence::default()
                    },
                ))
            })
            .collect();
        for bucket in &self.clone_buckets {
            let state = match bucket.status {
                CloneBucketStatus::Disabled => AnalysisState::NotApplicable,
                CloneBucketStatus::Complete => AnalysisState::Complete,
                CloneBucketStatus::IncompletePeer => {
                    AnalysisState::Incomplete("Clone bucket has incomplete peers".into())
                }
                CloneBucketStatus::Truncated(reason) => {
                    AnalysisState::Incomplete(reason.message().into())
                }
            };
            for (index, path) in bucket.peers.iter().enumerate() {
                let Some(file) = facts.get_mut(path) else {
                    continue;
                };
                let counts = bucket
                    .coverage
                    .as_ref()
                    .and_then(|peers| peers.get(index))
                    .and_then(Option::as_ref);
                let mut measurement = CloneMeasurement {
                    state: state.clone(),
                    truncated: bucket.clone_search_truncated,
                    ..CloneMeasurement::default()
                };
                if let Some(counts) = counts {
                    measurement.eligible_lines = counts.eligible.code_lines;
                    measurement.eligible_tokens = counts.eligible.tokens;
                    measurement.duplicated_lines = counts.union.code_lines;
                    measurement.duplicated_tokens = counts.union.tokens;
                    measurement.exact_lines = counts.exact.code_lines;
                    measurement.parameterized_lines = counts.parameterized.code_lines;
                }
                file.duplication = measurement;
            }
        }
        facts
    }
}

fn language_name(language: Language) -> &'static str {
    match language {
        Language::Rust => "rust",
        Language::Node => "node",
        Language::Python => "python",
        Language::Java => "java",
        Language::Php => "php",
        Language::Ui => "ui",
    }
}
