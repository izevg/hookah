use super::*;

#[test]
fn successful_build_without_diagnostics_returns_no_findings() {
    let tree = Fixture::new();
    let build = tool(CheckKind::Lint, &[]);
    let log = output("Build succeeded.\n    0 Warning(s)\n    0 Error(s)");

    let findings = CSharpEcosystem
        .parse(&tree.project("Lib"), &build, &log)
        .unwrap();

    assert!(findings.is_empty());
}

#[test]
fn failed_build_with_diagnostics_returns_compiler_findings() {
    let tree = Fixture::new();
    let build = tool(CheckKind::Lint, &[]);
    let log = ProcessOutput {
        exit_code: Some(1),
        ..output("Foo.cs(4,7): error CS0103: Unknown name [Lib.csproj]")
    };

    let findings = CSharpEcosystem
        .parse(&tree.project("Lib"), &build, &log)
        .unwrap();

    assert_eq!(
        findings,
        [Finding::new(
            CheckKind::Lint,
            Severity::Error,
            Location::at("Foo.cs", 4, 7),
            "Unknown name"
        )
        .with_rule("CS0103")]
    );
}

#[test]
fn malformed_escapes_are_preserved_alongside_valid_utf8_in_sarif() {
    let tree = Fixture::new();
    let project = tree.project("Lib");
    let report = tree.write(
        "errors.sarif",
        r#"{"runs":[{"results":[{
        "ruleId":"MA0004","level":"warning","message":{"text":"warning"},
        "locations":[{"physicalLocation":{"artifactLocation":{"uri":"%C3%A9%zz%+1%2%.cs%"}}}]
    }]}]}"#,
    );
    let build = tool(
        CheckKind::Lint,
        &[&format!("-p:ErrorLog={}%2Cversion=2.1", report.display())],
    );

    let found = CSharpEcosystem
        .parse(&project, &build, &output(""))
        .unwrap();

    assert_eq!(found[0].location, Location::file("é%zz%+1%2%.cs%"));
}

#[test]
fn msbuild_preserves_bracketed_diagnostic_text_without_a_project_suffix() {
    let tree = Fixture::new();
    let build = tool(CheckKind::Lint, &[]);
    let log = output("Foo.cs(1,3): warning CS4014: consider awaiting [Task]");

    let found = CSharpEcosystem
        .parse(&tree.project("Lib"), &build, &log)
        .unwrap();

    assert_eq!(
        found,
        [Finding::new(
            CheckKind::Lint,
            Severity::Warning,
            Location::at("Foo.cs", 1, 3),
            "consider awaiting [Task]"
        )
        .with_rule("CS4014")]
    );
}

#[test]
fn windows_user_directory_with_spaces_is_preserved_in_stack_frames() {
    let test = tool(CheckKind::Test, &["Spec.csproj"]);
    let log = output(
        "Failed Foo.Broken\n  wrong answer\n  at Foo.Broken() in C:\\Users\\Admin User\\Spec\\Foo.cs:line 21",
    );

    let found = parse::parse(Path::new("C:/Users/Admin User/Spec"), &test, &log).unwrap();

    assert_eq!(found[0].location, Location::line("Foo.cs", 21));
}

#[test]
fn a_method_signature_takes_precedence_over_in_in_its_arguments() {
    let test = tool(CheckKind::Test, &["Spec.csproj"]);
    let log = output("Failed Foo.Broken\n  at Foo.Broken(x in y) in src/Main Drive/Foo.cs:line 8");

    let found = parse::parse(Path::new("."), &test, &log).unwrap();

    assert_eq!(
        found[0].location,
        Location::line("src/Main Drive/Foo.cs", 8)
    );
}

#[test]
fn a_frame_without_parentheses_uses_the_word_delimiter() {
    let test = tool(CheckKind::Test, &["Spec.csproj"]);
    let log = output("failed Check\n  at Check in src/Main Drive/Spec.cs:line 12");

    let found = parse::parse(Path::new("."), &test, &log).unwrap();

    assert_eq!(
        found[0].location,
        Location::line("src/Main Drive/Spec.cs", 12)
    );
}

macro_rules! empty_failure {
    ($case:ident,$summary:literal) => {
        #[test]
        fn $case() {
            let test = tool(CheckKind::Test, &["Spec.csproj"]);
            let log = output(concat!(
                "Failed Spec.Run [2 ms]\n  Error Message:\n  ",
                $summary,
                "\nTest totals"
            ));

            let found = parse::parse(Path::new("."), &test, &log).unwrap();

            assert_eq!(
                found,
                [Finding::new(
                    CheckKind::Test,
                    Severity::Error,
                    Location::file("Spec.csproj"),
                    "Spec.Run failed"
                )]
            );
        }
    };
}
empty_failure!(vstest_summary_is_not_an_error_detail, "Failed! - Failed: 1");
empty_failure!(passed_summary_is_not_an_error_detail, "Passed! - Passed: 1");
empty_failure!(
    mtp_summary_is_not_an_error_detail,
    "Test run summary: Failed!"
);
empty_failure!(
    dash_summary_does_not_introduce_a_phantom_case,
    "Failed - Failed: 1"
);

#[test]
fn empty_trx_error_does_not_produce_a_trailing_separator() {
    let tree = Fixture::new();
    tree.write(
        "result.trx",
        r#"<TestRun><Results>
        <UnitTestResult outcome="Failed" testName="Spec.Run"/>
    </Results></TestRun>"#,
    );
    let test = tool(
        CheckKind::Test,
        &[
            "Spec.csproj",
            "--results-directory",
            tree.0.to_str().unwrap(),
            "--logger",
            "trx;LogFileName=result.trx",
        ],
    );

    let found = CSharpEcosystem
        .parse(&tree.project("Lib"), &test, &output(""))
        .unwrap();

    assert_eq!(found[0].message, "Spec.Run failed");
}

#[test]
fn surviving_mutants_are_sorted_by_source_location_under_reported_project_root() {
    let tree = Fixture::new();
    let report = serde_json::json!({
        "projectRoot":tree.0.join("Lib/src"),
        "files":{"Foo.cs":{"mutants":[
            {"status":"Survived","location":{"start":{"line":14,"column":9}}},
            {"status":"Survived","location":{"start":{"line":3,"column":2}}}
        ]}}
    });
    tree.write("out/settings.json", "{}");
    tree.write("out/reports/mutation-report.json", &report.to_string());
    let mutation = tool(
        CheckKind::Mutation,
        &["--output", tree.0.join("out").to_str().unwrap()],
    );

    let found = CSharpEcosystem
        .parse(&tree.project("Lib"), &mutation, &output(""))
        .unwrap();

    assert_eq!(
        found.iter().map(|f| &f.location).collect::<Vec<_>>(),
        [
            &Location::at("src/Foo.cs", 3, 2),
            &Location::at("src/Foo.cs", 14, 9)
        ]
    );
}
