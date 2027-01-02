use std::path::Path;

use hookah_application::error::PortError;
use hookah_domain::session::FileRole;
use hookah_domain::slop::{AnalysisState, CloneGroup, FileSlop, SlopConfig};

use super::{SourceFile, measure};
use crate::clones::{self, Budget, Input, Interner, Source};
use crate::evidence::{
    CloneBucketReport, CloneBucketStatus, CloneTruncation, FileEvidence, SlopEvidence,
};
use crate::lexer::Language;

pub(super) struct Bucket {
    pub report: CloneBucketReport,
    pub groups: Vec<CloneGroup>,
    pub covered_lines: u32,
}

pub(super) fn measure_bucket<T: AsRef<str>>(
    entries: &[SourceFile],
    config: &SlopConfig,
    read: &mut impl FnMut(&Path) -> Result<T, PortError>,
    budget: &mut Budget<'_>,
    files: &mut Vec<FileSlop>,
    evidence: &mut SlopEvidence,
) -> Option<Bucket> {
    let head = entries.first()?;
    let enabled = config.rules.duplication && head.language != Language::Ui;
    let first_file = files.len();
    let mut peers = ClonePeers::default();
    let reserve_failure = enabled
        .then(|| {
            budget
                .reserve_peers(entries.iter().map(|entry| entry.path.as_os_str().len()))
                .err()
        })
        .flatten();
    peers.failure = reserve_failure;
    for (index, entry) in entries.iter().enumerate() {
        let collect = enabled && peers.failure.is_none();
        let (file, local, source) = match read(&entry.path) {
            Ok(text) => measure(
                entry,
                text.as_ref(),
                config,
                collect.then_some((&mut peers.interner, &mut *budget)),
            ),
            Err(error) => unreadable(entry, error),
        };
        peers.record(index, collect, source);
        evidence.files.insert(entry.path.clone(), local);
        files.push(file);
    }
    if head.language == Language::Ui {
        return None;
    }
    let mut bucket = init_bucket(head, entries, reserve_failure.is_some(), peers.unavailable);
    if enabled {
        bucket.search(
            entries,
            &peers.sources,
            peers.failure,
            config,
            budget,
            &mut files[first_file..],
        );
    }
    Some(bucket)
}

#[derive(Default)]
struct ClonePeers {
    interner: Interner,
    sources: Vec<(usize, Source)>,
    unavailable: Vec<usize>,
    failure: Option<CloneTruncation>,
}

impl ClonePeers {
    fn record(
        &mut self,
        index: usize,
        collect: bool,
        source: Option<Result<Source, CloneTruncation>>,
    ) {
        match source {
            Some(Ok(source)) => self.sources.push((index, source)),
            Some(Err(reason)) => self.failure = Some(reason),
            None if collect => self.unavailable.push(index),
            None => {}
        }
    }
}

fn init_bucket(
    head: &SourceFile,
    entries: &[SourceFile],
    reserve_failed: bool,
    unavailable: Vec<usize>,
) -> Bucket {
    let peers = if reserve_failed {
        Vec::new()
    } else {
        entries.iter().map(|entry| entry.path.clone()).collect()
    };
    Bucket {
        report: CloneBucketReport {
            role: if head.is_test {
                FileRole::Test
            } else {
                FileRole::Source
            },
            language: head.language,
            peers,
            unavailable_peers: unavailable,
            status: CloneBucketStatus::Disabled,
            clone_search_truncated: false,
            coverage: None,
            pairs: Vec::new(),
        },
        groups: Vec::new(),
        covered_lines: 0,
    }
}

fn run_bucket_clones(
    entries: &[SourceFile],
    sources: &[(usize, Source)],
    thresholds: &hookah_domain::slop::SlopThresholds,
    budget: &mut Budget<'_>,
) -> Result<clones::Clones, CloneTruncation> {
    let inputs: Vec<_> = sources
        .iter()
        .map(|(peer, source)| Input {
            path: &entries[*peer].path,
            source,
        })
        .collect();
    clones::find(&inputs, thresholds, budget)
}

type FileMeasurement = (
    FileSlop,
    FileEvidence,
    Option<Result<Source, CloneTruncation>>,
);

fn unreadable(entry: &SourceFile, error: PortError) -> FileMeasurement {
    (
        FileSlop {
            path: entry.path.clone(),
            is_test: entry.is_test,
            state: AnalysisState::Incomplete(error.to_string()),
            ..FileSlop::default()
        },
        FileEvidence {
            source_unavailable: true,
            structure_incomplete: true,
            ..FileEvidence::default()
        },
        None,
    )
}

impl Bucket {
    fn search(
        &mut self,
        entries: &[SourceFile],
        sources: &[(usize, Source)],
        failure: Option<CloneTruncation>,
        config: &SlopConfig,
        budget: &mut Budget<'_>,
        files: &mut [FileSlop],
    ) {
        let result = match failure {
            Some(reason) => Err(reason),
            None => run_bucket_clones(entries, sources, &config.thresholds, budget),
        };
        match result {
            Ok(result) => self.publish(result, sources, files),
            Err(reason) => self.truncate(reason),
        }
    }

    fn truncate(&mut self, reason: CloneTruncation) {
        self.report.status = CloneBucketStatus::Truncated(reason);
        self.report.clone_search_truncated = true;
    }

    fn publish(
        &mut self,
        result: clones::Clones,
        sources: &[(usize, Source)],
        files: &mut [FileSlop],
    ) {
        self.report.status = if self.report.unavailable_peers.is_empty() {
            CloneBucketStatus::Complete
        } else {
            CloneBucketStatus::IncompletePeer
        };
        if let Some(reason) = result.search_truncation.or(result.display_truncation) {
            self.truncate(reason);
        }
        let mut coverage = vec![None; files.len()];
        for ((peer, _), counts) in sources.iter().zip(result.coverage) {
            let lines = u32::try_from(counts.union.code_lines).unwrap_or(u32::MAX);
            files[*peer].duplicated_lines = lines;
            self.covered_lines = self.covered_lines.saturating_add(lines);
            coverage[*peer] = Some(counts);
        }
        self.report.coverage = Some(coverage);
        self.report.pairs = result.pairs;
        for pair in &mut self.report.pairs {
            pair.left.peer = sources[pair.left.peer].0;
            pair.right.peer = sources[pair.right.peer].0;
        }
        if self.report.status == CloneBucketStatus::Complete {
            self.groups = result.groups;
        }
    }
}
