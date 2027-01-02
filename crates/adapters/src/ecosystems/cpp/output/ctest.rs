//! CTest `--show-only=json-v1` decoder and strict `--output-junit` XML parser.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use hookah_application::error::PortError;
use hookah_application::ports::{ParseOutcome, ProcessOutput};
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::project::Project;
use hookah_domain::toolchain::{Arg, CheckKind, Tool};
use serde::Deserialize;

use crate::config::cpp::CppConfig;
use crate::config::env::{self, Host};
use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::cpp::tests::TestConfigSnapshots;
use crate::ecosystems::cpp::tests::cmake::parse_anchored_exact_regex;
use crate::ecosystems::output::{cap, json_in};
use crate::store::cache_dir::project_cache_dir;

use super::compact_tool_error;

mod junit;
use junit::{JunitSummary, TestFailure, parse_junit_xml};

/// CTest CLI option naming the JUnit XML output file.
pub(crate) const JUNIT_FLAG: &str = "--output-junit";

/// One test registered in CTest (`ctest --show-only=json-v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegisteredTest {
    pub(crate) name: String,
    pub(crate) command: Vec<String>,
    pub(crate) working_directory: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct ShowOnlyDoc {
    tests: Vec<RawRegisteredTest>,
}

#[derive(Debug, Deserialize)]
struct RawRegisteredTest {
    name: String,
    #[serde(default)]
    command: Vec<String>,
    #[serde(default)]
    properties: Vec<RawTestProperty>,
}

#[derive(Debug, Deserialize)]
struct RawTestProperty {
    name: String,
    #[serde(default)]
    value: serde_json::Value,
}

/// Decodes `ctest --show-only=json-v1` stdout into registered tests.
pub(crate) fn decode_show_only_json(stdout: &str) -> Result<Vec<RegisteredTest>, PortError> {
    let value = json_in(stdout).ok_or_else(|| {
        PortError::new("ctest --show-only=json-v1 returned no valid JSON document")
    })?;
    let doc: ShowOnlyDoc = serde_json::from_value(value)
        .map_err(|err| PortError::new(format!("invalid ctest --show-only=json-v1 JSON: {err}")))?;
    Ok(doc
        .tests
        .into_iter()
        .map(|item| {
            let working_directory = item
                .properties
                .into_iter()
                .find(|prop| prop.name == "WORKING_DIRECTORY")
                .and_then(|prop| prop.value.as_str().map(str::trim).map(str::to_owned))
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from);
            RegisteredTest {
                name: item.name,
                command: item.command,
                working_directory,
            }
        })
        .collect())
}

/// Removes any temporary JUnit XML file referenced by `tool`, verifying it resides inside
/// Hookah's project cache directory (or removing the exact allocated path on cleanup).
pub(crate) fn cleanup_junit_file(project_root: &Path, tool: &Tool) {
    let Some(junit_path) = junit_path_from_args(&tool.command.args) else {
        return;
    };
    if let Ok(cache_dir) = project_cache_dir(project_root) {
        let cache_key = canonical_key(&cache_dir);
        let file_key = canonical_key(&junit_path);
        if file_key.starts_with(&cache_key) {
            let _ = fs::remove_file(&junit_path);
        }
    }
}

/// Parses CTest execution results using the JUnit XML file referenced in `tool.command.args`,
/// returning an error on incomplete coverage (for callers expecting `Result<Vec<Finding>>`).
pub(crate) fn parse_ctest_with_host(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
    host: &Host,
    snapshots: Option<&TestConfigSnapshots>,
) -> Result<Vec<Finding>, PortError> {
    let outcome = parse_ctest_with_coverage(project, tool, output, host, snapshots)?;
    if let Some(reason) = outcome.incomplete {
        return Err(PortError::new(reason));
    }
    Ok(outcome.findings)
}

/// Parses CTest execution results, validating XML structure, multi-level declared counts, and
/// exact coverage against the verified `-R` selection names while preserving real failure
/// findings alongside any incomplete-coverage reason.
pub(crate) fn parse_ctest_with_coverage(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
    host: &Host,
    snapshots: Option<&TestConfigSnapshots>,
) -> Result<ParseOutcome, PortError> {
    let Some(junit_path) = junit_path_from_args(&tool.command.args) else {
        return Err(missing_junit_error(
            output,
            "ctest invocation missing --output-junit report path",
        ));
    };
    let read_result = fs::read_to_string(&junit_path);
    let _ = fs::remove_file(&junit_path);
    let xml = match read_result {
        Ok(text) => text,
        Err(_) => {
            return Err(missing_junit_error(
                output,
                "ctest produced no JUnit XML report",
            ));
        }
    };
    let summary = match parse_junit_xml(&xml) {
        Ok(parsed) => parsed,
        Err(reason) => {
            return Err(missing_junit_error(
                output,
                &format!("malformed ctest JUnit XML: {reason}"),
            ));
        }
    };
    let Some(verified) = verified_names_from_args(&tool.command.args) else {
        return Err(missing_junit_error(
            output,
            "ctest invocation missing verified -R test selection",
        ));
    };
    let (cfg, _) = env::resolve_cpp(&project.root, host);
    let findings: Vec<Finding> = summary
        .failures
        .iter()
        .map(|failure| to_finding(&project.root, &cfg, snapshots, failure))
        .collect();
    let coverage_err = validate_verified_coverage(&verified, &summary).err();
    if let Some(err) = coverage_err {
        return Ok(ParseOutcome {
            findings,
            incomplete: Some(err.to_string()),
        });
    }
    if findings.is_empty() && output.exit_code != Some(0) {
        return Err(PortError::new(compact_tool_error("ctest", output)));
    }
    Ok(ParseOutcome {
        findings,
        incomplete: None,
    })
}

fn validate_verified_coverage(
    verified: &[String],
    summary: &JunitSummary,
) -> Result<(), PortError> {
    if summary.executed_names.is_empty() && summary.skipped_names.is_empty() {
        return Err(PortError::new("ctest ran zero tests"));
    }
    let expected: BTreeSet<&str> = verified.iter().map(String::as_str).collect();
    let executed: BTreeSet<&str> = summary.executed_names.iter().map(String::as_str).collect();
    let skipped: BTreeSet<&str> = summary.skipped_names.iter().map(String::as_str).collect();

    let unexpected: Vec<&str> = executed
        .iter()
        .chain(skipped.iter())
        .copied()
        .filter(|name| !expected.contains(name))
        .collect();
    if !unexpected.is_empty() {
        return Err(PortError::new(format!(
            "ctest reported unexpected test(s): {}",
            unexpected.join(", ")
        )));
    }
    let disabled: Vec<&str> = verified
        .iter()
        .map(String::as_str)
        .filter(|name| skipped.contains(name))
        .collect();
    if !disabled.is_empty() {
        return Err(PortError::new(format!(
            "ctest skipped or disabled requested test(s): {}",
            disabled.join(", ")
        )));
    }
    let missing: Vec<&str> = verified
        .iter()
        .map(String::as_str)
        .filter(|name| !executed.contains(name))
        .collect();
    if !missing.is_empty() {
        return Err(PortError::new(format!(
            "ctest did not execute requested test(s): {}",
            missing.join(", ")
        )));
    }
    Ok(())
}

fn missing_junit_error(output: &ProcessOutput, fallback: &str) -> PortError {
    if output.exit_code != Some(0) {
        PortError::new(compact_tool_error("ctest", output))
    } else {
        PortError::new(fallback)
    }
}

pub(crate) fn junit_path_from_args(args: &[Arg]) -> Option<PathBuf> {
    for pair in args.windows(2) {
        if let [Arg::Literal(flag), Arg::Literal(path)] = pair
            && flag == JUNIT_FLAG
        {
            return Some(PathBuf::from(path));
        }
    }
    None
}

fn verified_names_from_args(args: &[Arg]) -> Option<Vec<String>> {
    for pair in args.windows(2) {
        if let [Arg::Literal(flag), Arg::Literal(pattern)] = pair
            && flag == "-R"
        {
            return parse_anchored_exact_regex(pattern);
        }
    }
    None
}

fn to_finding(
    project_root: &Path,
    cfg: &CppConfig,
    snapshots: Option<&TestConfigSnapshots>,
    failure: &TestFailure,
) -> Finding {
    let rel_path = test_source_for_name(project_root, cfg, snapshots, &failure.name)
        .unwrap_or_else(|| PathBuf::from("."));
    let msg = if failure.message.is_empty() {
        format!("test {} failed", failure.name)
    } else {
        cap(&failure.message, 200)
    };
    Finding::new(
        CheckKind::Test,
        Severity::Error,
        Location::file(rel_path),
        msg,
    )
    .with_rule(format!("ctest/{}", failure.name))
}

fn test_source_for_name(
    project_root: &Path,
    cfg: &CppConfig,
    snapshots: Option<&TestConfigSnapshots>,
    test_name: &str,
) -> Option<PathBuf> {
    if let Some(selected) =
        snapshots.and_then(|snap| snap.selected_test_source(project_root, test_name))
    {
        return selected;
    }
    let mut distinct = BTreeSet::new();
    for mapping in &cfg.test {
        if mapping.names.iter().any(|name| name == test_name)
            && let Some(src) = mapping.test_sources.first()
        {
            distinct.insert(src.clone());
        }
    }
    if distinct.len() == 1 {
        distinct.into_iter().next()
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use hookah_domain::project::Ecosystem;
    use hookah_domain::toolchain::CommandSpec;

    use crate::ecosystems::cpp::tests::cmake::anchored_exact_regex;

    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hookah-ctest-out-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn empty_host() -> Host {
        Host {
            var: Box::new(|_| None),
            windows: cfg!(windows),
        }
    }

    fn ctest_tool(root: &Path, junit_path: &Path, names: &[&str]) -> Tool {
        let owned: Vec<String> = names.iter().map(|s| (*s).to_owned()).collect();
        let regex = anchored_exact_regex(&owned);
        Tool {
            name: "ctest".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new(
                "ctest",
                vec![
                    Arg::Literal("-R".into()),
                    Arg::Literal(regex),
                    Arg::Literal(JUNIT_FLAG.into()),
                    Arg::Literal(junit_path.to_string_lossy().into_owned()),
                ],
                root,
                Duration::from_secs(60),
            ),
        }
    }

    #[test]
    fn decode_show_only_json_parses_tests_with_and_without_commands() {
        let stdout = r#"{"tests":[{"name":"Foo.A","command":["/b/foo"]},{"name":"Foo.B"}]}"#;

        let tests = decode_show_only_json(stdout).unwrap();

        assert_eq!(tests.len(), 2);
        assert_eq!(tests[0].name, "Foo.A");
        assert_eq!(tests[1].command, Vec::<String>::new());
    }

    #[test]
    fn decodes_only_nonblank_working_directory_properties() {
        let stdout = r#"{"tests":[
          {"name":"Set","properties":[{"name":"LABELS","value":"fast"},
           {"name":"WORKING_DIRECTORY","value":" build/tests "}]},
          {"name":"Blank","properties":[{"name":"WORKING_DIRECTORY","value":"  "}]}
        ]}"#;

        let tests = decode_show_only_json(stdout).unwrap();

        assert_eq!(
            tests[0].working_directory,
            Some(PathBuf::from("build/tests"))
        );
        assert_eq!(tests[1].working_directory, None);
    }

    #[test]
    fn junit_checks_each_declared_count_even_when_its_pair_is_absent() {
        for attr in ["failures", "errors", "skipped", "disabled"] {
            let xml = format!(r#"<testsuite {attr}="1"><testcase name="Pass"/></testsuite>"#);
            let result = parse_junit_xml(&xml);
            assert!(
                result.is_err_and(|reason| reason.contains("found 0")),
                "{attr}"
            );
        }
        for count in ["", "+1", "-1", "x"] {
            let xml = format!(r#"<testsuite tests="{count}"><testcase name="Pass"/></testsuite>"#);
            assert!(
                parse_junit_xml(&xml)
                    .is_err_and(|reason| reason.contains("invalid testsuite tests count"))
            );
        }
    }

    #[test]
    fn junit_reconciles_nested_failures_and_reports_the_first_message() {
        let xml = r#"<testsuites tests="2" errors="1" skipped="1">
            <testsuite><testcase name="Failed"><error message="first"/><failure message="second"/></testcase></testsuite>
            <testsuite><testcase name="Off" status="disabled"/></testsuite>
        </testsuites>"#;

        let summary = parse_junit_xml(xml).unwrap();

        assert_eq!(summary.executed_names, ["Failed"]);
        assert_eq!(summary.skipped_names, ["Off"]);
        assert_eq!(summary.failures[0].message, "first");
    }

    #[test]
    fn junit_collects_decoded_failure_text_before_other_messages() {
        let xml = r#"<testsuite tests="1" failures="1">
          <testcase name="Broken"><failure message="attribute"><![CDATA[bad]]> &amp; &lt;x&gt; &apos;y&apos; &#33;</failure><system-out>fallback</system-out></testcase>
        </testsuite>"#;

        let summary = parse_junit_xml(xml).unwrap();

        assert_eq!(summary.failures[0].message, "bad & <x> 'y' !");
    }

    #[test]
    fn junit_uses_system_output_when_failure_has_no_body() {
        let xml = r#"<testsuite><testcase name="Broken"><failure message="attribute"/><system-out>actual failure</system-out></testcase></testsuite>"#;

        let summary = parse_junit_xml(xml).unwrap();

        assert_eq!(summary.failures[0].message, "actual failure");
    }

    #[test]
    fn junit_ignores_text_after_an_empty_system_output_element() {
        let xml = r#"<testsuite><testcase name="Broken"><failure message="attribute"/><system-out/><system-err>stderr text</system-err></testcase></testsuite>"#;

        let summary = parse_junit_xml(xml).unwrap();

        assert_eq!(summary.failures[0].message, "attribute");
    }

    #[test]
    fn junit_skipped_child_marks_a_test_as_not_run() {
        let xml = r#"<testsuite tests="1" skipped="1"><testcase name="Skipped"><skipped/></testcase></testsuite>"#;

        let summary = parse_junit_xml(xml).unwrap();

        assert_eq!(summary.skipped_names, ["Skipped"]);
        assert!(summary.executed_names.is_empty());
    }

    #[test]
    fn coverage_dispatch_accepts_clean_ctest_and_rejects_unexplained_exit() {
        let root = scratch_dir("coverage-exit");
        let junit = root.join("junit.xml");
        let project = Project {
            root: root.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let tool = ctest_tool(&root, &junit, &["Passed"]);
        let xml = r#"<testsuite tests="1"><testcase name="Passed"/></testsuite>"#;
        let parse_exit = |exit_code| {
            fs::write(&junit, xml).unwrap();
            super::super::parse_with_coverage_and_host(
                &project,
                &tool,
                &ProcessOutput {
                    exit_code: Some(exit_code),
                    ..ProcessOutput::default()
                },
                &empty_host(),
                None,
                None,
            )
        };

        let clean = parse_exit(0).unwrap();
        let failed = parse_exit(8).unwrap_err();
        fs::remove_dir_all(root).unwrap();

        assert!(clean.findings.is_empty());
        assert_eq!(clean.incomplete, None);
        assert_eq!(failed.message(), "ctest failed with exit code 8");
    }

    #[test]
    fn parse_ctest_emits_findings_with_mapped_test_source_and_cleans_up_xml() {
        let dir = scratch_dir("fail");
        fs::write(
            dir.join(".hookah.toml"),
            r#"
[cpp]
tests = "ctest"
[[cpp.test]]
sources = ["src/math.cpp"]
test_sources = ["tests/math_test.cpp"]
target = "math_test"
names = ["Math.Adds"]
"#,
        )
        .unwrap();
        let junit = dir.join("junit.xml");
        fs::write(
            &junit,
            r#"<testsuite name="t" tests="1" failures="1"><testcase name="Math.Adds" status="fail"><failure message="Failed">expected 4, got 5</failure></testcase></testsuite>"#,
        )
        .unwrap();
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let tool = ctest_tool(&dir, &junit, &["Math.Adds"]);
        let out = ProcessOutput {
            exit_code: Some(8),
            ..ProcessOutput::default()
        };

        let findings = parse_ctest_with_host(&proj, &tool, &out, &empty_host(), None).unwrap();
        let cleaned = !junit.exists();
        let _ = fs::remove_dir_all(&dir);

        assert!(cleaned);
        assert_eq!(
            findings,
            vec![
                Finding::new(
                    CheckKind::Test,
                    Severity::Error,
                    Location::file("tests/math_test.cpp"),
                    "expected 4, got 5",
                )
                .with_rule("ctest/Math.Adds")
            ]
        );
    }

    #[test]
    fn parse_ctest_rejects_disabled_requested_test_and_wrong_reported_name() {
        let dir = scratch_dir("coverage");
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let mixed = dir.join("mixed.xml");
        fs::write(
            &mixed,
            r#"<testsuite tests="2" failures="0"><testcase name="CaseA" status="run"/><testcase name="CaseB" status="disabled"/></testsuite>"#,
        )
        .unwrap();
        let wrong = dir.join("wrong.xml");
        fs::write(
            &wrong,
            r#"<testsuite tests="1" failures="0"><testcase name="Wrong" status="run"/></testsuite>"#,
        )
        .unwrap();
        let ok = ProcessOutput {
            exit_code: Some(0),
            ..ProcessOutput::default()
        };

        let disabled_err = parse_ctest_with_host(
            &proj,
            &ctest_tool(&dir, &mixed, &["CaseA", "CaseB"]),
            &ok,
            &empty_host(),
            None,
        )
        .unwrap_err();
        let wrong_err = parse_ctest_with_host(
            &proj,
            &ctest_tool(&dir, &wrong, &["One"]),
            &ok,
            &empty_host(),
            None,
        )
        .unwrap_err();
        let _ = fs::remove_dir_all(&dir);

        assert!(disabled_err.message().contains("CaseB"));
        assert!(wrong_err.message().contains("Wrong"));
    }

    #[test]
    fn parse_junit_rejects_truncated_xml_multiple_roots_count_mismatch_and_unknown_status() {
        let truncated =
            parse_junit_xml(r#"<testsuite tests="2"><testcase name="One"/><testcase name="Two">"#);
        let open_suite = parse_junit_xml(r#"<testsuite tests="1"><testcase name="One"/>"#);
        let multi_root = parse_junit_xml(
            r#"<testsuite tests="1"><testcase name="One"/></testsuite><testsuite tests="1"><testcase name="Two"/></testsuite>"#,
        );
        let bad_count =
            parse_junit_xml(r#"<testsuite tests="2"><testcase name="One"/></testsuite>"#);
        let unknown_status = parse_junit_xml(
            r#"<testsuite tests="1"><testcase name="One" status="timeout"/></testsuite>"#,
        );

        assert!(truncated.unwrap_err().contains("truncated"));
        assert!(open_suite.unwrap_err().contains("truncated"));
        assert!(multi_root.unwrap_err().contains("multiple root"));
        assert!(bad_count.unwrap_err().contains("tests=2"));
        assert!(unknown_status.unwrap_err().contains("unrecognized"));
    }

    #[test]
    fn parse_junit_treats_status_failed_without_failure_child_as_failure() {
        let summary = parse_junit_xml(
            r#"<testsuite tests="1" failures="1"><testcase name="One" status="failed"/></testsuite>"#,
        )
        .unwrap();

        assert_eq!(summary.executed_names, vec!["One"]);
        assert_eq!(summary.failures.len(), 1);
        assert_eq!(summary.failures[0].name, "One");
    }

    #[test]
    fn parse_junit_reconciles_testsuites_wrapper_and_skipped_disabled_counts() {
        let wrapper_mismatch = parse_junit_xml(
            r#"<testsuites tests="2" failures="1"><testsuite tests="1"><testcase name="One"/></testsuite></testsuites>"#,
        );
        let skipped_mismatch = parse_junit_xml(
            r#"<testsuite tests="1" skipped="1"><testcase name="One"/></testsuite>"#,
        );
        let disabled_mismatch = parse_junit_xml(
            r#"<testsuite tests="1" disabled="1"><testcase name="One"/></testsuite>"#,
        );
        let bad_format =
            parse_junit_xml(r#"<testsuite tests="+1"><testcase name="One"/></testsuite>"#);
        let valid_ctest = parse_junit_xml(
            r#"<testsuites tests="3" failures="1" disabled="1" skipped="0"><testsuite tests="3" failures="1" disabled="1" skipped="0"><testcase name="One" status="run"/><testcase name="Two" status="disabled"/><testcase name="Three" status="fail"><failure message="Failed"/></testcase></testsuite></testsuites>"#,
        );

        assert!(wrapper_mismatch.unwrap_err().contains("testsuites"));
        assert!(skipped_mismatch.unwrap_err().contains("skipped/disabled"));
        assert!(disabled_mismatch.unwrap_err().contains("skipped/disabled"));
        assert!(bad_format.unwrap_err().contains("invalid testsuite tests"));
        let ok = valid_ctest.unwrap();
        assert_eq!(ok.executed_names, vec!["One", "Three"]);
        assert_eq!(ok.skipped_names, vec!["Two"]);
        assert_eq!(ok.failures.len(), 1);
    }

    #[test]
    fn parse_ctest_with_coverage_preserves_failure_finding_alongside_disabled_sibling() {
        let dir = scratch_dir("partial-fail");
        let junit = dir.join("junit.xml");
        fs::write(
            &junit,
            r#"<testsuite tests="2" failures="1" disabled="1" skipped="0"><testcase name="One" status="fail"><failure message="Failed">boom</failure></testcase><testcase name="Two" status="disabled"/></testsuite>"#,
        )
        .unwrap();
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let tool = ctest_tool(&dir, &junit, &["One", "Two"]);
        let out = ProcessOutput {
            exit_code: Some(8),
            ..ProcessOutput::default()
        };

        let outcome = super::super::parse_with_coverage_and_host(
            &proj,
            &tool,
            &out,
            &empty_host(),
            None,
            None,
        )
        .unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(outcome.findings.len(), 1);
        assert_eq!(outcome.findings[0].rule.as_deref(), Some("ctest/One"));
        assert!(outcome.incomplete.as_deref().unwrap().contains("Two"));
    }

    fn assert_junit_count_rejected(xml: &str) {
        let err = parse_junit_xml(xml).unwrap_err();
        assert!(
            err.contains("exceeding observed cases") || err.contains("overflows"),
            "expected overflow/excess rejection for {xml}, got: {err}"
        );
    }

    #[test]
    fn parse_junit_rejects_overflowing_skipped_on_testsuite() {
        let max = usize::MAX;
        let xml = format!(
            r#"<testsuite tests="1" skipped="{max}" disabled="1"><testcase name="One" status="run"/></testsuite>"#
        );
        assert_junit_count_rejected(&xml);
    }

    #[test]
    fn parse_junit_rejects_overflowing_skipped_on_testsuites() {
        let max = usize::MAX;
        let xml = format!(
            r#"<testsuites tests="1" skipped="{max}" disabled="1"><testsuite tests="1"><testcase name="One" status="run"/></testsuite></testsuites>"#
        );
        assert_junit_count_rejected(&xml);
    }

    #[test]
    fn parse_junit_rejects_overflowing_failures_on_testsuite() {
        let max = usize::MAX;
        let xml = format!(
            r#"<testsuite tests="1" failures="{max}" errors="1"><testcase name="One" status="run"/></testsuite>"#
        );
        assert_junit_count_rejected(&xml);
    }

    #[test]
    fn parse_junit_rejects_overflowing_failures_on_testsuites() {
        let max = usize::MAX;
        let xml = format!(
            r#"<testsuites tests="1" failures="{max}" errors="1"><testsuite tests="1"><testcase name="One" status="run"/></testsuite></testsuites>"#
        );
        assert_junit_count_rejected(&xml);
    }
}
