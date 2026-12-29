//! CTest `--show-only=json-v1` decoder and `--output-junit` XML parser.

use std::fs;
use std::path::PathBuf;

use hookah_application::error::PortError;
use hookah_application::ports::ProcessOutput;
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::project::Project;
use hookah_domain::toolchain::{Arg, CheckKind, Tool};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::Deserialize;

use crate::config::cpp::{CppConfig, load_project};
use crate::ecosystems::output::{cap, first_line, json_in};

use super::compact_tool_error;

/// CTest CLI option naming the JUnit XML output file.
pub(crate) const JUNIT_FLAG: &str = "--output-junit";

/// One test registered in CTest (`ctest --show-only=json-v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegisteredTest {
    pub(crate) name: String,
    pub(crate) command: Vec<String>,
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
        .map(|item| RegisteredTest {
            name: item.name,
            command: item.command,
        })
        .collect())
}

/// Parses CTest execution results using the JUnit XML file referenced in `tool.command.args`,
/// removing the temporary XML report after reading.
pub(crate) fn parse_ctest(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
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
    if summary.executed == 0 {
        return Err(PortError::new("ctest ran zero tests"));
    }
    let (cfg, _) = load_project(&project.root);
    let findings = summary
        .failures
        .into_iter()
        .map(|failure| to_finding(&cfg, failure))
        .collect::<Vec<_>>();
    if findings.is_empty() && output.exit_code != Some(0) {
        return Err(PortError::new(compact_tool_error("ctest", output)));
    }
    Ok(findings)
}

fn missing_junit_error(output: &ProcessOutput, fallback: &str) -> PortError {
    if output.exit_code != Some(0) {
        PortError::new(compact_tool_error("ctest", output))
    } else {
        PortError::new(fallback)
    }
}

fn junit_path_from_args(args: &[Arg]) -> Option<PathBuf> {
    for pair in args.windows(2) {
        if let [Arg::Literal(flag), Arg::Literal(path)] = pair
            && flag == JUNIT_FLAG
        {
            return Some(PathBuf::from(path));
        }
    }
    None
}

fn to_finding(cfg: &CppConfig, failure: TestFailure) -> Finding {
    let rel_path = test_source_for_name(cfg, &failure.name).unwrap_or_else(|| PathBuf::from("."));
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

fn test_source_for_name(cfg: &CppConfig, test_name: &str) -> Option<PathBuf> {
    cfg.test
        .iter()
        .find(|mapping| mapping.names.iter().any(|name| name == test_name))
        .and_then(|mapping| mapping.test_sources.first().cloned())
}

#[derive(Debug, Default)]
struct JunitSummary {
    executed: usize,
    failures: Vec<TestFailure>,
}

#[derive(Debug)]
struct TestFailure {
    name: String,
    message: String,
}

#[derive(Default)]
struct CaseState {
    name: String,
    status: Option<String>,
    skipped: bool,
    failed: bool,
    failure_attr: String,
    failure_body: String,
    system_out: String,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum TextTarget {
    #[default]
    None,
    Failure,
    SystemOut,
}

#[derive(Default)]
struct JunitParser {
    summary: JunitSummary,
    current: Option<CaseState>,
    target: TextTarget,
    saw_root: bool,
}

impl JunitParser {
    fn on_start(&mut self, start: &BytesStart<'_>, empty: bool) -> Result<(), String> {
        let name = local_name(start);
        if matches!(name.as_str(), "testsuite" | "testsuites") {
            self.saw_root = true;
            return Ok(());
        }
        if name == "testcase" {
            self.start_testcase(start, empty)?;
            return Ok(());
        }
        if let Some(case) = self.current.as_mut() {
            handle_case_child(case, &mut self.target, &name, start, empty)?;
        }
        Ok(())
    }

    fn start_testcase(&mut self, start: &BytesStart<'_>, empty: bool) -> Result<(), String> {
        let case = CaseState {
            name: attr_value(start, "name")?.unwrap_or_else(|| "unknown".into()),
            status: attr_value(start, "status")?,
            ..CaseState::default()
        };
        if empty {
            self.finish_case(case);
        } else {
            self.current = Some(case);
        }
        Ok(())
    }

    fn on_end(&mut self, end_name: &str) {
        if end_name == "testcase" {
            if let Some(case) = self.current.take() {
                self.finish_case(case);
            }
            self.target = TextTarget::None;
        } else if matches!(end_name, "failure" | "error" | "system-out") {
            self.target = TextTarget::None;
        }
    }

    fn on_text(&mut self, text: &str) {
        let Some(case) = self.current.as_mut() else {
            return;
        };
        match self.target {
            TextTarget::Failure => case.failure_body.push_str(text),
            TextTarget::SystemOut => case.system_out.push_str(text),
            TextTarget::None => {}
        }
    }

    fn finish_case(&mut self, case: CaseState) {
        let not_run = case.skipped
            || matches!(
                case.status.as_deref(),
                Some("notrun" | "skipped" | "disabled")
            );
        if not_run {
            return;
        }
        self.summary.executed += 1;
        let failed = case.failed || case.status.as_deref() == Some("fail");
        if failed {
            let message = pick_failure_message(&case);
            self.summary.failures.push(TestFailure {
                name: case.name,
                message,
            });
        }
    }
}

fn handle_case_child(
    case: &mut CaseState,
    target: &mut TextTarget,
    name: &str,
    start: &BytesStart<'_>,
    empty: bool,
) -> Result<(), String> {
    match name {
        "failure" | "error" => {
            case.failed = true;
            if let Some(msg) = attr_value(start, "message")?
                && case.failure_attr.is_empty()
            {
                case.failure_attr = msg;
            }
            if !empty {
                *target = TextTarget::Failure;
            }
        }
        "skipped" => case.skipped = true,
        "system-out" if !empty => *target = TextTarget::SystemOut,
        _ => {}
    }
    Ok(())
}

fn pick_failure_message(case: &CaseState) -> String {
    let body = first_line(&case.failure_body);
    if !body.is_empty() {
        return body;
    }
    let sys = first_line(&case.system_out);
    if !sys.is_empty() {
        return sys;
    }
    case.failure_attr.trim().to_owned()
}

fn parse_junit_xml(text: &str) -> Result<JunitSummary, String> {
    let mut reader = Reader::from_str(text);
    let mut parser = JunitParser::default();
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Eof => break,
            Event::Start(e) => parser.on_start(&e, false)?,
            Event::Empty(e) => parser.on_start(&e, true)?,
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                parser.on_end(&name);
            }
            Event::Text(t) => parser.on_text(&t.decode().map_err(|e| e.to_string())?),
            Event::CData(c) => parser.on_text(&c.decode().map_err(|e| e.to_string())?),
            Event::GeneralRef(r) => {
                let resolved = resolve_entity(&r)?;
                parser.on_text(&resolved);
            }
            _ => {}
        }
    }
    if !parser.saw_root {
        return Err("missing testsuite root element".into());
    }
    Ok(parser.summary)
}

fn resolve_entity(r: &quick_xml::events::BytesRef<'_>) -> Result<String, String> {
    let name = r.decode().map_err(|e| e.to_string())?;
    match r.resolve_char_ref().map_err(|e| e.to_string())? {
        Some(ch) => Ok(ch.to_string()),
        None => Ok(match name.as_ref() {
            "amp" => "&",
            "lt" => "<",
            "gt" => ">",
            "quot" => "\"",
            "apos" => "'",
            _ => "",
        }
        .to_owned()),
    }
}

fn local_name(start: &BytesStart<'_>) -> String {
    String::from_utf8_lossy(start.local_name().as_ref()).into_owned()
}

fn attr_value(start: &BytesStart<'_>, wanted: &str) -> Result<Option<String>, String> {
    for attr in start.attributes() {
        let attr = attr.map_err(|e| e.to_string())?;
        if attr.key.local_name().as_ref() == wanted.as_bytes() {
            let val = attr.unescape_value().map_err(|e| e.to_string())?;
            return Ok(Some(val.into_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use hookah_domain::project::Ecosystem;
    use hookah_domain::toolchain::CommandSpec;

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

    fn ctest_tool(root: &std::path::Path, junit_path: &std::path::Path) -> Tool {
        Tool {
            name: "ctest".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new(
                "ctest",
                vec![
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

        assert_eq!(
            tests,
            vec![
                RegisteredTest {
                    name: "Foo.A".into(),
                    command: vec!["/b/foo".into()],
                },
                RegisteredTest {
                    name: "Foo.B".into(),
                    command: vec![],
                },
            ]
        );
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
        let tool = ctest_tool(&dir, &junit);
        let out = ProcessOutput {
            exit_code: Some(8),
            ..ProcessOutput::default()
        };

        let findings = parse_ctest(&proj, &tool, &out).unwrap();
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
    fn parse_ctest_errors_when_zero_tests_executed_even_on_exit_zero() {
        let dir = scratch_dir("zero");
        let junit = dir.join("junit.xml");
        fs::write(&junit, r#"<testsuite name="t" tests="0"></testsuite>"#).unwrap();
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let tool = ctest_tool(&dir, &junit);
        let out = ProcessOutput {
            exit_code: Some(0),
            ..ProcessOutput::default()
        };

        let err = parse_ctest(&proj, &tool, &out).unwrap_err();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(err.message(), "ctest ran zero tests");
    }

    #[test]
    fn decode_show_only_json_rejects_missing_or_invalid_schema_json() {
        let no_json = decode_show_only_json("plain text");
        let wrong_schema = decode_show_only_json(r#"{"other":1}"#);

        assert!(no_json.is_err());
        assert!(wrong_schema.is_err());
    }

    #[test]
    fn parse_ctest_handles_missing_arg_missing_file_malformed_xml_and_nonzero_empty_findings() {
        let dir = scratch_dir("errors");
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let no_flag_tool = Tool {
            name: "ctest".into(),
            kind: CheckKind::Test,
            command: CommandSpec::new("ctest", vec![], &dir, Duration::from_secs(10)),
        };
        let ok = ProcessOutput {
            exit_code: Some(0),
            ..ProcessOutput::default()
        };
        let fail = ProcessOutput {
            exit_code: Some(8),
            stderr: "ctest crashed\n".into(),
            ..ProcessOutput::default()
        };
        let bad_xml = dir.join("bad.xml");
        fs::write(&bad_xml, "<other/>").unwrap();
        let pass_xml = dir.join("pass.xml");
        fs::write(
            &pass_xml,
            r#"<testsuites><testsuite><testcase name="A"/></testsuite></testsuites>"#,
        )
        .unwrap();

        let no_flag_ok = parse_ctest(&proj, &no_flag_tool, &ok).unwrap_err();
        let no_flag_fail = parse_ctest(&proj, &no_flag_tool, &fail).unwrap_err();
        let missing_file =
            parse_ctest(&proj, &ctest_tool(&dir, &dir.join("none.xml")), &ok).unwrap_err();
        let malformed = parse_ctest(&proj, &ctest_tool(&dir, &bad_xml), &ok).unwrap_err();
        let nonzero_pass = parse_ctest(&proj, &ctest_tool(&dir, &pass_xml), &fail).unwrap_err();
        let _ = fs::remove_dir_all(&dir);

        assert!(no_flag_ok.message().contains("missing --output-junit"));
        assert!(no_flag_fail.message().contains("ctest crashed"));
        assert!(missing_file.message().contains("no JUnit XML"));
        assert!(malformed.message().contains("missing testsuite"));
        assert!(nonzero_pass.message().contains("ctest crashed"));
    }

    #[test]
    fn parse_junit_xml_handles_skipped_system_out_attr_fallback_cdata_and_entities() {
        let dir = scratch_dir("rich");
        let junit = dir.join("rich.xml");
        fs::write(
            &junit,
            concat!(
                r#"<testsuites><testsuite>"#,
                r#"<testcase name="Skip.Attr" status="notrun"/>"#,
                r#"<testcase name="Skip.Tag"><skipped/></testcase>"#,
                r#"<testcase name="Fail.SysOut" status="fail"><system-out><![CDATA[sys ]]>&#65;&amp;&lt;&gt;&quot;&apos;</system-out></testcase>"#,
                r#"<testcase name="Fail.Attr"><error message="attr msg"/></testcase>"#,
                r#"<testcase name="Fail.Bare" status="fail"></testcase>"#,
                r#"</testsuite></testsuites>"#,
            ),
        )
        .unwrap();
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let out = ProcessOutput {
            exit_code: Some(8),
            ..ProcessOutput::default()
        };

        let findings = parse_ctest(&proj, &ctest_tool(&dir, &junit), &out).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(findings.len(), 3);
        assert_eq!(findings[0].location, Location::file("."));
        assert_eq!(findings[0].message, "sys A&<>\"'");
        assert_eq!(findings[1].message, "attr msg");
        assert_eq!(findings[2].message, "test Fail.Bare failed");
    }

    #[test]
    fn parse_ctest_excludes_skipped_only_suites_and_ignores_empty_system_out_tag() {
        let dir = scratch_dir("skip-only");
        let proj = Project {
            root: dir.clone(),
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        };
        let status_skip = dir.join("status_skip.xml");
        fs::write(
            &status_skip,
            r#"<testsuite><testcase name="A" status="notrun"/></testsuite>"#,
        )
        .unwrap();
        let elem_skip = dir.join("elem_skip.xml");
        fs::write(
            &elem_skip,
            r#"<testsuite><testcase name="B"><skipped/></testcase></testsuite>"#,
        )
        .unwrap();
        let empty_sysout = dir.join("empty_sysout.xml");
        fs::write(
            &empty_sysout,
            r#"<testsuite><testcase name="C" status="fail"><system-out/>trailing text</testcase></testsuite>"#,
        )
        .unwrap();
        let ok = ProcessOutput {
            exit_code: Some(0),
            ..ProcessOutput::default()
        };
        let fail = ProcessOutput {
            exit_code: Some(8),
            ..ProcessOutput::default()
        };

        let status_err = parse_ctest(&proj, &ctest_tool(&dir, &status_skip), &ok).unwrap_err();
        let elem_err = parse_ctest(&proj, &ctest_tool(&dir, &elem_skip), &ok).unwrap_err();
        let findings = parse_ctest(&proj, &ctest_tool(&dir, &empty_sysout), &fail).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(status_err.message(), "ctest ran zero tests");
        assert_eq!(elem_err.message(), "ctest ran zero tests");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].message, "test C failed");
    }
}
