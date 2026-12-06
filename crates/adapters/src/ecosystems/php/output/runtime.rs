use hookah_domain::finding::{Finding, Severity};
use serde_json::Value;

use super::{Context, number};
use crate::ecosystems::output::cap;

pub(super) fn tests(context: &Context<'_>, text: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut failure: Option<Failure<'_>> = None;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(name) = heading(line) {
            let previous = failure.replace(Failure {
                name,
                message: None,
                location: None,
            });
            findings.extend(previous.and_then(|failure| failure.finding(context)));
        } else if let Some(current) = failure.as_mut() {
            if let Some((file, line)) = location(line) {
                if !is_vendor(file) {
                    current.location.get_or_insert((file, line));
                }
            } else if is_failure_detail(line) {
                current.message.get_or_insert(line);
            }
        }
    }
    findings.extend(failure.and_then(|failure| failure.finding(context)));
    findings
}

struct Failure<'a> {
    name: &'a str,
    message: Option<&'a str>,
    location: Option<(&'a str, u32)>,
}

impl Failure<'_> {
    fn finding(self, context: &Context<'_>) -> Option<Finding> {
        let (file, line) = self.location?;
        Some(context.finding(
            file,
            Some(line),
            None,
            self.message.unwrap_or(self.name),
            None,
            Severity::Error,
        ))
    }
}

fn heading(line: &str) -> Option<&str> {
    if let Some((index, test)) = line.split_once(") ")
        && index.parse::<u32>().is_ok()
    {
        return Some(test);
    }
    line.strip_prefix("FAILED")
        .filter(|tail| tail.starts_with(char::is_whitespace))
        .map(str::trim)
}

fn is_failure_detail(line: &str) -> bool {
    line != "--"
        && !line.starts_with(['#', '─', '▕', '➜'])
        && ![
            "FAILURES!",
            "ERRORS!",
            "Tests:",
            "Assertions:",
            "Time:",
            "Duration:",
            "There was ",
            "There were ",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        && !line
            .split_once('▕')
            .is_some_and(|(prefix, _)| prefix.trim().parse::<u32>().is_ok())
}

fn location(line: &str) -> Option<(&str, u32)> {
    let text = line.strip_prefix("at ").unwrap_or(line);
    let (file, line) = text.rsplit_once(':')?;
    if !file.ends_with(".php") && !file.ends_with(".phtml") {
        return None;
    }
    Some((file, line.parse().ok()?))
}

fn is_vendor(path: &str) -> bool {
    path.split(['/', '\\']).any(|part| part == "vendor")
}

pub(super) fn infection(context: &Context<'_>, report: &Value) -> Option<Vec<Finding>> {
    Some(
        report["escaped"]
            .as_array()?
            .iter()
            .filter_map(|entry| {
                let mutant = &entry["mutator"];
                let file = mutant["originalFilePath"].as_str()?;
                let name = mutant["mutatorName"].as_str()?;
                let line = number(&mutant["originalStartLine"]);
                let change = entry["diff"].as_str().and_then(changed_lines).or_else(|| {
                    mutant["originalSourceCode"]
                        .as_str()
                        .zip(mutant["mutatedSourceCode"].as_str())
                        .filter(|(before, after)| !before.contains('\n') && !after.contains('\n'))
                });
                let message = change.map_or_else(
                    || format!("Escaped mutant ({name}): covering tests still passed"),
                    |(before, after)| {
                        format!(
                            "Escaped mutant ({name}): {} → {}",
                            cap(before, 72),
                            cap(after, 72)
                        )
                    },
                );
                Some(context.finding(file, line, None, &message, Some(name), Severity::Error))
            })
            .collect(),
    )
}

fn changed_lines(diff: &str) -> Option<(&str, &str)> {
    let mut lines = diff.lines().skip_while(|line| !line.starts_with("@@"));
    let before = lines.find_map(|line| line.strip_prefix('-'))?.trim();
    let after = lines.find_map(|line| line.strip_prefix('+'))?.trim();
    Some((before, after))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use hookah_domain::toolchain::CheckKind;

    use super::*;

    #[test]
    fn location_accepts_phtml_and_rejects_non_php_lines() {
        assert_eq!(
            location("at views/page.phtml:12"),
            Some(("views/page.phtml", 12))
        );
        assert_eq!(location("Time: 00:01"), None);
    }

    #[test]
    fn tests_skip_vendor_frames_for_failure_locations() {
        let context = Context {
            root: Path::new("/repo"),
            kind: CheckKind::Test,
        };
        let text = "\
1) OrderTest::testTotal
Failed asserting that 1 matches 2.
vendor/phpunit/phpunit/src/Framework/Assert.php:10
tests/OrderTest.php:42
";
        let findings = tests(&context, text);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].location.path, Path::new("tests/OrderTest.php"));
        assert_eq!(findings[0].location.line, Some(42));
        assert!(is_vendor(r"pkg\vendor\Assert.php"));
        assert!(!is_vendor("src/Vendor.php"));
    }

    #[test]
    fn infection_uses_diff_lines_and_falls_back_for_multiline_sources() {
        let context = Context {
            root: Path::new("/repo"),
            kind: CheckKind::Mutation,
        };
        let report = serde_json::json!({
            "escaped": [
                {
                    "diff": "--- Original\n+++ New\n@@ @@\n- return $a + $b;\n+ return $a - $b;\n",
                    "mutator": {
                        "mutatorName": "Plus",
                        "originalFilePath": "src/Order.php",
                        "originalStartLine": 4
                    }
                },
                {
                    "mutator": {
                        "mutatorName": "MultilineBefore",
                        "originalFilePath": "src/Order.php",
                        "originalStartLine": 8,
                        "originalSourceCode": "$a\n+ $b",
                        "mutatedSourceCode": "$a - $b"
                    }
                },
                {
                    "mutator": {
                        "mutatorName": "MultilineAfter",
                        "originalFilePath": "src/Order.php",
                        "originalStartLine": 12,
                        "originalSourceCode": "$a + $b",
                        "mutatedSourceCode": "$a\n- $b"
                    }
                }
            ]
        });
        let findings = infection(&context, &report).unwrap();
        assert_eq!(findings.len(), 3);
        assert_eq!(
            findings[0].message,
            "Escaped mutant (Plus): return $a + $b; → return $a - $b;"
        );
        assert_eq!(
            findings[1].message,
            "Escaped mutant (MultilineBefore): covering tests still passed"
        );
        assert_eq!(
            findings[2].message,
            "Escaped mutant (MultilineAfter): covering tests still passed"
        );
        assert_eq!(changed_lines("--- Original\n+++ New\n"), None);
    }
}
