use hookah_domain::slop::{AnalysisState, FileSlop, ProjectSlop};

use super::*;
use crate::ports::fakes::{World, branch::BranchFixture};
use crate::ports::slop::branch::BranchSnapshot;

fn fixture() -> BranchSnapshot {
    BranchSnapshot {
        resolved_base: "stack".into(),
        merge_base: "abc".into(),
        before: BTreeMap::new(),
        after: BTreeMap::new(),
        changed_lines: BTreeMap::new(),
        changed_lines_partial: false,
        touched_files: TouchedFiles::default(),
    }
}

fn analysis(
    snapshot: SourceSnapshot,
    paths: &[&str],
) -> (
    SourceSnapshot,
    Result<(ProjectSlop, hookah_domain::slop::NativeEvidence), PortError>,
) {
    let report = ProjectSlop {
        files: paths
            .iter()
            .map(|path| FileSlop {
                path: (*path).into(),
                state: AnalysisState::Complete,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    (snapshot, Ok((report, Default::default())))
}

#[test]
fn compares_whole_file_snapshots_and_keeps_unavailable_sources_on_their_own_side() {
    let mut snapshot = fixture();
    snapshot.before = BTreeMap::from([
        ("old.rs".into(), Ok("before".into())),
        ("deleted.rs".into(), Ok("removed".into())),
        ("shared.rs".into(), Ok("original".into())),
    ]);
    snapshot.after = BTreeMap::from([
        ("renamed.rs".into(), Ok("after".into())),
        ("shared.rs".into(), Ok("edited".into())),
        ("broken.rs".into(), Err(PortError::new("Binary file"))),
        ("broken.bin".into(), Err(PortError::new("Binary file"))),
    ]);
    snapshot.changed_lines =
        BTreeMap::from([("shared.rs".into(), vec![LineRange::new(4, 5).unwrap()])]);
    snapshot.touched_files = TouchedFiles {
        before: 3,
        after: 4,
        shared: 2,
        added: 2,
        modified: 1,
        renamed: 1,
        deleted: 1,
    };
    let mut analyzer = World::new("Cargo.toml", Vec::new());
    analyzer.snapshot_responses = vec![
        analysis(
            snapshot.before.clone(),
            &["old.rs", "deleted.rs", "shared.rs"],
        ),
        analysis(
            snapshot.after.clone(),
            &["renamed.rs", "shared.rs", "broken.rs"],
        ),
    ];
    let source = BranchFixture {
        snapshot: Ok(snapshot),
        calls: Default::default(),
    };

    let audit = AuditBranch::new(&source, &analyzer)
        .run(Path::new("/tree"), "stack", true)
        .unwrap();

    assert_eq!(
        *source.calls.borrow(),
        [(PathBuf::from("/tree"), "stack".into(), true)]
    );
    assert_eq!(analyzer.slop_configs_used.borrow().len(), 2);
    assert_eq!(audit.before.files.len(), 3);
    assert_eq!(audit.after.files.len(), 3);
    assert_eq!(audit.touched_files.shared, 2);
    assert_eq!(audit.merge_base, "abc");
    assert!(!audit.before.evidence.partial());
    assert!(audit.after.evidence.partial());
    assert_eq!(audit.after.evidence.reasons(), ["broken.rs: Binary file"]);
    assert_eq!(
        audit.changed_lines[Path::new("shared.rs")],
        [LineRange::new(4, 5).unwrap()]
    );
}

#[test]
fn returns_two_empty_complete_snapshots_for_a_clean_comparison() {
    let source = BranchFixture {
        snapshot: Ok(fixture()),
        calls: Default::default(),
    };
    let mut analyzer = World::new("Cargo.toml", Vec::new());
    analyzer.snapshot_responses = vec![analysis(SourceSnapshot::new(), &[])];

    let audit = AuditBranch::new(&source, &analyzer)
        .run(Path::new("/tree"), "stack", false)
        .unwrap();

    assert!(audit.changed_lines.is_empty());
    assert!(!audit.before.evidence.partial());
    assert!(!audit.after.evidence.partial());
    assert!(audit.before.files.is_empty());
    assert!(audit.after.files.is_empty());
}

#[test]
fn a_snapshot_error_stops_comparison_before_analyzing() {
    let source = BranchFixture {
        snapshot: Err(PortError::new("No merge base")),
        calls: Default::default(),
    };
    let analyzer = World::new("Cargo.toml", Vec::new());

    let result = AuditBranch::new(&source, &analyzer).run(Path::new("/tree"), "stack", false);

    assert!(matches!(result, Err(error) if error.message() == "No merge base"));
    assert!(analyzer.slop_configs_used.borrow().is_empty());
}

#[test]
fn off_mode_promotes_to_warn_preserves_native_evidence_and_records_non_utf8_issues() {
    use hookah_domain::slop::{CloneBucketEvidence, NativeEvidence, SlopMode};

    let mut snapshot = fixture();
    snapshot
        .after
        .insert(PathBuf::from("src/a.rs"), Ok("fn a() {}\n".into()));
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let non_utf8 = PathBuf::from(OsString::from_vec(vec![b'b', b'a', b'd', 0xff]));
        snapshot
            .after
            .insert(non_utf8, Err(PortError::new("File path is not UTF-8")));
    }

    let mut native = NativeEvidence::default();
    native.buckets.push(CloneBucketEvidence {
        is_test: false,
        language: "rust",
        status: "complete",
        clone_search_truncated: false,
        truncation_reason: None,
        peers: vec![PathBuf::from("src/a.rs")],
        unavailable_peers: Vec::new(),
        eligible_tokens: 10,
        eligible_lines: 1,
        exact_tokens: 0,
        exact_lines: 0,
        parameterized_tokens: 0,
        parameterized_lines: 0,
        union_tokens: 0,
        union_lines: 0,
    });

    let mut analyzer = World::new("Cargo.toml", Vec::new());
    analyzer.slop_config.mode = SlopMode::Off;
    let after_report = ProjectSlop {
        files: vec![FileSlop {
            path: PathBuf::from("src/a.rs"),
            state: AnalysisState::Complete,
            ..Default::default()
        }],
        ..Default::default()
    };
    analyzer.snapshot_responses = vec![
        analysis(snapshot.before.clone(), &[]),
        (snapshot.after.clone(), Ok((after_report.clone(), native))),
    ];
    let source = BranchFixture {
        snapshot: Ok(snapshot.clone()),
        calls: Default::default(),
    };

    let audit = AuditBranch::new(&source, &analyzer)
        .run(Path::new("/tree"), "stack", true)
        .unwrap();

    assert_eq!(
        analyzer
            .slop_configs_used
            .borrow()
            .iter()
            .map(|c| c.mode)
            .collect::<Vec<_>>(),
        vec![SlopMode::Warn, SlopMode::Warn]
    );
    assert_eq!(audit.after.evidence.buckets.len(), 1);
    #[cfg(unix)]
    {
        assert!(audit.after.evidence.partial());
        assert!(
            audit
                .after
                .evidence
                .reasons()
                .iter()
                .any(|r| r.contains("File path is not UTF-8"))
        );
    }

    // Block mode is not downgraded to Warn.
    let mut block_analyzer = World::new("Cargo.toml", Vec::new());
    block_analyzer.slop_config.mode = SlopMode::Block;
    block_analyzer.snapshot_responses = vec![
        analysis(snapshot.before.clone(), &[]),
        (
            snapshot.after.clone(),
            Ok((after_report, Default::default())),
        ),
    ];
    AuditBranch::new(&source, &block_analyzer)
        .run(Path::new("/tree"), "stack", false)
        .unwrap();
    assert_eq!(
        block_analyzer
            .slop_configs_used
            .borrow()
            .iter()
            .map(|c| c.mode)
            .collect::<Vec<_>>(),
        vec![SlopMode::Block, SlopMode::Block]
    );
}
