use super::Tree;
use hookah_adapters::ecosystems::Ecosystems;
use hookah_application::ports::{ProcessOutput, ToolchainDetector};
use hookah_domain::toolchain::{CheckKind, CommandSpec, Tool};
use std::path::Path;
use std::time::Duration;

#[test]
fn parses_real_tool_diagnostic_shapes() {
    let tree = Tree::new();
    let adapter = Ecosystems::from_env();
    for (name, kind, payload, path, line, rule, message) in [
        (
            "mago",
            CheckKind::Lint,
            r#"{"issues":[{"level":"Warning","code":"no-empty-loop","message":"Empty loop.","annotations":[{"kind":"Secondary","span":{"file_id":{"name":"other.php"},"start":{"line":20}}},{"kind":"Primary","span":{"file_id":{"name":"src/Order.php"},"start":{"line":4,"column":2}}}]}]}"#,
            "src/Order.php",
            4,
            Some("no-empty-loop"),
            "Empty loop.",
        ),
        (
            "phpcs",
            CheckKind::Lint,
            r#"{"totals":{"errors":1,"warnings":0},"files":{"src/Order.php":{"messages":[{"message":"Expected 1 space","source":"PSR12.ControlStructures","type":"ERROR","line":4,"column":2}]}}}"#,
            "src/Order.php",
            4,
            Some("PSR12.ControlStructures"),
            "Expected 1 space",
        ),
        (
            "phpstan",
            CheckKind::Typecheck,
            r#"{"totals":{"errors":0,"file_errors":1},"files":{"src/Order.php":{"messages":[{"message":"Expected int.","line":4,"identifier":"return.type"}]}},"errors":[]}"#,
            "src/Order.php",
            4,
            Some("return.type"),
            "Expected int.",
        ),
        (
            "psalm",
            CheckKind::Unused,
            r#"[{"severity":"error","line_from":4,"type":"UnusedMethod","message":"Method is unused","file_name":"src/Order.php","column_from":2}]"#,
            "src/Order.php",
            4,
            Some("UnusedMethod"),
            "Method is unused",
        ),
        (
            "deptrac",
            CheckKind::Architecture,
            r#"{"Report":{"Violations":1},"files":{"src/Order.php":{"violations":1,"messages":[{"message":"Domain must not depend on Infrastructure","line":4,"type":"error"}]}}}"#,
            "src/Order.php",
            4,
            None,
            "Domain must not depend on Infrastructure",
        ),
        (
            "phpunit",
            CheckKind::Test,
            "There was 1 failure:\n\n1) Shop\\OrderTest::testTotal\nFailed asserting that 3 is identical to 4.\n\n./tests/OrderTest.php:4\n\nFAILURES!",
            "tests/OrderTest.php",
            4,
            None,
            "Failed asserting that 3 is identical to 4.",
        ),
        (
            "pest",
            CheckKind::Test,
            "  FAILED  Tests\\OrderTest > it totals an order\n  Failed asserting that 3 is identical to 4.\n\n  at tests/OrderTest.php:4\n      3▕\n  ➜   4▕     expect($total)->toBe(4);",
            "tests/OrderTest.php",
            4,
            None,
            "Failed asserting that 3 is identical to 4.",
        ),
        (
            "infection",
            CheckKind::Mutation,
            "Infection\n{\"stats\":{\"escapedCount\":1},\"escaped\":[{\"mutator\":{\"mutatorName\":\"Plus\",\"originalFilePath\":\"src/Order.php\",\"originalStartLine\":4,\"originalSourceCode\":\"$a + $b\",\"mutatedSourceCode\":\"$a - $b\"}}],\"killed\":[]}\nDone.",
            "src/Order.php",
            4,
            Some("Plus"),
            "Escaped mutant (Plus): $a + $b → $a - $b",
        ),
    ] {
        let tool = Tool {
            name: name.into(),
            kind,
            command: CommandSpec::new(name, vec![], &tree.0, Duration::from_secs(1)),
        };
        let output = ProcessOutput {
            exit_code: Some(1),
            stdout: payload.into(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };
        let findings = adapter.parse(&tree.project(), &tool, &output).unwrap();
        assert_eq!(findings.len(), 1, "{name}");
        let finding = &findings[0];
        assert_eq!(finding.location.path, Path::new(path), "{name}");
        assert_eq!(finding.location.line, Some(line), "{name}");
        assert_eq!(finding.rule.as_deref(), rule, "{name}");
        assert_eq!(finding.message, message, "{name}");
    }
}

#[test]
fn phpcbf_exit_one_is_a_success_and_phpstan_global_errors_are_visible() {
    let tree = Tree::new();
    let adapter = Ecosystems::from_env();
    let tool = |name: &str, kind| Tool {
        name: name.into(),
        kind,
        command: CommandSpec::new(name, vec![], &tree.0, Duration::from_secs(1)),
    };
    let mut output = ProcessOutput {
        exit_code: Some(1),
        stdout: "PHPCBF RESULT SUMMARY".into(),
        stderr: String::new(),
        timed_out: false,
        output_incomplete: false,
    };
    assert!(
        adapter
            .parse(&tree.project(), &tool("phpcbf", CheckKind::Format), &output)
            .unwrap()
            .is_empty()
    );
    output.exit_code = Some(2);
    assert!(
        adapter
            .parse(&tree.project(), &tool("phpcbf", CheckKind::Format), &output)
            .is_err()
    );
    output.stdout = r#"{"totals":{"errors":1,"file_errors":0},"files":{},"errors":["Invalid PHPStan configuration"]}"#.into();
    let findings = adapter
        .parse(
            &tree.project(),
            &tool("phpstan", CheckKind::Typecheck),
            &output,
        )
        .unwrap();
    assert_eq!(findings[0].message, "Invalid PHPStan configuration");
}

#[test]
fn file_reports_accept_an_empty_array_and_keep_global_errors() {
    let tree = Tree::new();
    let adapter = Ecosystems::from_env();
    let tool = |name: &str, kind| Tool {
        name: name.into(),
        kind,
        command: CommandSpec::new(name, vec![], &tree.0, Duration::from_secs(1)),
    };
    let mut output = ProcessOutput {
        exit_code: Some(0),
        stdout: r#"{"Report":{"Violations":0,"Skipped violations":0,"Uncovered":0,"Allowed":0,"Warnings":0,"Errors":0},"files":[]}"#.into(),
        ..ProcessOutput::default()
    };
    let deptrac = tool("deptrac", CheckKind::Architecture);
    assert!(
        adapter
            .parse(&tree.project(), &deptrac, &output)
            .unwrap()
            .is_empty()
    );
    output.stdout = r#"{"Report":{"Violations":0},"files":["unexpected"]}"#.into();
    assert!(adapter.parse(&tree.project(), &deptrac, &output).is_err());

    output.exit_code = Some(1);
    output.stdout = r#"{"totals":{"errors":1,"file_errors":0},"files":[],"errors":["Invalid PHPStan configuration"]}"#.into();
    let findings = adapter
        .parse(
            &tree.project(),
            &tool("phpstan", CheckKind::Typecheck),
            &output,
        )
        .unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].message, "Invalid PHPStan configuration");
}

#[test]
fn psalm_unused_filters_type_issues_while_typecheck_keeps_them() {
    let tree = Tree::new();
    let adapter = Ecosystems::from_env();
    let tool = |kind| Tool {
        name: "psalm".into(),
        kind,
        command: CommandSpec::new("psalm", vec![], &tree.0, Duration::from_secs(1)),
    };
    let issue = |rule: &str, line| {
        serde_json::json!({
            "type": rule, "file_name": "src/Order.php", "line_from": line,
            "severity": "error", "message": format!("Reported {rule}")
        })
    };
    let invalid = issue("InvalidReturnType", 4);
    let mut issues = vec![
        invalid.clone(),
        issue("UnusedVariable", 5),
        issue("PossiblyUnusedMethod", 6),
        issue("UnnecessaryVarAnnotation", 7),
        issue("UnnecessarySomethingElse", 8),
    ];
    let mut output = ProcessOutput {
        exit_code: Some(2),
        stdout: serde_json::to_string(&issues).unwrap(),
        ..ProcessOutput::default()
    };
    let found = adapter
        .parse(&tree.project(), &tool(CheckKind::Unused), &output)
        .unwrap();
    assert_eq!(
        found
            .iter()
            .map(|f| f.rule.as_deref().unwrap())
            .collect::<Vec<_>>(),
        [
            "UnusedVariable",
            "PossiblyUnusedMethod",
            "UnnecessaryVarAnnotation"
        ]
    );
    assert!(found.iter().all(|f| f.kind == CheckKind::Unused));
    let found = adapter
        .parse(&tree.project(), &tool(CheckKind::Typecheck), &output)
        .unwrap();
    assert_eq!(found.len(), issues.len());
    assert!(
        found
            .iter()
            .any(|f| f.rule.as_deref() == Some("InvalidReturnType"))
    );

    issues = vec![invalid];
    output.stdout = serde_json::to_string(&issues).unwrap();
    assert!(
        adapter
            .parse(&tree.project(), &tool(CheckKind::Unused), &output)
            .unwrap()
            .is_empty()
    );
    output.stdout = "Could not parse psalm.xml".into();
    assert!(
        adapter
            .parse(&tree.project(), &tool(CheckKind::Unused), &output)
            .is_err()
    );
}

#[test]
fn test_failures_keep_messages_after_locations_and_flush_location_only_blocks() {
    let tree = Tree::new();
    let adapter = Ecosystems::from_env();
    for (runner, stdout) in [
        (
            "phpunit",
            "1) OrderTest::testOne\n./tests/OrderTest.php:12\nFirst assertion failed.\n\n2) OrderTest::testTwo\n./tests/OrderTest.php:23\n\n--\n\nThere was 1 failure:\n\n3) OrderTest::testThree\n./tests/OrderTest.php:36\n\nFAILURES!\nTests: 3, Assertions: 3, Failures: 3.",
        ),
        (
            "pest",
            "  FAILED  OrderTest::testOne\n  at tests/OrderTest.php:12\n    12▕ expect($order);\n  First assertion failed.\n\n  FAILED  OrderTest::testTwo\n  at tests/OrderTest.php:23\n\n  FAILED  OrderTest::testThree\n  at tests/OrderTest.php:36\n\n  Tests: 3 failed\n  Duration: 0.04s",
        ),
    ] {
        let tool = Tool {
            name: runner.into(),
            kind: CheckKind::Test,
            command: CommandSpec::new(runner, vec![], &tree.0, Duration::from_secs(1)),
        };
        let output = ProcessOutput {
            exit_code: Some(1),
            stdout: stdout.into(),
            ..ProcessOutput::default()
        };
        let findings = adapter.parse(&tree.project(), &tool, &output).unwrap();
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.location.line, f.message.as_str()))
                .collect::<Vec<_>>(),
            [
                (Some(12), "First assertion failed."),
                (Some(23), "OrderTest::testTwo"),
                (Some(36), "OrderTest::testThree")
            ],
            "{runner}"
        );
    }
}
