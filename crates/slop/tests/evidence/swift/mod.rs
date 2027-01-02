use super::{Language, Path, SlopConfig, analyze_sources, input};
use hookah_domain::slop::FileSlop;
use hookah_slop::evidence::FileEvidence;

mod clones;
mod review;
mod structure;

fn measure(source: &str) -> (FileSlop, FileEvidence) {
    let files = [input("Source.swift", Language::Swift, source)];
    let (mut report, mut evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    (
        report.files.remove(0),
        evidence.files.remove(Path::new("Source.swift")).unwrap(),
    )
}

#[test]
fn discovers_swift_only_in_supported_source_directories() {
    let paths = [
        "Package.swift",
        "Sources/M.swift",
        "M.swiftinterface",
        "DerivedData/M.swift",
        "Pods/M.swift",
        "Carthage/M.swift",
        ".build/M.swift",
        ".swiftpm/M.swift",
    ];

    let languages = paths.map(|path| hookah_slop::snapshot_language(Path::new(path)));

    assert_eq!(
        languages,
        [
            Some(Language::Swift),
            Some(Language::Swift),
            None,
            None,
            None,
            None,
            None,
            None
        ]
    );
}
