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
        Language::Cpp => "cpp",
        Language::CSharp => "csharp",
        Language::Swift => "swift",
        Language::Rust => "rust",
        Language::Node => "node",
        Language::Python => "python",
        Language::Java => "java",
        Language::Php => "php",
        Language::Ui => "ui",
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::evidence::{CloneTruncation, FileEvidence, PlaceholderKind, PlaceholderSite};
    use std::path::Path;

    fn file(path: &str) -> FileSlop {
        FileSlop {
            path: path.into(),
            state: AnalysisState::Incomplete("source analysis incomplete".into()),
            ..Default::default()
        }
    }

    #[test]
    fn projection_preserves_language_and_local_observations() {
        let file = file("source.rs");
        let placeholder = PlaceholderSite {
            line: 7,
            start_byte: 28,
            kind: PlaceholderKind::RustTodo,
        };
        let evidence = SlopEvidence {
            files: [(
                file.path.clone(),
                FileEvidence {
                    placeholders: vec![placeholder],
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };

        let project = evidence.project(&[file]);

        let native = project.get(Path::new("source.rs")).unwrap();
        assert_eq!(native.language, Some("rust"));
        assert_eq!(native.observations.placeholders, [placeholder]);
        assert_eq!(native.structure_state, AnalysisState::Complete);
    }

    #[test]
    fn projection_preserves_incomplete_structure_for_a_source_file() {
        let file = file("broken.py");
        let evidence = SlopEvidence {
            files: [(
                file.path.clone(),
                FileEvidence {
                    structure_incomplete: true,
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };

        let project = evidence.project(&[file]);

        assert_eq!(
            project.get(Path::new("broken.py")).unwrap().structure_state,
            AnalysisState::Incomplete("source analysis incomplete".into())
        );
    }

    #[test]
    fn ui_files_have_no_structural_measurement() {
        let file = file("site.css");
        let evidence = SlopEvidence {
            files: [(file.path.clone(), FileEvidence::default())].into(),
            ..Default::default()
        };

        let project = evidence.project(&[file]);

        assert_eq!(
            project.get(Path::new("site.css")).unwrap().structure_state,
            AnalysisState::Unsupported
        );
    }

    fn truncated_test_bucket(peers: Vec<std::path::PathBuf>) -> CloneBucketReport {
        CloneBucketReport {
            role: FileRole::Test,
            language: Language::Rust,
            peers,
            unavailable_peers: vec![],
            status: CloneBucketStatus::Truncated(CloneTruncation::MatchWork),
            clone_search_truncated: true,
            coverage: None,
            pairs: vec![],
        }
    }

    #[test]
    fn listed_bucket_transfers_truncation_to_its_peer() {
        let file = FileSlop {
            is_test: true,
            ..file("tests/check.rs")
        };
        let evidence = SlopEvidence {
            files: [(file.path.clone(), FileEvidence::default())].into(),
            clone_buckets: vec![truncated_test_bucket(vec![file.path.clone()])],
        };

        let project = evidence.project(&[file]);

        let peer = project.get(Path::new("tests/check.rs")).unwrap();
        assert!(peer.duplication.truncated);
        assert_eq!(
            peer.duplication.state,
            AnalysisState::Incomplete("Clone match work budget exhausted".into())
        );
        assert!(project.buckets[0].is_test);
    }

    #[test]
    fn unlisted_bucket_marks_only_files_in_its_language_and_role() {
        let rust_test = FileSlop {
            is_test: true,
            ..file("tests/check.rs")
        };
        let py_test = FileSlop {
            is_test: true,
            ..file("tests/check.py")
        };
        let rust_source = file("src/check.rs");
        let evidence = SlopEvidence {
            files: [
                (rust_test.path.clone(), FileEvidence::default()),
                (py_test.path.clone(), FileEvidence::default()),
                (rust_source.path.clone(), FileEvidence::default()),
            ]
            .into(),
            clone_buckets: vec![truncated_test_bucket(vec![])],
        };

        let project = evidence.project(&[rust_test, py_test, rust_source]);

        let peer = project.get(Path::new("tests/check.rs")).unwrap();
        assert!(peer.duplication.truncated);
        assert_eq!(
            peer.duplication.state,
            AnalysisState::Incomplete("Clone match work budget exhausted".into())
        );
        assert!(
            !project
                .get(Path::new("tests/check.py"))
                .unwrap()
                .duplication
                .truncated
        );
        assert!(
            !project
                .get(Path::new("src/check.rs"))
                .unwrap()
                .duplication
                .truncated
        );
    }
}
