//! Astral `ty` output (`ty check --output-format concise --no-progress --color never`).
//!
//! Each diagnostic line has the form:
//!
//! `path[:line[:col]]: (error|warning)[rule] message`
//!
//! Summary lines (`Found N diagnostics`, `All checks passed!`) and `info[...]` lines are ignored.
//! Exit 0 is clean (or warning-only when `--exit-zero-on-warning` is configured), exit 1 means
//! diagnostics were reported, and exit 2 means `ty` failed abnormally (bad config, I/O error,
//! invalid flags). A timeout, kill, exit 2, or exit 1 without any parsed finding is a
//! [`PortError`] so the hook fails open.

use hookah_application::error::PortError;
use hookah_application::ports::ProcessOutput;
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::toolchain::CheckKind;

use super::super::{Root, failure, parse_position};

/// Findings of one `ty check` run.
pub fn parse(root: &Root, out: &ProcessOutput) -> Result<Vec<Finding>, PortError> {
    if out.timed_out || !matches!(out.exit_code, Some(0 | 1)) {
        return Err(failure("ty", out));
    }
    let findings: Vec<Finding> = out
        .stdout
        .lines()
        .filter_map(|line| concise_line(root, line.trim()))
        .collect();
    match out.exit_code {
        Some(0) => Ok(findings),
        Some(1) if !findings.is_empty() => Ok(findings),
        _ => Err(failure("ty", out)),
    }
}

fn concise_line(root: &Root, line: &str) -> Option<Finding> {
    // A path can contain colons, including a Windows drive or a literal ": " on Unix.
    line.match_indices(": ").find_map(|(index, _)| {
        let (severity, rest) = parse_severity(&line[index + 2..])?;
        let (rule, message) = parse_rule_and_message(rest)?;
        let (path, line_no, column) = parse_position(&line[..index])?;
        if path.is_empty() {
            return None;
        }
        let line_no = line_no.filter(|&n| n > 0);
        let column = line_no.and(column.filter(|&c| c > 0));
        let location = location(root, path, line_no, column);
        Some(Finding::new(CheckKind::Typecheck, severity, location, message).with_rule(rule))
    })
}

fn parse_severity(rest: &str) -> Option<(Severity, &str)> {
    if let Some(after) = rest.strip_prefix("error[") {
        Some((Severity::Error, after))
    } else if let Some(after) = rest.strip_prefix("warning[") {
        Some((Severity::Warning, after))
    } else {
        None
    }
}

fn parse_rule_and_message(after_bracket: &str) -> Option<(&str, &str)> {
    let (rule, tail) = after_bracket.split_once(']')?;
    let rule = rule.trim();
    let message = tail.trim();
    (!rule.is_empty() && !message.is_empty()).then_some((rule, message))
}

fn location(root: &Root, path: &str, line: Option<u32>, column: Option<u32>) -> Location {
    let file = root.relative(path);
    match (line, column) {
        (Some(l), Some(c)) => Location::at(file, l, c),
        (Some(l), None) => Location::line(file, l),
        _ => Location::file(file),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::Path;

    use super::super::super::testing::out;
    use super::*;
    use crate::ecosystems::testing::abs;

    fn root() -> Root {
        Root::new(&abs("/w/proj"))
    }

    /// Captured from `ty 1.2.0` (`ty check --output-format concise --no-progress --color never`).
    const CONCISE: &str = "\
src/shop/cart.py:13:12: error[invalid-return-type] Return type does not match returned value: expected `int`, found `str`
src/shop/warn.py:4:12: warning[possibly-unresolved-reference] Name `x` used when possibly not defined
src/shop/info.py:2:1: info[revealed-type] Revealed type is `int`
Found 3 diagnostics
";

    #[test]
    fn parses_concise_errors_and_warnings_and_drops_info_and_summary() {
        let findings = parse(&root(), &out(1, CONCISE, "")).unwrap();
        assert_eq!(findings.len(), 2);

        assert_eq!(findings[0].kind, CheckKind::Typecheck);
        assert_eq!(findings[0].severity, Severity::Error);
        assert_eq!(
            findings[0].location,
            Location::at(Path::new("src/shop/cart.py"), 13, 12)
        );
        assert_eq!(findings[0].rule.as_deref(), Some("invalid-return-type"));
        assert_eq!(
            findings[0].message,
            "Return type does not match returned value: expected `int`, found `str`"
        );

        assert_eq!(findings[1].severity, Severity::Warning);
        assert_eq!(
            findings[1].location,
            Location::at(Path::new("src/shop/warn.py"), 4, 12)
        );
        assert_eq!(
            findings[1].rule.as_deref(),
            Some("possibly-unresolved-reference")
        );
    }

    #[test]
    fn clean_exit_returns_empty_or_warnings_under_exit_zero_on_warning() {
        assert!(
            parse(&root(), &out(0, "All checks passed!\n", ""))
                .unwrap()
                .is_empty()
        );

        let warn = "src/w.py:4:12: warning[possibly-unresolved-reference] Name `x` may be unbound\nFound 1 diagnostic\n";
        let findings = parse(&root(), &out(0, warn, "")).unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, Severity::Warning);
    }

    #[test]
    fn handles_windows_drives_unix_colons_absolute_paths_and_partial_positions() {
        let r = root();
        let abs_file = abs("/w/proj/src/my: mod.py");
        let stdout = format!(
            "{}:7:3: error[invalid-assignment] Object of type `str` is not assignable to `int`\n\
             C:\\proj\\a.py:9: error[invalid-syntax] unexpected EOF\n\
             b.py: error[io] unreadable file\n\
             c.py:0:5: error[invalid-assignment] zero line falls back to file\n\
             d.py:4:0: error[invalid-assignment] zero column falls back to line\n",
            abs_file.display()
        );
        let findings = parse(&r, &out(1, &stdout, "")).unwrap();
        assert_eq!(findings.len(), 5);
        assert_eq!(
            findings[0].location,
            Location::at(Path::new("src/my: mod.py"), 7, 3)
        );
        assert_eq!(
            findings[1].location,
            Location::line(Path::new(r"C:\proj\a.py"), 9)
        );
        assert_eq!(findings[2].location, Location::file(Path::new("b.py")));
        assert_eq!(findings[3].location, Location::file(Path::new("c.py")));
        assert_eq!(findings[4].location, Location::line(Path::new("d.py"), 4));
    }

    #[test]
    fn rejects_malformed_lines_exit_two_timeouts_kills_and_empty_failures() {
        let mut timed_out = out(0, CONCISE, "");
        timed_out.timed_out = true;
        assert!(parse(&root(), &timed_out).is_err());

        let mut killed = out(0, CONCISE, "");
        killed.exit_code = None;
        assert!(parse(&root(), &killed).is_err());

        // Exit 2 is always an abnormal ty failure (e.g. bad config or missing file), even when
        // another file produced a diagnostic.
        assert!(parse(&root(), &out(2, CONCISE, "ty failed\n")).is_err());
        assert!(parse(&root(), &out(1, "", "ty failed\n")).is_err());
        assert!(parse(&root(), &out(1, "error[io] missing.py: not found\n", "")).is_err());
        assert!(parse(&root(), &out(1, ": error[bad] empty path\n", "")).is_err());
        assert!(parse(&root(), &out(1, "a.py:1:1: error[] empty rule\n", "")).is_err());
        assert!(parse(&root(), &out(1, "a.py:1:1: error[rule]   \n", "")).is_err());
        assert!(parse(&root(), &out(1, "a.py:1:1: info[rule] dropped only\n", "")).is_err());
    }
}
