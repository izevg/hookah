use std::collections::BTreeMap;

use crate::ecosystems::cpp::tests::cmake::is_make_ascii_whitespace;

mod lexer;
use lexer::extract_top_level_preprocessor_lines;

struct DiDirective {
    is_include_next: bool,
    is_angled: bool,
    target_path: String,
    source_event_idx: Option<usize>,
}

pub(super) struct DiSourceEvent {
    pub(super) depth: usize,
    pub(super) entered_path: Option<String>,
}

pub(super) struct DiParseResult {
    pub(super) source_events: Vec<DiSourceEvent>,
    pub(super) cmd_entered: Vec<String>,
    pub(super) has_conflict: bool,
}

enum DiEnterState {
    Idle,
    AfterDirective(DiDirective),
    AfterIncluderReset(DiDirective),
}

/// Extracts header paths entered by an actual executed `#include`, `#include_next`, `#import`, or
/// `-include` directive from top-level lexical state of `clang -E -dI` stdout.
///
/// Clang emits a 3-line sequence for every real header entry:
/// 1. `#<dir> <target> /* clang -E -dI */`
/// 2. `# <line> "<includer>"` (no enter/return flags, matching the active file on the stack)
/// 3. `# 1 "<entered_path>" 1` (enter flag `1`, whose decoded path ends with `<target>`'s
///    normalized path components)
///
/// Repeated non-`#include_next` directives from the same includer with the same target must
/// resolve consistently; conflicting destinations mark `has_conflict = true` so callers fail
/// closed as inconclusive.
pub(super) fn parse_di_entered_paths(stdout: &str) -> DiParseResult {
    let mut source_events: Vec<DiSourceEvent> = Vec::new();
    let mut cmd_entered: Vec<String> = Vec::new();
    let mut has_conflict = false;
    let mut state = DiEnterState::Idle;
    let mut file_stack: Vec<String> = Vec::new();
    let mut resolved_directives: BTreeMap<(String, bool, String), String> = BTreeMap::new();

    for line in extract_top_level_preprocessor_lines(stdout) {
        if pragma_suppresses_line_marker(line) {
            has_conflict = true;
            state = DiEnterState::Idle;
            continue;
        }
        if let Some(mut directive) = parse_di_include_directive(line) {
            let in_cmd_context = is_in_cmd_context(&file_stack);
            if !in_cmd_context {
                let depth = file_stack.len().max(1);
                directive.source_event_idx = Some(source_events.len());
                source_events.push(DiSourceEvent {
                    depth,
                    entered_path: None,
                });
            }
            state = DiEnterState::AfterDirective(directive);
            continue;
        }
        if let Some((line_num, path, flags)) = parse_linemarker(line) {
            let has_enter = flags.contains(&"1");
            let has_return = flags.contains(&"2");
            let in_cmd_context = is_in_cmd_context(&file_stack);
            let current_includer = file_stack.last().cloned().unwrap_or_default();

            state = step_di_linemarker(
                state,
                &DiLinemarkerStep {
                    line_num,
                    path: &path,
                    has_enter,
                    has_return,
                    in_cmd_context,
                    current_includer: &current_includer,
                    stack_empty: file_stack.is_empty(),
                },
                &mut resolved_directives,
                &mut source_events,
                &mut cmd_entered,
                &mut has_conflict,
            );
            update_file_stack(&mut file_stack, path, has_enter, has_return);
            continue;
        }
        state = DiEnterState::Idle;
    }

    DiParseResult {
        source_events,
        cmd_entered,
        has_conflict,
    }
}

fn is_in_cmd_context(file_stack: &[String]) -> bool {
    file_stack
        .iter()
        .any(|f| matches!(f.as_str(), "<built-in>" | "<command line>"))
}

fn pragma_suppresses_line_marker(line: &str) -> bool {
    let trimmed = line.trim_start_matches(is_make_ascii_whitespace);
    let Some(after_hash) = trimmed.strip_prefix('#') else {
        return false;
    };
    let after_hash = after_hash.trim_start_matches(is_make_ascii_whitespace);
    let Some(rest) = after_hash.strip_prefix("pragma") else {
        return false;
    };
    if !rest.starts_with(is_make_ascii_whitespace) {
        return false;
    }
    rest.contains("diagnostic")
        && rest.contains("ignored")
        && (rest.contains("-Wgnu-line-marker")
            || rest.contains("\"-Wgnu\"")
            || rest.contains("\"-Weverything\""))
}

struct DiLinemarkerStep<'a> {
    line_num: u32,
    path: &'a str,
    has_enter: bool,
    has_return: bool,
    in_cmd_context: bool,
    current_includer: &'a str,
    stack_empty: bool,
}

fn is_includer_reset(step: &DiLinemarkerStep<'_>) -> bool {
    !step.has_enter && !step.has_return && (step.stack_empty || step.path == step.current_includer)
}

fn is_file_enter(step: &DiLinemarkerStep<'_>) -> bool {
    step.line_num == 1
        && step.has_enter
        && !(step.path.starts_with('<') && step.path.ends_with('>'))
}

fn step_di_linemarker(
    state: DiEnterState,
    step: &DiLinemarkerStep<'_>,
    resolved_directives: &mut BTreeMap<(String, bool, String), String>,
    source_events: &mut [DiSourceEvent],
    cmd_entered: &mut Vec<String>,
    has_conflict: &mut bool,
) -> DiEnterState {
    match state {
        DiEnterState::AfterDirective(directive) if is_includer_reset(step) => {
            DiEnterState::AfterIncluderReset(directive)
        }
        DiEnterState::AfterDirective(directive) if step.in_cmd_context && is_file_enter(step) => {
            record_di_entry(
                &directive,
                step,
                resolved_directives,
                source_events,
                cmd_entered,
                has_conflict,
            );
            DiEnterState::Idle
        }
        DiEnterState::AfterIncluderReset(directive) if is_file_enter(step) => {
            record_di_entry(
                &directive,
                step,
                resolved_directives,
                source_events,
                cmd_entered,
                has_conflict,
            );
            DiEnterState::Idle
        }
        _ => DiEnterState::Idle,
    }
}

fn record_di_entry(
    directive: &DiDirective,
    step: &DiLinemarkerStep<'_>,
    resolved_directives: &mut BTreeMap<(String, bool, String), String>,
    source_events: &mut [DiSourceEvent],
    cmd_entered: &mut Vec<String>,
    has_conflict: &mut bool,
) {
    if !di_target_matches(&directive.target_path, step.path) {
        return;
    }
    let norm_entered = normalized_path_segments(step.path).join("/");
    if !directive.is_include_next {
        let target_key = normalized_path_segments(&directive.target_path).join("/");
        let lookup_key = (
            step.current_includer.to_owned(),
            directive.is_angled,
            target_key,
        );
        if let Some(prev) = resolved_directives.get(&lookup_key) {
            if prev != &norm_entered {
                *has_conflict = true;
            }
        } else {
            resolved_directives.insert(lookup_key, norm_entered);
        }
    }
    if step.in_cmd_context {
        cmd_entered.push(step.path.to_owned());
    } else if let Some(idx) = directive.source_event_idx
        && let Some(event) = source_events.get_mut(idx)
    {
        event.entered_path = Some(step.path.to_owned());
    }
}

fn update_file_stack(stack: &mut Vec<String>, path: String, has_enter: bool, has_return: bool) {
    if has_enter {
        stack.push(path);
        return;
    }
    if has_return {
        stack.pop();
    }
    if let Some(top) = stack.last_mut() {
        *top = path;
    } else {
        stack.push(path);
    }
}

fn parse_di_include_directive(line: &str) -> Option<DiDirective> {
    const MARKER: &str = " /* clang -E -dI */";
    let body = line.strip_suffix(MARKER)?;
    let trimmed = body.trim_start_matches(is_make_ascii_whitespace);
    let after_hash = trimmed.strip_prefix('#')?;
    let after_hash = after_hash.trim_start_matches(is_make_ascii_whitespace);
    let (is_include_next, rest) = after_hash
        .strip_prefix("include_next")
        .map(|r| (true, r))
        .or_else(|| {
            after_hash
                .strip_prefix("include")
                .or_else(|| after_hash.strip_prefix("import"))
                .map(|r| (false, r))
        })?;
    let rest = rest.trim_matches(is_make_ascii_whitespace);
    let (is_angled, target) = rest
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(|quoted| (false, quoted))
        .or_else(|| {
            rest.strip_prefix('<')
                .and_then(|s| s.strip_suffix('>'))
                .map(|angled| (true, angled))
        })?;
    if target.is_empty() {
        return None;
    }
    Some(DiDirective {
        is_include_next,
        is_angled,
        target_path: target.to_owned(),
        source_event_idx: None,
    })
}

fn normalized_path_segments(raw: &str) -> Vec<&str> {
    raw.split(['/', '\\'])
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect()
}

fn di_target_matches(expected_target: &str, entered_path: &str) -> bool {
    let target_segs = normalized_path_segments(expected_target);
    let entered_segs = normalized_path_segments(entered_path);
    if target_segs.is_empty() || entered_segs.len() < target_segs.len() {
        return false;
    }
    let tail = &entered_segs[entered_segs.len() - target_segs.len()..];
    tail.iter().zip(&target_segs).all(|(actual, expected)| {
        if cfg!(any(windows, target_os = "macos")) {
            actual.eq_ignore_ascii_case(expected)
        } else {
            actual == expected
        }
    })
}

fn parse_linemarker(line: &str) -> Option<(u32, String, Vec<&str>)> {
    let rest = line.strip_prefix("# ")?;
    let (num_str, after_num) = rest.split_once(' ')?;
    if !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let line_num = num_str.parse::<u32>().ok()?;
    let after_quote = after_num.strip_prefix('"')?;
    let (path, tail) = parse_c_quoted_string(after_quote)?;
    if path.is_empty() {
        return None;
    }
    let flags: Vec<&str> = tail
        .split(is_make_ascii_whitespace)
        .filter(|s| !s.is_empty())
        .collect();
    Some((line_num, path, flags))
}

fn parse_c_quoted_string(rest: &str) -> Option<(String, &str)> {
    let mut bytes = rest.bytes().peekable();
    let mut out = Vec::with_capacity(rest.len());
    while let Some(b) = bytes.next() {
        match b {
            b'"' => {
                return Some((
                    String::from_utf8(out).ok()?,
                    &rest[rest.len() - bytes.len()..],
                ));
            }
            b'\\' => out.push(decode_c_escape(&mut bytes)?),
            _ => out.push(b),
        }
    }
    None
}

const SIMPLE_C_ESCAPES: &[(u8, u8)] = &[
    (b'\\', b'\\'),
    (b'"', b'"'),
    (b'\'', b'\''),
    (b'?', b'?'),
    (b'a', 0x07),
    (b'b', 0x08),
    (b'f', 0x0c),
    (b'n', b'\n'),
    (b'r', b'\r'),
    (b't', b'\t'),
    (b'v', 0x0b),
];

fn decode_c_escape(bytes: &mut std::iter::Peekable<std::str::Bytes<'_>>) -> Option<u8> {
    let esc = *bytes.peek()?;
    let (radix, limit) = match esc {
        b'0'..=b'7' => (8, 3),
        b'x' => {
            bytes.next();
            (16, 2)
        }
        _ => {
            bytes.next();
            let mapped = SIMPLE_C_ESCAPES
                .iter()
                .find_map(|&(k, v)| (k == esc).then_some(v));
            return Some(mapped.unwrap_or(esc));
        }
    };
    let mut value = char::from(bytes.next()?).to_digit(radix)?;
    for _ in 1..limit {
        let Some(digit) = bytes.peek().and_then(|&b| char::from(b).to_digit(radix)) else {
            break;
        };
        bytes.next();
        value = value * radix + digit;
    }
    u8::try_from(value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linemarkers_decode_bounded_numeric_and_simple_escapes_before_flags() {
        let marker = r#"# 17 "dir\\a\"b\t\101\57\7z\x41B\x6a\x4F\x9z\q.h" 1 3"#;
        assert_eq!(
            parse_linemarker(marker),
            Some((17, "dir\\a\"b\tA/\x07zABjO\tzq.h".into(), vec!["1", "3"]))
        );
        assert_eq!(
            parse_c_quoted_string(r#"\303\xA9\1017" tail"#),
            Some(("éA7".into(), " tail"))
        );
        assert_eq!(
            parse_c_quoted_string(r#"\x0a\x0D\n"next"#),
            Some(("\n\r\n".into(), "next"))
        );
    }

    #[test]
    fn malformed_linemarkers_do_not_supply_paths() {
        for line in [
            r#"# +1 "a""#,
            r#"#  "a""#,
            r#"# 1 """#,
            r#"# 1 "open"#,
            r#"# 1 "a\"#,
            r#"# 1 "\x""#,
            r#"# 1 "\xQ""#,
            r#"# 1 "\400""#,
            r#"# 1 "\xFF""#,
        ] {
            assert_eq!(parse_linemarker(line), None, "{line}");
        }
    }

    #[test]
    fn a_directive_can_precede_the_initial_includer_marker() {
        let output = r#"#include "a.h" /* clang -E -dI */
# 1 "a.cpp"
# 1 "a.h" 1"#;

        let trace = parse_di_entered_paths(output);

        assert_eq!(trace.source_events.len(), 1);
        assert_eq!(trace.source_events[0].entered_path.as_deref(), Some("a.h"));
        assert_eq!(trace.source_events[0].depth, 1);
    }

    #[test]
    fn source_entries_require_an_includer_reset_then_a_real_enter() {
        let head = "# 1 \"main.cpp\"\n#include \"a.h\" /* clang -E -dI */\n";
        for (markers, expected) in [
            ("# 4 \"main.cpp\"\n# 1 \"a.h\" 1", Some("a.h")),
            ("# 1 \"a.h\" 1", None),
            ("# 4 \"wrong.cpp\"\n# 1 \"a.h\" 1", None),
            ("# 4 \"main.cpp\" 2\n# 1 \"a.h\" 1", None),
            ("# 4 \"main.cpp\" 1\n# 1 \"a.h\" 1", None),
            ("# 4 \"main.cpp\"\n# 2 \"a.h\" 1", None),
            ("# 4 \"main.cpp\"\n# 1 \"a.h\"", None),
            ("# 4 \"main.cpp\"\n# 1 \"other.h\" 1", None),
        ] {
            let result = parse_di_entered_paths(&format!("{head}{markers}"));
            assert_eq!(result.source_events.len(), 1);
            assert_eq!(
                result.source_events[0].entered_path.as_deref(),
                expected,
                "{markers}"
            );
        }
    }

    #[test]
    fn command_line_includes_can_enter_directly_until_return_to_source() {
        let result = parse_di_entered_paths(
            r#"# 1 "main.cpp"
# 1 "<built-in>" 1
#include "force.h" /* clang -E -dI */
# 1 "force.h" 1
#include "nested.h" /* clang -E -dI */
# 1 "nested.h" 1
# 2 "force.h" 2
# 1 "<built-in>" 2
# 1 "main.cpp" 2
#include "local.h" /* clang -E -dI */
# 4 "main.cpp"
# 1 "local.h" 1"#,
        );
        assert_eq!(result.cmd_entered, ["force.h", "nested.h"]);
        assert_eq!(result.source_events.len(), 1);
        assert_eq!(result.source_events[0].depth, 1);
        assert_eq!(
            result.source_events[0].entered_path.as_deref(),
            Some("local.h")
        );
        assert!(!result.has_conflict);
    }

    #[test]
    fn command_context_still_requires_a_real_file_enter() {
        for (target, line, expected) in [
            ("<built-in>", 1, false),
            ("<odd.h", 1, true),
            ("odd.h>", 1, true),
            ("late.h", 2, false),
        ] {
            let result = parse_di_entered_paths(&format!(
                "# 1 \"<command line>\"\n#include \"{target}\" /* clang -E -dI */\n# {line} \"{target}\" 1"
            ));
            assert!(result.source_events.is_empty());
            assert_eq!(!result.cmd_entered.is_empty(), expected, "{target}");
        }
    }

    #[test]
    fn repeated_directives_conflict_only_when_the_resolved_path_changes() {
        let first = r#"# 1 "main.cpp"
#include "a.h" /* clang -E -dI */
# 4 "main.cpp"
# 1 "inc/a.h" 1
# 5 "main.cpp" 2
#include "a.h" /* clang -E -dI */
# 6 "main.cpp"
"#;
        for (path, conflict) in [("./inc//a.h", false), ("other/a.h", true)] {
            let result = parse_di_entered_paths(&format!("{first}# 1 \"{path}\" 1"));
            assert_eq!(result.has_conflict, conflict);
            assert_eq!(result.source_events[1].entered_path.as_deref(), Some(path));
        }
    }

    #[test]
    fn directive_targets_match_complete_nonempty_path_suffixes() {
        assert_eq!(
            normalized_path_segments(r"./inc\\./sub/a.h"),
            ["inc", "sub", "a.h"]
        );
        assert!(di_target_matches("inc/a.h", r"C:\proj\inc\.\a.h"));
        assert!(!di_target_matches("inc/a.h", "a.h"));
        assert!(!di_target_matches("inc/a.h", "other/a.h"));
        assert!(!di_target_matches("./", "inc/a.h"));
        assert_eq!(
            di_target_matches("inc/a.h", "INC/A.H"),
            cfg!(any(windows, target_os = "macos"))
        );
    }

    #[test]
    fn diagnostic_pragmas_that_hide_gnu_line_markers_invalidate_the_trace() {
        for flag in ["-Wgnu-line-marker", "-Wgnu", "-Weverything"] {
            let pragma = format!("  # pragma clang diagnostic ignored \"{flag}\"");
            assert!(parse_di_entered_paths(&pragma).has_conflict, "{flag}");
        }
        for line in [
            r#"#pragmaX clang diagnostic ignored "-Wgnu""#,
            r#"#pragma clang diagnostic warning "-Wgnu""#,
            r#"#pragma clang diagnostic ignored "-Wgnu-other""#,
        ] {
            assert!(!parse_di_entered_paths(line).has_conflict, "{line}");
        }
    }
}
