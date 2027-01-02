use crate::ecosystems::output::first_line;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

#[derive(Debug, Default)]
pub(super) struct JunitSummary {
    pub(super) executed_names: Vec<String>,
    pub(super) skipped_names: Vec<String>,
    pub(super) failures: Vec<TestFailure>,
}

#[derive(Debug)]
pub(super) struct TestFailure {
    pub(super) name: String,
    pub(super) message: String,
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

#[derive(Default)]
struct SuiteCounts {
    tag: String,
    declared_tests: Option<usize>,
    declared_failures: Option<usize>,
    declared_errors: Option<usize>,
    declared_skipped: Option<usize>,
    declared_disabled: Option<usize>,
    actual_cases: usize,
    actual_failures: usize,
    actual_not_run: usize,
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
    open_tags: Vec<String>,
    suite_stack: Vec<SuiteCounts>,
    current: Option<CaseState>,
    target: TextTarget,
    saw_root: bool,
}

impl JunitParser {
    fn on_start(&mut self, start: &BytesStart<'_>, empty: bool) -> Result<(), String> {
        let name = local_name(start);
        let parent_is_testsuite = self.open_tags.last().is_some_and(|tag| tag == "testsuite");
        if self.open_tags.is_empty() {
            if self.saw_root {
                return Err("multiple root elements in JUnit XML".into());
            }
            if !matches!(name.as_str(), "testsuite" | "testsuites") {
                return Err(format!("unexpected root element <{name}>"));
            }
            self.saw_root = true;
        }
        if !empty {
            self.open_tags.push(name.clone());
        }
        if matches!(name.as_str(), "testsuite" | "testsuites") {
            let counts = parse_suite_counts(&name, start)?;
            if empty {
                verify_suite_counts(&counts)?;
            } else {
                self.suite_stack.push(counts);
            }
            return Ok(());
        }
        if name == "testcase" {
            if !parent_is_testsuite {
                return Err("<testcase> must appear directly inside <testsuite>".into());
            }
            return self.start_testcase(start, empty);
        }
        if let Some(case) = self.current.as_mut() {
            handle_case_child(case, &mut self.target, &name, start, empty)?;
        }
        Ok(())
    }

    fn start_testcase(&mut self, start: &BytesStart<'_>, empty: bool) -> Result<(), String> {
        if self.current.is_some() {
            return Err("nested <testcase> element".into());
        }
        let name = attr_value(start, "name")?
            .filter(|n| !n.trim().is_empty())
            .ok_or_else(|| "testcase missing non-empty name attribute".to_owned())?;
        let case = CaseState {
            name,
            status: attr_value(start, "status")?,
            ..CaseState::default()
        };
        if empty {
            self.finish_case(case)?;
        } else {
            self.current = Some(case);
        }
        Ok(())
    }

    fn on_end(&mut self, end_name: &str) -> Result<(), String> {
        let Some(expected) = self.open_tags.pop() else {
            return Err(format!("unexpected closing tag </{end_name}>"));
        };
        if expected != end_name {
            return Err(format!(
                "mismatched closing tag </{end_name}> for <{expected}>"
            ));
        }
        if matches!(end_name, "testsuite" | "testsuites")
            && let Some(counts) = self.suite_stack.pop()
        {
            verify_suite_counts(&counts)?;
            if let Some(parent_suite) = self.suite_stack.last_mut() {
                parent_suite.actual_cases = parent_suite
                    .actual_cases
                    .checked_add(counts.actual_cases)
                    .ok_or_else(|| "JUnit XML total testcase count overflows".to_owned())?;
                parent_suite.actual_failures = parent_suite
                    .actual_failures
                    .checked_add(counts.actual_failures)
                    .ok_or_else(|| "JUnit XML total failure count overflows".to_owned())?;
                parent_suite.actual_not_run = parent_suite
                    .actual_not_run
                    .checked_add(counts.actual_not_run)
                    .ok_or_else(|| "JUnit XML total skipped count overflows".to_owned())?;
            }
        }
        if end_name == "testcase" {
            if let Some(case) = self.current.take() {
                self.finish_case(case)?;
            }
            self.target = TextTarget::None;
        } else if matches!(end_name, "failure" | "error" | "system-out") {
            self.target = TextTarget::None;
        }
        Ok(())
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

    fn finish_case(&mut self, case: CaseState) -> Result<(), String> {
        let status_kind = classify_status(case.status.as_deref())?;
        let not_run = case.skipped || status_kind == CaseStatusKind::Skipped;
        let failed = case.failed || status_kind == CaseStatusKind::Failed;
        if let Some(suite) = self.suite_stack.last_mut() {
            suite.actual_cases = suite
                .actual_cases
                .checked_add(1)
                .ok_or_else(|| "JUnit XML testcase count overflows".to_owned())?;
            if not_run {
                suite.actual_not_run = suite
                    .actual_not_run
                    .checked_add(1)
                    .ok_or_else(|| "JUnit XML skipped count overflows".to_owned())?;
            } else if failed {
                suite.actual_failures = suite
                    .actual_failures
                    .checked_add(1)
                    .ok_or_else(|| "JUnit XML failure count overflows".to_owned())?;
            }
        }
        if not_run {
            self.summary.skipped_names.push(case.name);
            return Ok(());
        }
        self.summary.executed_names.push(case.name.clone());
        if failed {
            let message = pick_failure_message(&case);
            self.summary.failures.push(TestFailure {
                name: case.name,
                message,
            });
        }
        Ok(())
    }

    fn finish_document(self) -> Result<JunitSummary, String> {
        if !self.saw_root {
            return Err("missing testsuite root element".into());
        }
        if !self.open_tags.is_empty() || self.current.is_some() {
            return Err("truncated JUnit XML: unclosed element".into());
        }
        Ok(self.summary)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaseStatusKind {
    Run,
    Failed,
    Skipped,
}

fn classify_status(status: Option<&str>) -> Result<CaseStatusKind, String> {
    let Some(raw) = status else {
        return Ok(CaseStatusKind::Run);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "run" | "pass" | "passed" | "ok" => Ok(CaseStatusKind::Run),
        "fail" | "failed" | "error" => Ok(CaseStatusKind::Failed),
        "notrun" | "skipped" | "disabled" => Ok(CaseStatusKind::Skipped),
        other => Err(format!("unrecognized testcase status {other:?}")),
    }
}

fn parse_suite_counts(tag: &str, start: &BytesStart<'_>) -> Result<SuiteCounts, String> {
    Ok(SuiteCounts {
        tag: tag.to_owned(),
        declared_tests: parse_optional_count(tag, start, "tests")?,
        declared_failures: parse_optional_count(tag, start, "failures")?,
        declared_errors: parse_optional_count(tag, start, "errors")?,
        declared_skipped: parse_optional_count(tag, start, "skipped")?,
        declared_disabled: parse_optional_count(tag, start, "disabled")?,
        actual_cases: 0,
        actual_failures: 0,
        actual_not_run: 0,
    })
}

fn parse_optional_count(
    tag: &str,
    start: &BytesStart<'_>,
    attr: &str,
) -> Result<Option<usize>, String> {
    let Some(raw) = attr_value(start, attr)? else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid {tag} {attr} count {raw:?}"));
    }
    trimmed
        .parse::<usize>()
        .map(Some)
        .map_err(|_| format!("invalid {tag} {attr} count {raw:?}"))
}

fn verify_suite_counts(counts: &SuiteCounts) -> Result<(), String> {
    let tag = &counts.tag;
    if let Some(declared) = counts.declared_tests
        && declared != counts.actual_cases
    {
        return Err(format!(
            "{tag} declared tests={declared}, found {}",
            counts.actual_cases
        ));
    }
    for (attr, value) in [
        ("failures", counts.declared_failures),
        ("errors", counts.declared_errors),
        ("skipped", counts.declared_skipped),
        ("disabled", counts.declared_disabled),
    ] {
        if let Some(n) = value
            && n > counts.actual_cases
        {
            return Err(format!(
                "{tag} declared {attr}={n} exceeding observed cases ({})",
                counts.actual_cases
            ));
        }
    }
    verify_declared_pair(
        tag,
        "failures/errors",
        counts.declared_failures,
        counts.declared_errors,
        counts.actual_failures,
    )?;
    verify_declared_pair(
        tag,
        "skipped/disabled",
        counts.declared_skipped,
        counts.declared_disabled,
        counts.actual_not_run,
    )?;
    Ok(())
}

fn verify_declared_pair(
    tag: &str,
    label: &str,
    first: Option<usize>,
    second: Option<usize>,
    actual: usize,
) -> Result<(), String> {
    if first.is_none() && second.is_none() {
        return Ok(());
    }
    let sum = first
        .unwrap_or(0)
        .checked_add(second.unwrap_or(0))
        .ok_or_else(|| format!("{tag} declared {label} count overflows"))?;
    if sum != actual {
        return Err(format!("{tag} declared {sum} {label}, found {actual}"));
    }
    Ok(())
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

pub(super) fn parse_junit_xml(text: &str) -> Result<JunitSummary, String> {
    let mut reader = Reader::from_str(text);
    let mut parser = JunitParser::default();
    loop {
        let position = reader.buffer_position();
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Eof => break,
            Event::Start(e) => parser.on_start(&e, false)?,
            Event::Empty(e) => parser.on_start(&e, true)?,
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                parser.on_end(&name)?;
            }
            Event::Text(t) => parser.on_text(&t.decode().map_err(|e| e.to_string())?),
            Event::CData(c) => parser.on_text(&c.decode().map_err(|e| e.to_string())?),
            Event::GeneralRef(r) => {
                let resolved = resolve_entity(&r)?;
                parser.on_text(&resolved);
            }
            _ => {}
        }
        verify_progress(position, reader.buffer_position())?;
    }
    parser.finish_document()
}

fn verify_progress(before: u64, after: u64) -> Result<(), String> {
    if after <= before {
        return Err("JUnit XML reader did not advance".into());
    }
    Ok(())
}

fn resolve_entity(r: &quick_xml::events::BytesRef<'_>) -> Result<String, String> {
    let name = r.decode().map_err(|e| e.to_string())?;
    match r.resolve_char_ref().map_err(|e| e.to_string())? {
        Some(ch) => Ok(ch.to_string()),
        None => Ok(quick_xml::escape::resolve_xml_entity(&name)
            .unwrap_or_default()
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
mod tests {
    use super::*;

    #[test]
    fn every_xml_event_must_consume_input() {
        assert!(verify_progress(5, 4).is_err());
        assert!(verify_progress(5, 5).is_err());
        assert!(verify_progress(5, 6).is_ok());
    }

    #[test]
    fn parser_rejects_a_closing_tag_for_the_wrong_element() {
        let mut parser = JunitParser::default();
        let suite = BytesStart::new("testsuite");
        assert!(parser.on_start(&suite, false).is_ok());

        let result = parser.on_end("testsuites");

        assert!(result.is_err_and(|message| message.contains("mismatched closing tag")));
    }
}
