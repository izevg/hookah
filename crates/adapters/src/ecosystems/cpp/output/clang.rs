//! Diagnostic parsers for `clang-format`, `clang-tidy`, and `clang -fsyntax-only`.

use std::path::Path;

use hookah_application::error::PortError;
use hookah_application::ports::{ParseOutcome, ProcessOutput};
use hookah_domain::finding::{Finding, Location, Severity};
use hookah_domain::project::Project;
use hookah_domain::toolchain::{CheckKind, Tool};

use crate::ecosystems::cpp::compilation::database::canonical_key;
use crate::ecosystems::cpp::specialize::{
    TargetAliasCache, TargetRunContext, TidyHeaderFilterMode, tu_path_from_tool,
};
use crate::ecosystems::output::{cap, strip_ansi};

use super::clang_path::{
    CandidateRank, absolute_diag_path, candidate_path_rank, is_suspicious_excerpt_prefix,
    prefers_candidate, raw_path_exists_on_disk, resolve_diag_path,
};
use super::compact_tool_error;

const SEVERITY_MARKERS: &[(&str, DiagSeverity)] = &[
    (": fatal error: ", DiagSeverity::Error),
    (": error: ", DiagSeverity::Error),
    (": warning: ", DiagSeverity::Warning),
    (": note: ", DiagSeverity::Note),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiagSeverity {
    Error,
    Warning,
    Note,
}

/// Parses `clang-format` output. Exit 0 with complete capture succeeds with no findings;
/// incomplete capture or non-zero exit emits parsed diagnostics or a compact port error.
pub(crate) fn parse_clang_format(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
) -> Result<Vec<Finding>, PortError> {
    if output.output_incomplete {
        return Err(PortError::new(
            "clang-format output was incomplete (pipe capture timed out or failed)",
        ));
    }
    if output.exit_code == Some(0) {
        return Ok(Vec::new());
    }
    let findings = extract_diagnostics(
        project,
        &tool.command.cwd,
        CheckKind::Format,
        output,
        &TargetRunContext::default(),
    );
    if !findings.is_empty() {
        return Ok(findings);
    }
    Err(PortError::new(compact_tool_error("clang-format", output)))
}

/// Parses `clang-tidy` and `clang -fsyntax-only` diagnostics from `stderr` and `stdout`.
///
/// For `clang-tidy`, explicit anchored skipped-command or compilation-database error messages are
/// treated as incomplete coverage and return an error even on exit 0.
pub(crate) fn parse_clang_diagnostics(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
    aliases: Option<&TargetAliasCache>,
) -> Result<Vec<Finding>, PortError> {
    let outcome = parse_clang_diagnostics_with_coverage(project, tool, output, aliases)?;
    if let Some(reason) = outcome.incomplete {
        return Err(PortError::new(reason));
    }
    Ok(outcome.findings)
}

/// Parses `clang-tidy` and `clang -fsyntax-only` diagnostics while preserving verified findings
/// alongside any incomplete-capture failure, anchored `clang-tidy` skipped-command or
/// compilation-database error status line, unexplained non-zero exit, or uncertified header
/// discovery probe.
pub(crate) fn parse_clang_diagnostics_with_coverage(
    project: &Project,
    tool: &Tool,
    output: &ProcessOutput,
    aliases: Option<&TargetAliasCache>,
) -> Result<ParseOutcome, PortError> {
    let run_ctx = build_run_context(project, tool, aliases);
    let extracted =
        extract_diagnostics_with_stats(project, &tool.command.cwd, tool.kind, output, &run_ctx);
    let mut incomplete_reasons: Vec<String> = Vec::new();
    if output.output_incomplete {
        incomplete_reasons.push(format!(
            "{} output was incomplete (pipe capture timed out or failed)",
            tool.name
        ));
    }
    if tool.name == "clang-tidy"
        && let Some(skip_msg) = tidy_skipped_command_line(output)
    {
        incomplete_reasons.push(format!("clang-tidy: {skip_msg}"));
    }
    if output.exit_code != Some(0) {
        let has_retained_error = extracted
            .findings
            .iter()
            .any(|f| f.severity == Severity::Error);
        let exit_explained = has_retained_error || extracted.excluded_promoted_errors > 0;
        if !exit_explained {
            incomplete_reasons.push(compact_tool_error(&tool.name, output));
        }
    }
    if !run_ctx.uncertified_targets.is_empty() {
        incomplete_reasons.push(format!(
            "header discovery probe exited non-zero for {}; coverage cannot be certified",
            run_ctx.uncertified_targets.join(", ")
        ));
    }
    if incomplete_reasons.is_empty() {
        return Ok(ParseOutcome {
            findings: extracted.findings,
            incomplete: None,
        });
    }
    let reason = incomplete_reasons.join("; ");
    if extracted.findings.is_empty() && run_ctx.uncertified_targets.is_empty() {
        return Err(PortError::new(reason));
    }
    Ok(ParseOutcome {
        findings: extracted.findings,
        incomplete: Some(reason),
    })
}

fn build_run_context(
    project: &Project,
    tool: &Tool,
    aliases: Option<&TargetAliasCache>,
) -> TargetRunContext {
    let mut ctx = aliases
        .map(|cache| cache.lookup_for_tool(tool))
        .unwrap_or_default();
    if let Some(tu_path) = tu_path_from_tool(tool)
        && dunce::canonicalize(&tu_path).is_ok()
    {
        let key = canonical_key(&tu_path);
        if !ctx.aliases.iter().any(|(existing, _)| existing == &key) {
            let rel = resolve_diag_path(
                &project.root,
                &tool.command.cwd,
                &tu_path.to_string_lossy(),
                &[],
            );
            ctx.aliases.push((key, rel));
        }
    }
    ctx
}

fn tidy_skipped_command_line(output: &ProcessOutput) -> Option<String> {
    let stderr = strip_ansi(&output.stderr).replace('\r', "");
    let stdout = strip_ansi(&output.stdout).replace('\r', "");
    for line in stderr.lines().chain(stdout.lines()) {
        // The status prefixes below already exclude indented lines and source gutters.
        if split_severity(line).is_some() {
            continue;
        }
        if (line.starts_with("Skipping ") && line.contains("Compile command not found"))
            || line.starts_with("Error while trying to load a compilation database:")
            || line == "Error while trying to load a compilation database"
        {
            return Some(cap(line.trim_end(), 200));
        }
    }
    None
}

struct ExtractedDiagnostics {
    findings: Vec<Finding>,
    excluded_promoted_errors: usize,
}

enum ParsedDiagnostic {
    Finding(Finding),
    ExcludedPromotedWarning,
    Ignored,
}

fn extract_diagnostics(
    project: &Project,
    cwd: &Path,
    kind: CheckKind,
    output: &ProcessOutput,
    run_ctx: &TargetRunContext,
) -> Vec<Finding> {
    extract_diagnostics_with_stats(project, cwd, kind, output, run_ctx).findings
}

fn extract_diagnostics_with_stats(
    project: &Project,
    cwd: &Path,
    kind: CheckKind,
    output: &ProcessOutput,
    run_ctx: &TargetRunContext,
) -> ExtractedDiagnostics {
    let stderr = strip_ansi(&output.stderr).replace('\r', "");
    let stdout = strip_ansi(&output.stdout).replace('\r', "");
    let mut findings = Vec::new();
    let mut excluded_promoted_errors = 0usize;
    for line in stderr.lines().chain(stdout.lines()) {
        match parse_diagnostic_line(line, &project.root, cwd, kind, run_ctx) {
            ParsedDiagnostic::Finding(finding) => {
                if !findings.contains(&finding) {
                    findings.push(finding);
                }
            }
            ParsedDiagnostic::ExcludedPromotedWarning => {
                excluded_promoted_errors += 1;
            }
            ParsedDiagnostic::Ignored => {}
        }
    }
    ExtractedDiagnostics {
        findings,
        excluded_promoted_errors,
    }
}

fn is_promoted_tidy_warning(severity: Severity, rule: Option<&str>) -> bool {
    severity == Severity::Error
        && rule.is_some_and(|r| r == "-warnings-as-errors" || r.ends_with(",-warnings-as-errors"))
}

struct DiagLineCtx<'a> {
    project_root: &'a Path,
    cwd: &'a Path,
    kind: CheckKind,
    run_ctx: &'a TargetRunContext,
}

struct ParsedCandidate<'a> {
    raw_path: &'a str,
    line_num: u32,
    col_num: Option<u32>,
    diag_sev: DiagSeverity,
    rest: &'a str,
    rank: CandidateRank,
    literal_on_disk: bool,
}

fn parse_diagnostic_line(
    line: &str,
    project_root: &Path,
    cwd: &Path,
    kind: CheckKind,
    run_ctx: &TargetRunContext,
) -> ParsedDiagnostic {
    if line.is_empty() {
        return ParsedDiagnostic::Ignored;
    }
    let ctx = DiagLineCtx {
        project_root,
        cwd,
        kind,
        run_ctx,
    };
    let mut candidates = Vec::new();
    for (prefix, diag_sev, rest) in severity_candidates(line) {
        let Some((raw_path, line_num, col_num)) = split_location(prefix) else {
            continue;
        };
        let rank = candidate_path_rank(project_root, cwd, raw_path, &run_ctx.aliases);
        if is_suspicious_excerpt_prefix(raw_path) && rank == CandidateRank::Unverified {
            continue;
        }
        let literal_on_disk = raw_path_exists_on_disk(project_root, cwd, raw_path);
        candidates.push(ParsedCandidate {
            raw_path,
            line_num,
            col_num,
            diag_sev,
            rest,
            rank,
            literal_on_disk,
        });
    }
    let mut chosen: Option<&ParsedCandidate<'_>> = None;
    for cand in &candidates {
        if chosen.is_none_or(|best| {
            prefers_candidate(
                (cand.rank, cand.literal_on_disk, cand.raw_path.len()),
                (best.rank, best.literal_on_disk, best.raw_path.len()),
            )
        }) {
            chosen = Some(cand);
        }
    }
    let Some(cand) = chosen else {
        return ParsedDiagnostic::Ignored;
    };
    build_parsed_diagnostic(
        &ctx,
        (cand.raw_path, cand.line_num, cand.col_num),
        cand.diag_sev,
        cand.rest,
    )
}

fn build_parsed_diagnostic(
    ctx: &DiagLineCtx<'_>,
    loc: (&str, u32, Option<u32>),
    diag_sev: DiagSeverity,
    rest: &str,
) -> ParsedDiagnostic {
    let severity = match diag_sev {
        DiagSeverity::Error => Severity::Error,
        DiagSeverity::Warning => Severity::Warning,
        DiagSeverity::Note => return ParsedDiagnostic::Ignored,
    };
    let (raw_path, line_num, col_num) = loc;
    let (message, rule) = split_rule(rest);
    if message.is_empty() {
        return ParsedDiagnostic::Ignored;
    }
    if let Some(filtered) = filter_by_header_mode(
        ctx.project_root,
        ctx.cwd,
        raw_path,
        severity,
        rule.as_deref(),
        ctx.run_ctx,
    ) {
        return filtered;
    }
    let rel_path = resolve_diag_path(ctx.project_root, ctx.cwd, raw_path, &ctx.run_ctx.aliases);
    let location = match col_num {
        Some(col) => Location::at(rel_path, line_num, col),
        None => Location::line(rel_path, line_num),
    };
    let mut finding = Finding::new(ctx.kind, severity, location, cap(message, 200));
    if let Some(rule_id) = rule {
        finding = finding.with_rule(rule_id);
    }
    ParsedDiagnostic::Finding(finding)
}

fn filter_by_header_mode(
    project_root: &Path,
    cwd: &Path,
    raw_path: &str,
    severity: Severity,
    rule: Option<&str>,
    run_ctx: &TargetRunContext,
) -> Option<ParsedDiagnostic> {
    if run_ctx.filter_mode != TidyHeaderFilterMode::OnlyCoveredAndTu {
        return None;
    }
    let abs_diag = absolute_diag_path(project_root, cwd, raw_path);
    let diag_key = canonical_key(&abs_diag);
    if run_ctx
        .aliases
        .iter()
        .any(|(alias_key, _)| *alias_key == diag_key)
    {
        return None;
    }
    if is_promoted_tidy_warning(severity, rule) {
        return Some(ParsedDiagnostic::ExcludedPromotedWarning);
    }
    // Under OnlyCoveredAndTu (empty project HeaderFilterRegex with merged selected-header
    // --header-filter), drop advisory warnings outside the TU and covered headers, track excluded
    // -warnings-as-errors promotions so non-zero exit codes remain explained, and always preserve
    // genuine compiler errors (e.g. [clang-diagnostic-error], fatal errors, or -Werror).
    (severity == Severity::Warning).then_some(ParsedDiagnostic::Ignored)
}

fn severity_candidates(line: &str) -> Vec<(&str, DiagSeverity, &str)> {
    let mut matches: Vec<(usize, DiagSeverity, usize)> = Vec::new();
    for &(marker, severity) in SEVERITY_MARKERS {
        for (pos, _) in line.match_indices(marker) {
            matches.push((pos, severity, marker.len()));
        }
    }
    matches.sort_by_key(|&(pos, _, _)| pos);
    matches
        .into_iter()
        .map(|(pos, sev, len)| (&line[..pos], sev, &line[pos + len..]))
        .collect()
}

fn split_severity(line: &str) -> Option<(&str, DiagSeverity, &str)> {
    severity_candidates(line)
        .into_iter()
        .find(|&(prefix, _, _)| split_location(prefix).is_some())
}

fn split_location(prefix: &str) -> Option<(&str, u32, Option<u32>)> {
    let (before_last, last_str) = prefix.rsplit_once(':')?;
    let last_num = parse_positive_u32(last_str)?;
    if let Some((path, line_str)) = before_last.rsplit_once(':')
        && let Some(line_num) = parse_positive_u32(line_str)
        && is_plausible_path(path)
    {
        return Some((path, line_num, Some(last_num)));
    }
    if !is_plausible_path(before_last) {
        return None;
    }
    Some((before_last, last_num, None))
}

fn is_plausible_path(path: &str) -> bool {
    !path.trim().is_empty() && !path.contains(['"', '\n', '\r'])
}

fn parse_positive_u32(raw: &str) -> Option<u32> {
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u32>().ok().filter(|&n| n > 0)
}

fn split_rule(rest: &str) -> (&str, Option<String>) {
    let trimmed = rest.trim();
    let Some(without_close) = trimmed.strip_suffix(']') else {
        return (trimmed, None);
    };
    let Some((message, rule)) = without_close.rsplit_once(" [") else {
        return (trimmed, None);
    };
    if rule.is_empty() || rule.chars().any(char::is_whitespace) {
        return (trimmed, None);
    }
    (message.trim_end(), Some(rule.to_owned()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use hookah_domain::project::Ecosystem;
    use hookah_domain::toolchain::{Arg, CommandSpec};

    use crate::ecosystems::cpp::output::clang_path::{
        is_windows_drive_path, relative_windows_paths,
    };
    use crate::ecosystems::testing::{abs, rooted};

    use super::*;

    fn cpp_project(root: PathBuf) -> Project {
        Project {
            root,
            ecosystem: Ecosystem::Cpp,
            manifests: vec![],
        }
    }

    fn tool(name: &str, kind: CheckKind, cwd: PathBuf) -> Tool {
        Tool {
            name: name.into(),
            kind,
            command: CommandSpec::new(name, vec![], cwd, Duration::from_secs(30)),
        }
    }

    #[test]
    fn run_context_adds_only_the_missing_translation_unit_alias() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let project = cpp_project(root.clone());
        let mut tidy = tool("clang-tidy", CheckKind::Lint, root.clone());
        tidy.command.args.push(Arg::Literal(
            root.join("src/lib.rs").to_string_lossy().into_owned(),
        ));
        let cache = TargetAliasCache::default();
        let tu = root.join("src/lib.rs");
        let key = canonical_key(&tu);

        let context = build_run_context(&project, &tidy, Some(&cache));
        cache.record(
            &root,
            &tu,
            &["Cargo.toml".into()],
            TidyHeaderFilterMode::default(),
            vec![],
        );
        let cached = build_run_context(&project, &tidy, Some(&cache));

        assert_eq!(
            context.aliases,
            [(key.clone(), PathBuf::from("src/lib.rs"))]
        );
        assert_eq!(
            cached.aliases,
            [
                (
                    canonical_key(&root.join("Cargo.toml")),
                    PathBuf::from("Cargo.toml")
                ),
                (key, PathBuf::from("src/lib.rs")),
            ]
        );
    }

    #[test]
    fn clang_tidy_recognizes_anchored_database_errors_and_ignores_diagnostics() {
        let stdout = concat!(
            " Skipping indented. Compile command not found\n",
            "Skipping example.cpp:10:2: warning: Compile command not found\n",
            "Error while trying to load a compilation database: build missing\n",
        );

        let status = tidy_skipped_command_line(&ProcessOutput {
            stdout: stdout.into(),
            ..ProcessOutput::default()
        });

        assert_eq!(
            status.as_deref(),
            Some("Error while trying to load a compilation database: build missing")
        );
    }

    #[test]
    fn coverage_dispatch_keeps_clang_findings_when_capture_is_incomplete() {
        let root = abs("/ws/proj");
        let project = cpp_project(root.clone());
        let clang = tool("clang", CheckKind::Typecheck, root);
        let output = ProcessOutput {
            exit_code: Some(0),
            stdout: "src/foo.cpp:4: warning: unused variable".into(),
            output_incomplete: true,
            ..ProcessOutput::default()
        };

        let outcome = super::super::parse_with_coverage_and_host(
            &project,
            &clang,
            &output,
            &crate::config::env::Host::from_process(),
            None,
            None,
        )
        .unwrap();

        assert_eq!(
            outcome.findings,
            [Finding::new(
                CheckKind::Typecheck,
                Severity::Warning,
                Location::line("src/foo.cpp", 4),
                "unused variable",
            )]
        );
        assert_eq!(
            outcome.incomplete.as_deref(),
            Some("clang output was incomplete (pipe capture timed out or failed)")
        );
    }

    #[test]
    fn parses_clang_tidy_warning_with_rule_and_ignores_notes_and_carets() {
        let proj = cpp_project(abs("/ws/proj"));
        let tidy = tool("clang-tidy", CheckKind::Lint, abs("/ws/proj"));
        let out = ProcessOutput {
            exit_code: Some(0),
            stdout: rooted(
                "\u{1b}[1m/ws/proj/src/foo.cpp:12:5: warning: use nullptr [modernize-use-nullptr]\u{1b}[0m\r\n  int* p = 0;\r\n           ^\r\n/ws/proj/src/foo.cpp:12:5: note: FIX-IT applied suggested code changes\r\n",
            ),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = parse_clang_diagnostics(&proj, &tidy, &out, None).unwrap();

        assert_eq!(
            findings,
            vec![
                Finding::new(
                    CheckKind::Lint,
                    Severity::Warning,
                    Location::at("src/foo.cpp", 12, 5),
                    "use nullptr",
                )
                .with_rule("modernize-use-nullptr")
            ]
        );
    }

    #[test]
    fn parses_windows_drive_paths_with_and_without_column() {
        let proj = cpp_project(PathBuf::from(r"C:\proj"));
        let clang = tool("clang", CheckKind::Typecheck, PathBuf::from(r"C:\proj"));
        let out = ProcessOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: concat!(
                "C:\\proj\\src\\foo.cpp:12:5: error: expected ';' [clang-diagnostic-error]\r\n",
                "C:/proj/include/bar.hpp:4: fatal error: 'missing.h' file not found\r\n",
            )
            .into(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = parse_clang_diagnostics(&proj, &clang, &out, None).unwrap();

        assert_eq!(
            findings,
            vec![
                Finding::new(
                    CheckKind::Typecheck,
                    Severity::Error,
                    Location::at("src/foo.cpp", 12, 5),
                    "expected ';'",
                )
                .with_rule("clang-diagnostic-error"),
                Finding::new(
                    CheckKind::Typecheck,
                    Severity::Error,
                    Location::line("include/bar.hpp", 4),
                    "'missing.h' file not found",
                ),
            ]
        );
    }

    #[test]
    fn resolves_relative_diagnostic_path_against_build_cwd() {
        let proj = cpp_project(abs("/ws/proj"));
        let clang = tool("clang", CheckKind::Typecheck, abs("/ws/proj/build"));
        let out = ProcessOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "../src/foo.cpp:8:3: error: undeclared identifier 'x'\n".into(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = parse_clang_diagnostics(&proj, &clang, &out, None).unwrap();

        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].location, Location::at("src/foo.cpp", 8, 3));
    }

    #[test]
    fn returns_port_error_on_nonzero_exit_without_parsed_findings() {
        let proj = cpp_project(abs("/ws/proj"));
        let clang = tool("clang", CheckKind::Typecheck, abs("/ws/proj"));
        let out = ProcessOutput {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "clang: error: unknown argument: '-bad'\n".into(),
            timed_out: false,
            output_incomplete: false,
        };

        let err = parse_clang_diagnostics(&proj, &clang, &out, None).unwrap_err();

        assert!(err.message().contains("unknown argument"));
    }

    #[test]
    fn clang_format_succeeds_silently_on_zero_and_errors_on_nonzero_without_diags() {
        let proj = cpp_project(abs("/ws/proj"));
        let fmt = tool("clang-format", CheckKind::Format, abs("/ws/proj"));
        let ok = ProcessOutput {
            exit_code: Some(0),
            ..ProcessOutput::default()
        };
        let bad = ProcessOutput {
            exit_code: Some(1),
            stderr: "YAML:1:1: error: invalid configuration\n".into(),
            ..ProcessOutput::default()
        };
        let crash = ProcessOutput {
            exit_code: Some(2),
            stderr: "Configuration file(s) do(es) not support C++\n".into(),
            ..ProcessOutput::default()
        };

        let ok_findings = parse_clang_format(&proj, &fmt, &ok).unwrap();
        let bad_findings = parse_clang_format(&proj, &fmt, &bad).unwrap();
        let crash_err = parse_clang_format(&proj, &fmt, &crash).unwrap_err();

        assert!(ok_findings.is_empty());
        assert_eq!(bad_findings.len(), 1);
        assert!(crash_err.message().contains("Configuration file"));
    }

    #[test]
    fn split_severity_picks_earliest_marker_and_rejects_zero_or_empty_locations_and_messages() {
        let proj = cpp_project(abs("/ws/proj"));
        let tidy = tool("clang-tidy", CheckKind::Lint, abs("/ws/proj"));
        let out = ProcessOutput {
            exit_code: Some(0),
            stderr: concat!(
                "src/a.cpp:5:2: warning: see other.cpp:9: error: detail [rule-1]\n",
                "src/a.cpp:0: error: zero line\n",
                "src/a.cpp:+5: error: plus sign\n",
                ":5: error: empty path\n",
                "src/a.cpp:5: error:    \n",
                "src/a.cpp:6: warning: has [not a rule]\n",
                "src/a.cpp:7: warning: has []\n",
                "src/a.cpp:8: warning: has bracket]\n",
            )
            .into(),
            stdout: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = parse_clang_diagnostics(&proj, &tidy, &out, None).unwrap();

        assert_eq!(findings.len(), 4);
        assert_eq!(findings[0].severity, Severity::Warning);
        assert_eq!(findings[0].location, Location::at("src/a.cpp", 5, 2));
        assert_eq!(findings[0].rule.as_deref(), Some("rule-1"));
        assert_eq!(findings[1].rule, None);
        assert_eq!(findings[1].message, "has [not a rule]");
        assert_eq!(findings[2].rule, None);
        assert_eq!(findings[3].rule, None);
    }

    #[test]
    fn windows_drive_path_outside_project_root_and_short_non_drive_path_stay_normalized() {
        let outside = relative_windows_paths(r"C:\proj", r"D:\other\a.cpp");
        let sibling_prefix = relative_windows_paths(r"C:\proj", r"C:\proj2\a.cpp");
        let not_drive = (
            is_windows_drive_path("C:"),
            is_windows_drive_path("1:/a"),
            is_windows_drive_path("C:a"),
        );

        assert_eq!(outside, PathBuf::from("D:/other/a.cpp"));
        assert_eq!(sibling_prefix, PathBuf::from("C:/proj2/a.cpp"));
        assert_eq!(not_drive, (false, false, false));
    }

    #[test]
    fn ignores_numbered_source_gutters_and_excerpts_containing_diagnostic_like_strings() {
        let proj = cpp_project(abs("/ws/my proj"));
        let tidy = tool("clang-tidy", CheckKind::Lint, abs("/ws/my proj"));
        let out = ProcessOutput {
            exit_code: Some(0),
            stdout: rooted(concat!(
                "/ws/my proj/src/foo.cpp:1:14: warning: use nullptr [modernize-use-nullptr]\n",
                "    1 | const char *foo = \"foo.cpp:10:5: error: diagnostic text\";\n",
                "1 | const char *bar = \"bar.cpp:20:3: error: fabricated\";\n",
                "      |              ^\n",
                "  foo.cpp:30:1: error: indented excerpt\n",
            )),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = parse_clang_diagnostics(&proj, &tidy, &out, None).unwrap();

        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].location, Location::at("src/foo.cpp", 1, 14));
        assert_eq!(findings[0].rule.as_deref(), Some("modernize-use-nullptr"));
    }

    #[test]
    fn clang_tidy_skipping_compile_command_not_found_is_an_error_even_on_exit_zero() {
        let proj = cpp_project(abs("/ws/proj"));
        let tidy = tool("clang-tidy", CheckKind::Lint, abs("/ws/proj"));
        let out = ProcessOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: rooted("Skipping /ws/proj/a.cpp. Compile command not found.\n"),
            timed_out: false,
            output_incomplete: false,
        };

        let err = parse_clang_diagnostics(&proj, &tidy, &out, None).unwrap_err();

        assert!(err.message().contains("Compile command not found"));
    }

    #[test]
    fn ignores_compdb_error_phrase_in_source_gutter() {
        let proj = cpp_project(abs("/ws/proj"));
        let tidy = tool("clang-tidy", CheckKind::Lint, abs("/ws/proj"));
        let gutter_out = ProcessOutput {
            exit_code: Some(0),
            stdout: rooted(concat!(
                "/ws/proj/a.cpp:1:82: warning: use nullptr [modernize-use-nullptr]\n",
                "    1 | const char* text = \"Error while trying to load a compilation database\"; int *s = 0;\n",
                "      |                                                                                  ^\n",
            )),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let parsed =
            parse_clang_diagnostics_with_coverage(&proj, &tidy, &gutter_out, None).unwrap();

        assert_eq!(parsed.findings.len(), 1);
        assert_eq!(parsed.incomplete, None);
        assert_eq!(
            parsed.findings[0].rule.as_deref(),
            Some("modernize-use-nullptr")
        );
    }

    #[test]
    fn preserves_findings_while_marking_anchored_skip_incomplete() {
        let proj = cpp_project(abs("/ws/proj"));
        let tidy = tool("clang-tidy", CheckKind::Lint, abs("/ws/proj"));
        let mixed_out = ProcessOutput {
            exit_code: Some(0),
            stdout: rooted("/ws/proj/a.cpp:1:10: warning: use nullptr [modernize-use-nullptr]\n"),
            stderr: rooted("Skipping /ws/proj/b.cpp. Compile command not found.\n"),
            timed_out: false,
            output_incomplete: false,
        };

        let mixed = parse_clang_diagnostics_with_coverage(&proj, &tidy, &mixed_out, None).unwrap();

        assert_eq!(mixed.findings.len(), 1);
        assert!(
            mixed
                .incomplete
                .as_deref()
                .is_some_and(|msg| msg.contains("Compile command not found"))
        );
    }

    fn setup_only_covered_tidy_fixture() -> (Project, Tool, TargetAliasCache) {
        let proj = cpp_project(abs("/ws/proj"));
        let tu = abs("/ws/proj/a.cpp");
        let tidy = Tool {
            name: "clang-tidy".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(
                "clang-tidy",
                vec![Arg::Literal(tu.to_string_lossy().into_owned())],
                &proj.root,
                Duration::from_secs(30),
            ),
        };
        let aliases = TargetAliasCache::default();
        aliases.record(
            &proj.root,
            &tu,
            &["a.hpp".into()],
            TidyHeaderFilterMode::OnlyCoveredAndTu,
            Vec::new(),
        );
        (proj, tidy, aliases)
    }

    #[test]
    fn only_covered_keeps_genuine_compiler_errors_in_other_headers() {
        let (proj, tidy, aliases) = setup_only_covered_tidy_fixture();
        let compiler_err = ProcessOutput {
            exit_code: Some(1),
            stdout: rooted(concat!(
                "/ws/proj/a.hpp:1:19: warning: use nullptr [modernize-use-nullptr]\n",
                "/ws/proj/other.hpp:1:19: error: no member named 'value' in 'A' [clang-diagnostic-error]\n",
            )),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let res_err =
            parse_clang_diagnostics_with_coverage(&proj, &tidy, &compiler_err, Some(&aliases))
                .unwrap();

        assert_eq!(res_err.incomplete, None);
        assert!(res_err.findings.iter().any(|f| {
            f.location == Location::at("other.hpp", 1, 19)
                && f.severity == Severity::Error
                && f.rule.as_deref() == Some("clang-diagnostic-error")
        }));
    }

    #[test]
    fn only_covered_excludes_unrelated_promoted_warnings_and_explains_exit_one() {
        let (proj, tidy, aliases) = setup_only_covered_tidy_fixture();
        let promoted_only = ProcessOutput {
            exit_code: Some(1),
            stdout: rooted(
                "/ws/proj/other.hpp:1:19: error: use nullptr [modernize-use-nullptr,-warnings-as-errors]\n",
            ),
            stderr: "1 warning generated.\n1 warning treated as error\n".into(),
            timed_out: false,
            output_incomplete: false,
        };

        let res_promoted =
            parse_clang_diagnostics_with_coverage(&proj, &tidy, &promoted_only, Some(&aliases))
                .unwrap();

        assert!(res_promoted.findings.is_empty());
        assert_eq!(res_promoted.incomplete, None);
    }

    #[test]
    fn only_covered_flags_unexplained_nonzero_exit_as_incomplete() {
        let (proj, tidy, aliases) = setup_only_covered_tidy_fixture();
        let unexplained_nonzero = ProcessOutput {
            exit_code: Some(1),
            stdout: rooted("/ws/proj/a.hpp:1:19: warning: use nullptr [modernize-use-nullptr]\n"),
            stderr: "LLVM ERROR: fatal failure\n".into(),
            timed_out: false,
            output_incomplete: false,
        };

        let res_unexplained = parse_clang_diagnostics_with_coverage(
            &proj,
            &tidy,
            &unexplained_nonzero,
            Some(&aliases),
        )
        .unwrap();

        assert_eq!(res_unexplained.findings.len(), 1);
        assert!(res_unexplained.incomplete.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn parses_real_pipe_and_repeated_severity_marker_paths_while_rejecting_gutters() {
        let dir =
            std::env::temp_dir().join(format!("hookah-clang-parser-r11-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("|src")).unwrap();
        std::fs::create_dir_all(dir.join("123 |src")).unwrap();
        std::fs::create_dir_all(dir.join("test: warning: x")).unwrap();
        std::fs::write(dir.join("a.hpp"), "int *p = 0;\n").unwrap();
        let root = dunce::canonicalize(&dir).unwrap();
        let proj = cpp_project(root.clone());
        let tidy = tool("clang-tidy", CheckKind::Lint, root.clone());
        let out = ProcessOutput {
            exit_code: Some(0),
            stdout: concat!(
                "|src/../a.hpp:1:10: warning: use nullptr [modernize-use-nullptr]\n",
                "123 |src/../a.hpp:1:10: warning: use nullptr [modernize-use-nullptr]\n",
                "test: warning: x/../a.hpp:2:2: warning: new_warning [-W#warnings]\n",
                "  123 | fake.hpp:9:1: warning: gutter excerpt [fake]\n",
                "1 | unquoted.hpp:9:1: error: gutter excerpt\n",
            )
            .into(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = parse_clang_diagnostics(&proj, &tidy, &out, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].location, Location::at("a.hpp", 1, 10));
        assert_eq!(findings[0].rule.as_deref(), Some("modernize-use-nullptr"));
        assert_eq!(findings[1].location, Location::at("a.hpp", 2, 2));
        assert_eq!(findings[1].rule.as_deref(), Some("-W#warnings"));
    }

    #[cfg(unix)]
    #[test]
    fn prioritizes_verified_numeric_marker_dirs_over_unverified_prefixes_and_preserves_message_markers()
     {
        let dir =
            std::env::temp_dir().join(format!("hookah-clang-parser-r12-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("test:1: warning: x")).unwrap();
        std::fs::create_dir_all(dir.join("test:42:2: warning: x")).unwrap();
        std::fs::create_dir_all(dir.join("test:1: note: x")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("a.hpp"), "int *p = 0;\n#warning new_warning\n").unwrap();
        std::fs::write(dir.join("src/real.cpp"), "int ok = 1;\n").unwrap();
        let root = dunce::canonicalize(&dir).unwrap();
        let proj = cpp_project(root.clone());
        let tidy = tool("clang-tidy", CheckKind::Lint, root.clone());
        let out = ProcessOutput {
            exit_code: Some(0),
            stdout: concat!(
                "test:1: warning: x/../a.hpp:1:10: warning: use nullptr [modernize-use-nullptr]\n",
                "test:42:2: warning: x/../a.hpp:2:2: warning: new_warning [-W#warnings]\n",
                "test:1: note: x/../a.hpp:1:10: warning: use nullptr [modernize-use-nullptr]\n",
                "src/real.cpp:1:5: warning: see fake:9: warning: detail [rule-msg]\n",
            )
            .into(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = parse_clang_diagnostics(&proj, &tidy, &out, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(findings.len(), 3);
        assert_eq!(findings[0].location, Location::at("a.hpp", 1, 10));
        assert_eq!(findings[0].rule.as_deref(), Some("modernize-use-nullptr"));
        assert_eq!(findings[1].location, Location::at("a.hpp", 2, 2));
        assert_eq!(findings[1].rule.as_deref(), Some("-W#warnings"));
        assert_eq!(findings[2].location, Location::at("src/real.cpp", 1, 5));
        assert_eq!(findings[2].rule.as_deref(), Some("rule-msg"));
        assert!(findings[2].message.contains("fake:9: warning: detail"));
    }

    #[cfg(unix)]
    #[test]
    fn ranks_known_target_alias_above_incidental_existing_root_file() {
        let dir =
            std::env::temp_dir().join(format!("hookah-clang-parser-r13-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("test:1: warning: x")).unwrap();
        std::fs::create_dir_all(dir.join("test:42:2: warning: x")).unwrap();
        std::fs::create_dir_all(dir.join("test:1: note: x")).unwrap();
        std::fs::write(dir.join("test"), "unrelated regular file\n").unwrap();
        std::fs::write(dir.join("a.hpp"), "int *p = 0;\n#warning new_warning\n").unwrap();
        let tu = dir.join("test:1: warning: x/a.cpp");
        std::fs::write(&tu, "#include \"../a.hpp\"\n").unwrap();
        let root = dunce::canonicalize(&dir).unwrap();
        let canon_tu = dunce::canonicalize(&tu).unwrap();
        let proj = cpp_project(root.clone());
        let tidy = Tool {
            name: "clang-tidy".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(
                "clang-tidy",
                vec![Arg::Literal(canon_tu.to_string_lossy().into_owned())],
                &root,
                Duration::from_secs(30),
            ),
        };
        let aliases = TargetAliasCache::default();
        aliases.record(
            &root,
            &canon_tu,
            &["a.hpp".into()],
            TidyHeaderFilterMode::OnlyCoveredAndTu,
            Vec::new(),
        );
        let out = ProcessOutput {
            exit_code: Some(0),
            stdout: concat!(
                "test:1: warning: x/../a.hpp:1:10: warning: use nullptr [modernize-use-nullptr]\n",
                "test:42:2: warning: x/../a.hpp:2:2: warning: new_warning [-W#warnings]\n",
                "test:1: note: x/../a.hpp:1:10: warning: use nullptr [modernize-use-nullptr]\n",
                "a.hpp:1:5: warning: see test:1: warning: detail [rule-msg]\n",
            )
            .into(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = parse_clang_diagnostics(&proj, &tidy, &out, Some(&aliases)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(findings.len(), 3);
        assert_eq!(findings[0].location, Location::at("a.hpp", 1, 10));
        assert_eq!(findings[0].rule.as_deref(), Some("modernize-use-nullptr"));
        assert_eq!(findings[1].location, Location::at("a.hpp", 2, 2));
        assert_eq!(findings[1].rule.as_deref(), Some("-W#warnings"));
        assert_eq!(findings[2].location, Location::at("a.hpp", 1, 5));
        assert_eq!(findings[2].rule.as_deref(), Some("rule-msg"));
        assert!(findings[2].message.contains("test:1: warning: detail"));
    }

    #[cfg(unix)]
    #[test]
    fn prefers_longer_existing_known_target_path_over_equal_rank_header_prefix() {
        let dir =
            std::env::temp_dir().join(format!("hookah-clang-parser-r14-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a.hpp:1: note: x")).unwrap();
        std::fs::create_dir_all(dir.join("a.hpp:9:9: note: x")).unwrap();
        std::fs::create_dir_all(dir.join("a.hpp:42:2: warning: x")).unwrap();
        std::fs::write(dir.join("a.hpp"), "int *p = 0;\n#warning new_warning\n").unwrap();
        let tu = dir.join("a.hpp:1: note: x/a.cpp");
        std::fs::write(&tu, "#include \"../a.hpp\"\n").unwrap();
        let root = dunce::canonicalize(&dir).unwrap();
        let canon_tu = dunce::canonicalize(&tu).unwrap();
        let proj = cpp_project(root.clone());
        let tidy = Tool {
            name: "clang-tidy".into(),
            kind: CheckKind::Lint,
            command: CommandSpec::new(
                "clang-tidy",
                vec![Arg::Literal(canon_tu.to_string_lossy().into_owned())],
                &root,
                Duration::from_secs(30),
            ),
        };
        let aliases = TargetAliasCache::default();
        aliases.record(
            &root,
            &canon_tu,
            &["a.hpp".into()],
            TidyHeaderFilterMode::OnlyCoveredAndTu,
            Vec::new(),
        );
        let out = ProcessOutput {
            exit_code: Some(0),
            stdout: concat!(
                "a.hpp:1: note: x/../a.hpp:1:10: warning: use nullptr [modernize-use-nullptr]\n",
                "a.hpp:9:9: note: x/../a.hpp:2:2: warning: new_warning [-W#warnings]\n",
                "a.hpp:42:2: warning: x/../a.hpp:1:10: warning: use nullptr [modernize-use-nullptr]\n",
                "a.hpp:1:5: warning: see a.hpp:2: note: detail [rule-msg]\n",
            )
            .into(),
            stderr: String::new(),
            timed_out: false,
            output_incomplete: false,
        };

        let findings = parse_clang_diagnostics(&proj, &tidy, &out, Some(&aliases)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(findings.len(), 3);
        assert_eq!(findings[0].location, Location::at("a.hpp", 1, 10));
        assert_eq!(findings[0].rule.as_deref(), Some("modernize-use-nullptr"));
        assert_eq!(findings[1].location, Location::at("a.hpp", 2, 2));
        assert_eq!(findings[1].rule.as_deref(), Some("-W#warnings"));
        assert_eq!(findings[2].location, Location::at("a.hpp", 1, 5));
        assert_eq!(findings[2].rule.as_deref(), Some("rule-msg"));
        assert!(findings[2].message.contains("a.hpp:2: note: detail"));
    }
}
