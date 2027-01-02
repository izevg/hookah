mod runtime;

use std::path::Path;

use hookah_application::{error::PortError, ports::ProcessOutput};
use hookah_domain::{
    finding::{Finding, Location, Severity},
    toolchain::{CheckKind, Tool},
};
use serde_json::Value;

use crate::ecosystems::output::{cap, json_in, relative, strip_ansi};

pub(super) fn parse(
    root: &Path,
    tool: &Tool,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    let context = Context {
        root,
        kind: tool.kind,
    };
    if output.timed_out {
        return Err(PortError::new("PHP check timed out"));
    }
    if tool.kind == CheckKind::Format {
        if output.success() || (tool.name == "phpcbf" && output.exit_code == Some(1)) {
            return Ok(Vec::new());
        }
        return Err(failed(output));
    }
    if matches!(tool.name.as_str(), "pest" | "phpunit") {
        let text = strip_ansi(&format!("{}\n{}", output.stdout, output.stderr));
        let findings = runtime::tests(&context, &text);
        return nonempty_or_success(findings, output);
    }

    parse_diagnostics(&context, &tool.name, output)
}

fn parse_diagnostics(
    context: &Context<'_>,
    tool: &str,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    let parser = diagnostic_parser(tool)?;
    let reports = [&output.stdout, &output.stderr]
        .into_iter()
        .filter_map(|stream| json_in(&strip_ansi(stream)));
    for report in reports {
        let parsed = match parser {
            Some(parser) => {
                parser(context, &report).map(|findings| nonempty_or_success(findings, output))
            }
            None => psalm(context, &report, output),
        };
        if let Some(result) = parsed {
            return result;
        }
    }
    let silent = [&output.stdout, &output.stderr]
        .iter()
        .all(|text| text.trim().is_empty());
    if output.success() && silent {
        return Ok(Vec::new());
    }
    Err(failed(output))
}

type DiagnosticParser = fn(&Context<'_>, &Value) -> Option<Vec<Finding>>;

fn diagnostic_parser(tool: &str) -> Result<Option<DiagnosticParser>, PortError> {
    Ok(match tool {
        "mago" => Some(mago),
        "phpcs" | "deptrac" | "phpstan" => Some(files),
        "psalm" => None,
        "infection" => Some(runtime::infection),
        _ => return Err(PortError::new(format!("unknown PHP tool `{tool}`"))),
    })
}

fn nonempty_or_success(
    findings: Vec<Finding>,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    if !findings.is_empty() || output.success() {
        Ok(findings)
    } else {
        Err(failed(output))
    }
}

fn failed(output: &ProcessOutput) -> PortError {
    let detail = [&output.stderr, &output.stdout]
        .into_iter()
        .find_map(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("no output");
    let exit = output
        .exit_code
        .map_or_else(|| "none".into(), |code| code.to_string());
    PortError::new(format!(
        "check failed (exit {exit}): {}",
        cap(&strip_ansi(detail), 160)
    ))
}

struct Context<'a> {
    root: &'a Path,
    kind: CheckKind,
}

impl Context<'_> {
    fn finding(
        &self,
        file: &str,
        line: Option<u32>,
        column: Option<u32>,
        message: &str,
        rule: Option<&str>,
        severity: Severity,
    ) -> Finding {
        let path = relative(self.root, file);
        let location = Location {
            path,
            line,
            column: column.filter(|_| line.is_some()),
        };
        let finding = Finding::new(self.kind, severity, location, cap(message, 200));
        if let Some(rule) = rule {
            finding.with_rule(rule)
        } else {
            finding
        }
    }
}

fn severity(text: Option<&str>) -> Severity {
    match text {
        Some(value)
            if ["note", "info", "help", "warning"]
                .iter()
                .any(|level| value.eq_ignore_ascii_case(level)) =>
        {
            Severity::Warning
        }
        _ => Severity::Error,
    }
}

fn number(field: &Value) -> Option<u32> {
    field
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .filter(|&value| value > 0)
}

fn files(context: &Context<'_>, report: &Value) -> Option<Vec<Finding>> {
    let files = match &report["files"] {
        Value::Object(files) => Some(files),
        Value::Array(files) if files.is_empty() => None,
        _ => return None,
    };
    let mut findings = Vec::new();
    for (file, data) in files.into_iter().flatten() {
        for entry in data["messages"].as_array().into_iter().flatten() {
            let Some(message) = entry["message"].as_str() else {
                continue;
            };
            let level = entry["type"].as_str();
            // Deptrac can also list allowed and uncovered dependencies with extra CLI settings.
            if matches!(level, Some("allowed" | "skipped" | "uncovered")) {
                continue;
            }
            findings.push(
                context.finding(
                    file,
                    number(&entry["line"]),
                    number(&entry["column"]),
                    message,
                    entry["identifier"]
                        .as_str()
                        .or_else(|| entry["source"].as_str()),
                    severity(level),
                ),
            );
        }
    }
    for entry in report["errors"].as_array().into_iter().flatten() {
        if let Some(message) = entry.as_str() {
            findings.push(context.finding(".", None, None, message, None, Severity::Error));
        }
    }
    Some(findings)
}

fn psalm(
    context: &Context<'_>,
    report: &Value,
    output: &ProcessOutput,
) -> Option<Result<Vec<Finding>, PortError>> {
    let findings = report
        .as_array()?
        .iter()
        .filter_map(|entry| {
            Some(context.finding(
                entry["file_name"].as_str()?,
                number(&entry["line_from"]),
                number(&entry["column_from"]),
                entry["message"].as_str()?,
                entry["type"].as_str(),
                severity(entry["severity"].as_str()),
            ))
        })
        .collect();
    Some(nonempty_or_success(findings, output).map(|mut findings| {
        if context.kind == CheckKind::Unused {
            findings.retain(|finding| {
                finding.rule.as_deref().is_some_and(|rule| {
                    rule.starts_with("Unused")
                        || rule.starts_with("PossiblyUnused")
                        || rule == "UnnecessaryVarAnnotation"
                })
            });
        }
        findings
    }))
}

fn mago(context: &Context<'_>, report: &Value) -> Option<Vec<Finding>> {
    Some(
        report["issues"]
            .as_array()?
            .iter()
            .filter_map(|issue| {
                let annotations = issue["annotations"].as_array();
                let span = annotations
                    .and_then(|items| {
                        items
                            .iter()
                            .find(|entry| {
                                entry["kind"]
                                    .as_str()
                                    .is_some_and(|kind| kind.eq_ignore_ascii_case("primary"))
                            })
                            .or_else(|| items.first())
                    })
                    .map(|entry| &entry["span"]);
                let file = span
                    .and_then(|span| {
                        span["file_id"]["path"]
                            .as_str()
                            .or_else(|| span["file_id"]["name"].as_str())
                    })
                    .unwrap_or(".");
                Some(context.finding(
                    file,
                    span.and_then(|span| number(&span["start"]["line"])),
                    span.and_then(|span| number(&span["start"]["column"])),
                    issue["message"].as_str()?,
                    issue["code"].as_str(),
                    severity(issue["level"].as_str()),
                ))
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnoses_a_report_on_stderr_after_unrelated_stdout_json() {
        let context = Context {
            root: Path::new("."),
            kind: CheckKind::Typecheck,
        };
        let output = ProcessOutput {
            exit_code: Some(1),
            stdout: "{}\n".into(),
            stderr: r#"{"files":{"src/Cart.php":{"messages":[{"message":"Bad type","line":7,"identifier":"type.invalid"}]}},"errors":[]}"#.into(),
            ..ProcessOutput::default()
        };

        let findings =
            parse_diagnostics(&context, "phpstan", &output).map_err(|error| error.to_string());

        assert_eq!(
            findings,
            Ok(vec![
                Finding::new(
                    CheckKind::Typecheck,
                    Severity::Error,
                    Location::line(Path::new("src").join("Cart.php"), 7),
                    "Bad type",
                )
                .with_rule("type.invalid")
            ])
        );
    }

    #[test]
    fn successful_diagnostics_allow_silence_but_require_a_report_for_nonempty_output() {
        let context = Context {
            root: Path::new("."),
            kind: CheckKind::Lint,
        };
        let stdout = ["   ", "plain stdout", "   "];
        let stderr = ["   ", "", "plain stderr"];

        let results = std::array::from_fn::<_, 3, _>(|index| {
            let output = ProcessOutput {
                exit_code: Some(0),
                stdout: stdout[index].into(),
                stderr: stderr[index].into(),
                ..ProcessOutput::default()
            };
            parse_diagnostics(&context, "mago", &output).map_err(|error| error.to_string())
        });

        assert_eq!(
            results,
            [
                Ok(vec![]),
                Err("check failed (exit 0): plain stdout".to_string()),
                Err("check failed (exit 0): plain stderr".to_string()),
            ]
        );
    }

    #[test]
    fn failed_picks_first_non_empty_detail_line() {
        let output = ProcessOutput {
            exit_code: Some(2),
            stderr: "\n   \nFatal error: boom\nsecond line".into(),
            stdout: "ignored".into(),
            timed_out: false,
            output_incomplete: false,
        };
        assert_eq!(
            failed(&output).to_string(),
            "check failed (exit 2): Fatal error: boom"
        );
    }

    #[test]
    fn severity_distinguishes_warnings_from_errors() {
        for level in ["note", "info", "help", "warning", "WARNING"] {
            assert_eq!(severity(Some(level)), Severity::Warning, "{level}");
        }
        assert_eq!(severity(Some("error")), Severity::Error);
        assert_eq!(severity(None), Severity::Error);
    }

    #[test]
    fn number_ignores_zero_and_accepts_positive_values() {
        assert_eq!(number(&serde_json::json!(0)), None);
        assert_eq!(number(&serde_json::json!(1)), Some(1));
        assert_eq!(number(&serde_json::json!("4")), None);
    }
}
