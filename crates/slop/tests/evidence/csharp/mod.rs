use super::{Language, Path, SlopConfig, analyze_sources, input};
use hookah_domain::slop::FileSlop;
use hookah_slop::{evidence::FileEvidence, snapshot_language};

mod clones;
mod review;
mod structure;

fn measure(source: &str) -> (FileSlop, FileEvidence) {
    let files = [input("Source.cs", Language::CSharp, source)];
    let (mut report, mut evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    (
        report.files.remove(0),
        evidence.files.remove(Path::new("Source.cs")).unwrap(),
    )
}

#[test]
fn discovers_csharp_sources_outside_generated_paths() {
    let paths = [
        "Order.cs",
        "Order.g.cs",
        "Order.Designer.cs",
        "obj/Order.cs",
        "bin/Order.cs",
        "Order.csx",
    ];

    let languages = paths.map(|path| snapshot_language(Path::new(path)));

    assert_eq!(
        languages,
        [Some(Language::CSharp), None, None, None, None, None]
    );
}
