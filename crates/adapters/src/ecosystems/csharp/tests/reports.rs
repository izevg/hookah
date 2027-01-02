use super::*;
mod diagnostics;
use hookah_domain::finding::{Location, Severity};
use hookah_domain::toolchain::{Arg, CommandSpec};
use std::time::Duration;

fn tool(kind: CheckKind, args: &[&str]) -> Tool {
    let command = CommandSpec::new(
        "dotnet",
        args.iter().map(|arg| Arg::Literal((*arg).into())).collect(),
        ".",
        Duration::from_secs(1),
    );
    Tool {
        name: "dotnet".into(),
        kind,
        command,
    }
}

fn output(text: &str) -> ProcessOutput {
    ProcessOutput {
        stdout: text.into(),
        stderr: String::new(),
        exit_code: Some(0),
        timed_out: false,
        output_incomplete: false,
    }
}

#[test]
fn sarif_decodes_windows_uris_and_ignores_suppressions_notes_and_generated_files() {
    let tree = Fixture::new();
    let report=tree.write("errors.sarif",r#"{"version":"2.1.0","runs":[{"results":[
    {"level":"error","ruleId":"RS0030","message":{"text":"banned\ncontext"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"file:///C:/App/Foo%20Bar.cs"},"region":{"startLine":9,"startColumn":3}}}]},
    {"level":"warning","ruleId":"MA0004","message":{"text":"generated"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"obj/G.cs"}}}]},
    {"level":"note","ruleId":"IDE0051","message":{"text":"hidden"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"Foo.cs"}}}]},
    {"suppressions":[{"kind":"inSource"}],"ruleId":"CS0168","message":{"text":"suppressed"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"Foo.cs"}}}]}
    ]},{"results":[{"ruleId":"RCS1213","message":{"text":"unused"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"Foo.cs"},"region":{"startLine":10}}}]}]}]}"#);
    let build = tool(
        CheckKind::Lint,
        &[&format!("-p:ErrorLog={}%2Cversion=2.1", report.display())],
    );

    let found = parse::parse(
        Path::new("C:/App"),
        &build,
        &output("X.cs(1,1): error CS1: duplicate"),
    )
    .unwrap();

    assert_eq!(
        found,
        [
            Finding::new(
                CheckKind::Lint,
                Severity::Error,
                Location::at("Foo Bar.cs", 9, 3),
                "banned"
            )
            .with_rule("RS0030"),
            Finding::new(
                CheckKind::Lint,
                Severity::Warning,
                Location::line("Foo.cs", 10),
                "unused"
            )
            .with_rule("RCS1213")
        ]
    );
}

#[test]
fn malformed_sarif_falls_back_to_deduplicated_msbuild_output() {
    let tree = Fixture::new();
    let report = tree.write("errors.sarif", "{");
    let build = tool(
        CheckKind::Lint,
        &[&format!("-p:ErrorLog={}%2Cversion=2.1", report.display())],
    );
    let log = output(
        r#"C:\App\Foo.cs(10,4): warning CS0168: unused [Spec.csproj]
C:\App\Foo.cs(10,4): warning CS0168: unused [Spec.csproj]
C:\App\src\Bar.cs(20,2,20,4): error CS0103: not defined [Spec.csproj]
bin/x.cs(1,1): error CS1: ignore
obj/X.cs(1,1): warning CS1: ignore
X.G.cs(1,1): warning CS1: ignore
Foo.Designer.cs(1,1): warning CS1: ignore
X.cs(a,b): warning CS1: ignore"#,
    );

    let found = parse::parse(Path::new("C:/App"), &build, &log).unwrap();

    assert_eq!(
        found,
        [
            Finding::new(
                CheckKind::Lint,
                Severity::Warning,
                Location::at("Foo.cs", 10, 4),
                "unused"
            )
            .with_rule("CS0168"),
            Finding::new(
                CheckKind::Lint,
                Severity::Error,
                Location::at("src/Bar.cs", 20, 2),
                "not defined"
            )
            .with_rule("CS0103")
        ]
    );
}

#[test]
fn failed_trx_case_reports_the_first_frame_and_decodes_entities() {
    let tree = Fixture::new();
    let trx = tree.write(
        "results.trx",
        r#"<TestRun xmlns="urn:trx"><Results>
      <UnitTestResult outcome="Passed" testName="ok"/>
      <UnitTestResult outcome="NotExecuted" testName="skip"/>
      <UnitTestResult outcome="Failed" testName="Foo.Broken"><Output><ErrorInfo>
      <Message>Expected &lt;42&gt;
      noisy details</Message><StackTrace>at A()
      at B() in C:\Spec\Foo.cs:line 8
      at C() in C:\Spec\Bar.cs:line 10</StackTrace></ErrorInfo></Output></UnitTestResult>
      </Results></TestRun>"#,
    );
    let test = tool(
        CheckKind::Test,
        &[
            "--results-directory",
            trx.parent().unwrap().to_str().unwrap(),
            "--logger",
            "trx;LogFileName=results.trx",
        ],
    );

    let found = parse::parse(Path::new("C:/Spec"), &test, &output("Failed duplicate")).unwrap();

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Test,
            Severity::Error,
            Location::line("Foo.cs", 8),
            "Foo.Broken failed: Expected <42>"
        )]
    );
}

#[test]
fn mtp_and_vstest_console_failures_keep_separate_locations() {
    let test = tool(CheckKind::Test, &["test", "Spec.csproj", "--no-restore"]);
    let log = output(
        "failed A.Check (12ms)\n  expected 2\n  at A.Check() in src/A.cs:line 23\n  Failed B.Check [3 ms]\n  Error Message:\n   expected 4\nFailed! - Failed: 2",
    );

    let found = parse::parse(Path::new("."), &test, &log).unwrap();

    assert_eq!(
        found,
        [
            Finding::new(
                CheckKind::Test,
                Severity::Error,
                Location::line("src/A.cs", 23),
                "A.Check failed: expected 2"
            ),
            Finding::new(
                CheckKind::Test,
                Severity::Error,
                Location::file("Spec.csproj"),
                "B.Check failed: expected 4"
            )
        ]
    );
}

#[test]
fn failed_test_build_reports_compiler_location() {
    let test = tool(CheckKind::Test, &["test", "Spec.csproj", "--no-restore"]);
    let log = output("Spec.cs(13,6): error CS0123: bad type [Spec.csproj]");

    let found = parse::parse(Path::new("."), &test, &log).unwrap();

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Test,
            Severity::Error,
            Location::at("Spec.cs", 13, 6),
            "bad type"
        )
        .with_rule("CS0123")]
    );
}

#[test]
fn unknown_nonzero_exit_is_a_short_port_error() {
    let format = tool(CheckKind::Format, &[]);
    let log = ProcessOutput {
        exit_code: Some(1),
        ..output("unexpected failure\nfull stack")
    };

    let err = parse::parse(Path::new("."), &format, &log).unwrap_err();

    assert_eq!(err.message(), "dotnet failed: unexpected failure");
}

#[test]
fn stryker_ignores_timeouts_and_uncovered_mutants() {
    let tree = Fixture::new();
    tree.write("out/2026/reports/mutation-report.json",r#"{"files":{"Foo.cs":{"mutants":[
        {"status":"Survived","mutatorName":"Arithmetic","replacement":"a - b","location":{"start":{"line":11,"column":2}}},
        {"status":"Timeout"},{"status":"Killed"},{"status":"NoCoverage"},{"status":"Ignored"}
    ]}}}"#);
    let mut mutation = tool(
        CheckKind::Mutation,
        &["--output", tree.0.join("out").to_str().unwrap()],
    );
    mutation.command.cwd = tree.0.clone();

    let found = parse::parse(&tree.0, &mutation, &output("")).unwrap();

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Mutation,
            Severity::Error,
            Location::at("Foo.cs", 11, 2),
            "mutant survived: Arithmetic a - b"
        )]
    );
}

#[test]
fn unreadable_mutation_report_cannot_claim_a_pass() {
    let tree = Fixture::new();
    tree.write("mutation-report.json", "{");
    let tool = tool(CheckKind::Mutation, &["--output", tree.0.to_str().unwrap()]);

    let parsed = parse::parse(&tree.0, &tool, &output(""));

    assert!(parsed.is_err());
}
