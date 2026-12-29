use hookah_domain::session::FileRole;
use hookah_domain::slop::{
    AnalysisState, CloneBucketEvidence, CloneMeasurement, FileSlop, NativeEvidence,
    NativeFileEvidence,
};

use super::{CloneBucketReport, CloneBucketStatus, Language, SlopEvidence};

impl SlopEvidence {
    pub(crate) fn project(self, files: &[FileSlop]) -> NativeEvidence {
        let mut observations = self.files;
        let mut projected_files = files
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
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut projected_buckets = Vec::with_capacity(self.clone_buckets.len());
        for bucket in &self.clone_buckets {
            let state = bucket_state(bucket.status);
            if bucket.peers.is_empty() {
                attribute_unlisted_bucket(bucket, &state, files, &mut projected_files);
            } else {
                attribute_bucket_peers(bucket, &state, &mut projected_files);
            }
            projected_buckets.push(project_bucket(bucket));
        }
        NativeEvidence {
            files: projected_files,
            buckets: projected_buckets,
        }
    }
}

fn attribute_bucket_peers(
    bucket: &CloneBucketReport,
    state: &AnalysisState,
    projected_files: &mut std::collections::BTreeMap<std::path::PathBuf, NativeFileEvidence>,
) {
    for (index, path) in bucket.peers.iter().enumerate() {
        let Some(file) = projected_files.get_mut(path) else {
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
            measurement.exact_tokens = counts.exact.tokens;
            measurement.parameterized_lines = counts.parameterized.code_lines;
            measurement.parameterized_tokens = counts.parameterized.tokens;
        }
        file.duplication = measurement;
    }
}

fn attribute_unlisted_bucket(
    bucket: &CloneBucketReport,
    state: &AnalysisState,
    files: &[FileSlop],
    projected_files: &mut std::collections::BTreeMap<std::path::PathBuf, NativeFileEvidence>,
) {
    let bucket_is_test = bucket.role == FileRole::Test;
    let bucket_language = Some(language_name(bucket.language));
    for file in files {
        if file.is_test != bucket_is_test {
            continue;
        }
        let Some(projected) = projected_files.get_mut(&file.path) else {
            continue;
        };
        if projected.language == bucket_language {
            projected.duplication = CloneMeasurement {
                state: state.clone(),
                truncated: bucket.clone_search_truncated,
                ..CloneMeasurement::default()
            };
        }
    }
}

fn bucket_state(status: CloneBucketStatus) -> AnalysisState {
    match status {
        CloneBucketStatus::Disabled => AnalysisState::NotApplicable,
        CloneBucketStatus::Complete => AnalysisState::Complete,
        CloneBucketStatus::IncompletePeer => {
            AnalysisState::Incomplete("Clone bucket has incomplete peers".into())
        }
        CloneBucketStatus::Truncated(reason) => AnalysisState::Incomplete(reason.message().into()),
    }
}

fn project_bucket(bucket: &CloneBucketReport) -> CloneBucketEvidence {
    let (status, truncation_reason) = match bucket.status {
        CloneBucketStatus::Disabled => ("disabled", None),
        CloneBucketStatus::Complete => ("complete", None),
        CloneBucketStatus::IncompletePeer => (
            "incomplete_peer",
            Some("Clone bucket has incomplete peers".into()),
        ),
        CloneBucketStatus::Truncated(reason) => ("truncated", Some(reason.message().into())),
    };
    let mut totals = BucketTotals::default();
    if let Some(coverage) = &bucket.coverage {
        for peer in coverage.iter().flatten() {
            totals.eligible_tokens = totals.eligible_tokens.saturating_add(peer.eligible.tokens);
            totals.eligible_lines = totals
                .eligible_lines
                .saturating_add(peer.eligible.code_lines);
            totals.exact_tokens = totals.exact_tokens.saturating_add(peer.exact.tokens);
            totals.exact_lines = totals.exact_lines.saturating_add(peer.exact.code_lines);
            totals.parameterized_tokens = totals
                .parameterized_tokens
                .saturating_add(peer.parameterized.tokens);
            totals.parameterized_lines = totals
                .parameterized_lines
                .saturating_add(peer.parameterized.code_lines);
            totals.union_tokens = totals.union_tokens.saturating_add(peer.union.tokens);
            totals.union_lines = totals.union_lines.saturating_add(peer.union.code_lines);
        }
    }
    CloneBucketEvidence {
        is_test: bucket.role == FileRole::Test,
        language: language_name(bucket.language),
        status,
        clone_search_truncated: bucket.clone_search_truncated,
        truncation_reason,
        peers: bucket.peers.clone(),
        unavailable_peers: bucket.unavailable_peers.clone(),
        eligible_tokens: totals.eligible_tokens,
        eligible_lines: totals.eligible_lines,
        exact_tokens: totals.exact_tokens,
        exact_lines: totals.exact_lines,
        parameterized_tokens: totals.parameterized_tokens,
        parameterized_lines: totals.parameterized_lines,
        union_tokens: totals.union_tokens,
        union_lines: totals.union_lines,
    }
}

#[derive(Default)]
struct BucketTotals {
    eligible_tokens: u64,
    eligible_lines: u64,
    exact_tokens: u64,
    exact_lines: u64,
    parameterized_tokens: u64,
    parameterized_lines: u64,
    union_tokens: u64,
    union_lines: u64,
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
