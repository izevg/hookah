use hookah_domain::slop::SlopThresholds;

use crate::evidence::{CommentEvidence, CommentRegion, CommentSpan, CommentTag};

use super::lexer::{Comment, Lexed};
use super::structure::{FunctionBody, Structure};

pub(super) fn scan(
    lexed: &Lexed<'_>,
    structure: &Structure,
    thresholds: &SlopThresholds,
) -> CommentEvidence {
    let mut evidence = CommentEvidence::default();
    let license_end = license_header(lexed);
    let mut scopes = Vec::new();
    let mut bodies = structure.bodies.iter().enumerate().peekable();
    let mut statistics: Vec<_> = structure
        .bodies
        .iter()
        .map(|_| CommentStats::default())
        .collect();
    let mut tokens = lexed.tokens.iter().enumerate().peekable();

    for (index, comment) in lexed.comments.iter().enumerate() {
        if comment.doc || comment.line <= license_end {
            continue;
        }
        let text = content(comment.text);
        while let Some(&(index, body)) = bodies.peek() {
            if body.start_line > comment.line {
                break;
            }
            scopes.push(index);
            bodies.next();
        }
        while scopes
            .last()
            .is_some_and(|&i| structure.bodies[i].end_line < comment.line)
        {
            scopes.pop();
        }
        while tokens
            .peek()
            .is_some_and(|(_, token)| token.line <= comment.end_line)
        {
            tokens.next();
        }
        let next_token = tokens
            .peek()
            .map_or(lexed.tokens.len(), |&(index, _)| index);
        let previous = index.checked_sub(1).and_then(|i| lexed.comments.get(i));
        let next = lexed.comments.get(index + 1);

        let checks = [
            (banner(text), CommentTag::Banner),
            (emoji(text), CommentTag::Emoji),
            (
                narration(text, comment, previous, next),
                CommentTag::Narration,
            ),
            (end_marker(text), CommentTag::EndMarker),
            (empty_label(text), CommentTag::EmptyLabel),
            (vague_todo(text), CommentTag::VagueTodo),
            (
                obvious(text, comment, lexed, next_token),
                CommentTag::Obvious,
            ),
        ];
        let tags: Vec<_> = checks
            .into_iter()
            .filter_map(|(matched, tag)| matched.then_some(tag))
            .collect();
        if !tags.is_empty() {
            evidence.spans.push(CommentSpan {
                bytes: comment.start_byte..comment.start_byte + comment.text.len(),
                line: comment.line,
                tags,
                advisory_only: true,
            });
        }
        if let Some(&scope) = scopes.last() {
            statistics[scope].record(
                comment,
                lexed,
                next_token,
                thresholds,
                &mut evidence.regions,
            );
        }
    }
    for (index, stats) in statistics.into_iter().enumerate() {
        let FunctionBody {
            start_line,
            end_line,
        } = structure.bodies[index];
        let sloc = structure.functions[index].sloc;
        let first = stats.first.unwrap_or(start_line);
        if stats.alternating_max >= 4
            || (sloc >= 10
                && u64::from(stats.lines) * 100
                    > u64::from(thresholds.max_comment_ratio_pct) * u64::from(sloc))
        {
            evidence.regions.push(CommentRegion {
                start_line: first.min(end_line),
                end_line,
                tag: CommentTag::Density,
                advisory_only: true,
            });
        }
    }
    evidence.spans = unique_spans(evidence.spans);
    evidence
}

pub(super) fn unique_spans(mut spans: Vec<CommentSpan>) -> Vec<CommentSpan> {
    spans.sort_unstable_by_key(|span| (span.bytes.start, span.bytes.end));
    let mut unique: Vec<CommentSpan> = Vec::new();
    for span in spans {
        if let Some(last) = unique.last_mut()
            && span.bytes.start < last.bytes.end
        {
            last.bytes.end = last.bytes.end.max(span.bytes.end);
            last.tags.extend(span.tags);
            last.tags.sort_unstable();
            last.tags.dedup();
        } else {
            unique.push(span);
        }
    }
    unique
}

#[derive(Default)]
struct CommentStats {
    lines: u32,
    last: u32,
    first: Option<u32>,
    block: u32,
    block_start: u32,
    block_alert: Option<usize>,
    alternating: u32,
    alternating_max: u32,
    alternating_line: u32,
}

impl CommentStats {
    fn record(
        &mut self,
        comment: &Comment<'_>,
        lexed: &Lexed<'_>,
        next_token: usize,
        thresholds: &SlopThresholds,
        regions: &mut Vec<CommentRegion>,
    ) {
        self.first.get_or_insert(comment.line);
        self.lines += (comment.end_line + 1).saturating_sub(comment.line.max(self.last + 1));
        let block_size = comment.end_line - comment.line + 1;
        let before = self.block;
        if comment.trailing {
            self.block = 0;
            self.block_alert = None;
        } else if self.block > 0 && comment.line == self.last + 1 {
            self.block += block_size;
        } else {
            self.block = block_size;
            self.block_start = comment.line;
            self.block_alert = None;
        }
        let crossed_limit = self.block > thresholds.max_inline_comment_block
            && (before <= thresholds.max_inline_comment_block || comment.line == self.block_start);
        if crossed_limit {
            self.block_alert = Some(regions.len());
            regions.push(CommentRegion {
                start_line: self.block_start,
                end_line: comment.end_line,
                tag: CommentTag::LongBlock,
                advisory_only: true,
            });
        } else if let Some(region) = self.block_alert {
            regions[region].end_line = comment.end_line;
        }
        self.last = self.last.max(comment.end_line);

        if !comment.trailing
            && block_size == 1
            && single_statement(lexed, next_token, comment.end_line + 1)
        {
            self.alternating = if comment.line == self.alternating_line + 2 {
                self.alternating + 1
            } else {
                1
            };
            self.alternating_line = comment.line;
            self.alternating_max = self.alternating_max.max(self.alternating);
        }
    }
}

fn single_statement(lexed: &Lexed<'_>, next_token: usize, line: u32) -> bool {
    let tokens = &lexed.tokens[next_token..];
    if tokens.first().is_none_or(|token| {
        token.line != line
            || (!token.ident()
                && matches!(
                    token.text,
                    "{" | "}"
                        | ";"
                        | "if"
                        | "for"
                        | "while"
                        | "try"
                        | "else"
                        | "def"
                        | "fn"
                        | "function"
                ))
    }) {
        return false;
    }
    let mut ended = false;
    for token in tokens.iter().take_while(|token| token.line == line) {
        if ended || token.end_line > line || token.is("{") {
            return false;
        }
        ended = token.is(";");
    }
    true
}

pub(super) fn content(text: &str) -> &str {
    let text = text
        .strip_prefix("//")
        .or_else(|| text.strip_prefix('#'))
        .unwrap_or(text);
    let text = text
        .strip_prefix("/*")
        .and_then(|text| text.strip_suffix("*/"))
        .unwrap_or(text);
    text.trim()
}

fn license_header(lexed: &Lexed<'_>) -> u32 {
    let code_start = lexed.code_lines.first().copied().unwrap_or(u32::MAX);
    let mut end = 0;
    let mut signature = false;
    for comment in &lexed.comments {
        if comment.line >= code_start || comment.line > end + 2 {
            break;
        }
        let lowercase = comment.text.to_ascii_lowercase();
        signature |= [
            "copyright",
            "spdx-license-identifier",
            "licensed under",
            "all rights reserved",
            "permission is hereby granted",
            "apache license",
        ]
        .iter()
        .any(|marker| lowercase.contains(marker));
        end = comment.end_line;
    }
    if signature { end } else { 0 }
}

fn banner(text: &str) -> bool {
    let separator = |c: char| matches!(c, '=' | '-' | '*' | '#' | '─'..='╿');
    let mut lead = 0;
    let middle = text.trim_start_matches(|c| {
        if separator(c) {
            lead += 1;
            true
        } else {
            false
        }
    });
    if middle.is_empty() {
        return lead >= 3;
    }
    let mut tail = 0;
    let middle = middle.trim_end_matches(|c| {
        if separator(c) {
            tail += 1;
            true
        } else {
            false
        }
    });
    lead >= 1
        && tail >= 1
        && lead + tail >= 3
        && middle.chars().any(|c| c.is_uppercase())
        && !middle.chars().any(|c| c.is_lowercase())
}

fn emoji(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '✅' | '🚀'
                | '🔒'
                | '✨'
                | '🔥'
                | '💡'
                | '🎯'
                | '⚡'
                | '🛠'
                | '⚠'
                | '❌'
                | '📌'
                | '🎉'
                | '👉'
        )
    })
}

fn numbered_step(text: &str) -> bool {
    let Some((head, _)) = text.split_once(':') else {
        return false;
    };
    let mut words = head.split_whitespace();
    words
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("step"))
        && words
            .next()
            .is_some_and(|word| word.bytes().all(|b| b.is_ascii_digit()))
        && words.next().is_none()
}

fn sequence(text: &str) -> Option<u8> {
    let first = text.split_whitespace().next()?.trim_end_matches([',', ':']);
    ["first", "next", "finally"]
        .iter()
        .position(|word| first.eq_ignore_ascii_case(word))
        .map(|index| index as u8)
}

fn narration(
    text: &str,
    comment: &Comment<'_>,
    previous: Option<&Comment<'_>>,
    next: Option<&Comment<'_>>,
) -> bool {
    if numbered_step(text) {
        return true;
    }
    let Some(step) = sequence(text) else {
        return false;
    };
    previous.is_some_and(|peer| {
        !peer.doc
            && comment.line.saturating_sub(peer.end_line) <= 8
            && sequence(content(peer.text)).is_some_and(|other| other < step)
    }) || next.is_some_and(|peer| {
        !peer.doc
            && peer.line.saturating_sub(comment.end_line) <= 8
            && sequence(content(peer.text)).is_some_and(|other| other > step)
    })
}

fn end_marker(text: &str) -> bool {
    let text = text.trim_end_matches(['.', ';']);
    let Some((first, rest)) = text.split_once(char::is_whitespace) else {
        return false;
    };
    if !first.eq_ignore_ascii_case("end") {
        return false;
    }
    let rest = rest.trim_start();
    let lower = rest.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "if" | "else"
            | "loop"
            | "for"
            | "while"
            | "match"
            | "class"
            | "function"
            | "method"
            | "switch"
            | "try"
            | "catch"
            | "block"
            | "of function"
            | "of loop"
            | "of class"
            | "of method"
            | "of block"
            | "of if"
    ) {
        return true;
    }
    rest.chars().all(|c| c.is_alphanumeric() || c == '_')
        && (rest.contains('_') || rest.chars().skip(1).any(|c| c.is_uppercase()))
}

fn empty_label(text: &str) -> bool {
    [
        "main logic",
        "core logic",
        "business logic",
        "helper function",
        "entry point",
        "error handling",
        "note: this is important",
        "important: please read",
    ]
    .iter()
    .any(|phrase| text.trim_end_matches('.').eq_ignore_ascii_case(phrase))
}

fn vague_todo(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let trimmed = lower.trim_end_matches(['.', '!']);
    let trimmed = trimmed
        .strip_prefix("todo:")
        .or_else(|| trimmed.strip_prefix("todo "))
        .map_or(trimmed, str::trim);
    matches!(
        trimmed,
        "todo"
            | "fixme"
            | "improve this"
            | "fix this"
            | "implement this"
            | "finish this"
            | "future improvements"
            | "additional optimization"
            | "add more validation"
            | "add validation"
            | "add tests"
            | "handle errors"
            | "optimize later"
            | "refactor later"
            | "placeholder"
            | "implement later"
    )
}

fn obvious(text: &str, comment: &Comment<'_>, lexed: &Lexed<'_>, next_token: usize) -> bool {
    if comment.trailing || comment.line != comment.end_line || text.contains([':', '!', '?', '`']) {
        return false;
    }
    let Some(next) = lexed
        .tokens
        .get(next_token)
        .filter(|next| next.line == comment.end_line + 1)
    else {
        return false;
    };
    let mut matched = 0;
    let mut meaningful = 0;
    for (index, word) in text.split_whitespace().enumerate() {
        if index >= 6 {
            return false;
        }
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        if word.is_empty()
            || ["a", "an", "the", "this", "to", "of", "and", "for", "our"]
                .iter()
                .any(|w| word.eq_ignore_ascii_case(w))
        {
            continue;
        }
        if [
            "because",
            "avoid",
            "prevents",
            "prevent",
            "otherwise",
            "compatibility",
            "workaround",
            "required",
            "so",
        ]
        .iter()
        .any(|w| word.eq_ignore_ascii_case(w))
        {
            return false;
        }
        meaningful += 1;
        let line = lexed.tokens[next_token..]
            .iter()
            .take_while(|token| token.line == next.line);
        if line
            .clone()
            .any(|token| !token.literal() && identifier_has(token.text, word))
            || (index == 0
                && ["initialize", "declare", "assign", "set"]
                    .iter()
                    .any(|w| word.eq_ignore_ascii_case(w))
                && line.clone().any(|token| token.is("=")))
        {
            matched += 1;
        }
    }
    meaningful >= 2 && matched * 5 >= meaningful * 4
}

fn identifier_has(identifier: &str, word: &str) -> bool {
    identifier
        .split(|c: char| !c.is_alphanumeric())
        .any(|part| {
            if part.eq_ignore_ascii_case(word) {
                return true;
            }
            let mut start = 0;
            let mut last_lower = false;
            for (index, ch) in part.char_indices() {
                if ch.is_uppercase() && last_lower {
                    if part[start..index].eq_ignore_ascii_case(word) {
                        return true;
                    }
                    start = index;
                }
                last_lower = ch.is_lowercase() || ch.is_ascii_digit();
            }
            part[start..].eq_ignore_ascii_case(word)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lexer::{Language, lex},
        structure::extract,
    };

    #[test]
    fn overlapping_spans_merge_transitively_without_joining_touching_comments() {
        let span = |bytes, tag| CommentSpan {
            bytes,
            line: 1,
            tags: vec![tag],
            advisory_only: true,
        };
        let observations = vec![
            span(8..13, CommentTag::Emoji),
            span(13..19, CommentTag::VagueTodo),
            span(6..9, CommentTag::Emoji),
            span(4..7, CommentTag::Banner),
        ];

        let report = unique_spans(observations);

        assert_eq!(report.len(), 2);
        assert_eq!(report[0].bytes, 4..13);
        assert_eq!(report[0].tags, [CommentTag::Banner, CommentTag::Emoji]);
        assert_eq!(report[1], span(13..19, CommentTag::VagueTodo));
    }

    fn rules(source: &str, language: Language) -> Vec<String> {
        let lexed = lex(source, language);
        let structure = extract(&lexed, language);
        let evidence = scan(&lexed, &structure, &SlopThresholds::default());
        evidence
            .spans
            .into_iter()
            .flat_map(|span| span.tags)
            .chain(evidence.regions.into_iter().map(|region| region.tag))
            .map(|tag| {
                match tag {
                    CommentTag::Banner => "slop/comment-banner",
                    CommentTag::Emoji => "slop/comment-emoji",
                    CommentTag::Narration => "slop/comment-narration",
                    CommentTag::EndMarker => "slop/comment-end-marker",
                    CommentTag::EmptyLabel => "slop/comment-empty-label",
                    CommentTag::VagueTodo => "slop/comment-vague-todo",
                    CommentTag::Obvious => "slop/comment-obvious",
                    CommentTag::Density => "slop/comment-density",
                    CommentTag::LongBlock => "slop/comment-over-explained",
                }
                .to_owned()
            })
            .collect()
    }

    #[test]
    fn banners_require_enough_separators_and_an_uppercase_heading() {
        for (text, expected) in [
            ("===", true),
            ("--", false),
            ("= BUILD ==", true),
            ("==== BUILD =", true),
            ("BUILD ===", false),
            ("=== BUILD", false),
            ("= BUILD =", false),
            ("== 2026 ==", false),
            ("== Build ==", false),
        ] {
            assert_eq!(banner(text), expected, "{text}");
        }
    }

    #[test]
    fn sequence_requires_ordered_nearby_non_doc_comments() {
        for (text, expected) in [
            ("Step 9: load", true),
            ("Rank 9: load", false),
            ("Step nine: load", false),
            ("Step 9 extra: load", false),
            ("Step 9", false),
        ] {
            assert_eq!(numbered_step(text), expected, "{text}");
        }

        let comment = |text, line, doc| Comment {
            text,
            start_byte: 0,
            line,
            end_line: line,
            doc,
            trailing: false,
        };
        let current = comment("// Next, review", 10, false);
        for (previous, text, line, doc, expected) in [
            (true, "// First: load", 2, false, true),
            (true, "// First load", 1, false, false),
            (true, "// First load", 2, true, false),
            (true, "// Next load", 2, false, false),
            (false, "// Finally: save", 18, false, true),
            (false, "// Finally save", 19, false, false),
            (false, "// Finally save", 18, true, false),
            (false, "// Next save", 18, false, false),
        ] {
            let peer = comment(text, line, doc);
            let (earlier, later) = if previous {
                (Some(&peer), None)
            } else {
                (None, Some(&peer))
            };
            assert_eq!(
                narration(content(current.text), &current, earlier, later),
                expected
            );
        }
    }

    #[test]
    fn end_markers_require_a_block_name_or_identifier() {
        for (text, expected) in [
            ("End of function.", true),
            ("end parseResult;", true),
            ("end parse_result", true),
            ("end Parse", false),
            ("end the request", false),
            ("end parse-Result", false),
            ("start parse_result", false),
        ] {
            assert_eq!(end_marker(text), expected, "{text}");
        }
    }

    #[test]
    fn license_header_stops_at_the_first_code_line_or_blank_gap() {
        for (source, end) in [
            (
                "// SPDX-License-Identifier: MIT\n\n// Distribution terms\nlet x;\n// Footer",
                3,
            ),
            ("// Copyright 2026\n\n\n// Main logic\nlet x;", 1),
            ("// Copyright 2026\nlet x; // Footer", 1),
            ("let x; // Copyright 2026", 0),
            ("// Main logic\nlet x;", 0),
        ] {
            assert_eq!(
                license_header(&lex(source, Language::Node)),
                end,
                "{source}"
            );
        }
    }

    #[test]
    fn obvious_comments_require_local_identifier_matches_and_no_reasoning() {
        for (source, expected) in [
            ("// Validate user\nvalidateUser();", true),
            ("// Parse2 value\nparse2Value();", true),
            ("// The user and account\nuse(user, account);", true),
            ("// --- user account\nuse(user, account);", true),
            ("// Assign user account\nlet user_account = read();", true),
            ("// Assign user account\nuse(user, account);", false),
            ("// User assign account\nlet user_account = read();", false),
            ("// Track the user and account\ntrack(user, account);", true),
            (
                "// Track the user and our account\ntrack(user, account);",
                true,
            ),
            (
                "// Track each user account state\ntrack(user, account, state);",
                true,
            ),
            (
                "// Track each user account state\ntrack(user, account);",
                false,
            ),
            ("// User\nuse(user);", false),
            ("// User account\nconsole.log('user account');", false),
            ("// User account\nuse(user);\nuse(account);", false),
            ("// User account\n\nuse(user, account);", false),
            ("// User account!\nuse(user, account);", false),
            (
                "// User account because it can expire\nuse(user, account);",
                false,
            ),
            ("let x; // User account\nuse(user, account);", false),
            ("/* User account\n*/\nuse(user, account);", false),
        ] {
            let lexed = lex(source, Language::Node);
            let comment = &lexed.comments[0];
            let offset = lexed
                .tokens
                .partition_point(|token| token.line <= comment.end_line);
            assert_eq!(
                obvious(content(comment.text), comment, &lexed, offset),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn single_statement_requires_a_complete_statement_on_the_requested_line() {
        for (source, line, expected) in [
            ("run();\nother();", 1, true),
            ("run();", 2, false),
            ("run(); other();", 1, false),
            ("if (yes) run();", 1, false),
            ("}", 1, false),
            (";", 1, false),
            ("const x = { ready: true };", 1, false),
            ("const x = \x60first\nsecond\x60;", 1, false),
            ("", 1, false),
        ] {
            assert_eq!(
                single_statement(&lex(source, Language::Node), 0, line),
                expected,
                "{source}"
            );
        }
        assert!(single_statement(&lex("fn()", Language::Node), 0, 1));
    }

    #[test]
    fn density_ratio_requires_ten_code_lines_and_exceeding_the_limit() {
        for (code_lines, comment_lines, expected) in
            [(9, 4, false), (10, 3, false), (10, 4, false), (10, 5, true)]
        {
            let source = format!(
                "def f():\n{}{}",
                "    # External state\n".repeat(comment_lines),
                "    run()\n".repeat(code_lines - 1),
            );
            assert_eq!(
                rules(&source, Language::Python)
                    .iter()
                    .any(|rule| rule == "slop/comment-density"),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn comments_are_attributed_to_the_innermost_current_function() {
        let source = concat!(
            "fn outer() { // opening context\n",
            "    fn inner() {\n",
            "        // outside information\n",
            "        run();\n",
            "        // upstream contract\n",
            "        run();\n",
            "        // external state\n",
            "        run();\n",
            "        // fixed schedule\n",
            "        run();\n",
            "    } // closing context\n",
            "    run();\n",
            "}\n",
            "fn later() { run(); }\n",
            "// outer file context\n",
        );
        let lexed = lex(source, Language::Rust);
        let structure = extract(&lexed, Language::Rust);
        let report = scan(&lexed, &structure, &SlopThresholds::default());
        assert_eq!(
            report
                .regions
                .iter()
                .filter(|region| region.tag == CommentTag::Density)
                .map(|region| region.start_line)
                .collect::<Vec<_>>(),
            [3]
        );
    }

    #[test]
    fn density_includes_comments_on_the_function_boundaries() {
        let source = concat!(
            "fn f() { // opening context\n",
            "run(); // upstream contract\n",
            "run(); // external state\n",
            "run(); // fixed schedule\n",
            "run();\nrun();\nrun();\nrun();\nrun();\n",
            "} // closing context\n",
        );
        let report = rules(source, Language::Rust);
        assert_eq!(report, ["slop/comment-density"]);
    }

    #[test]
    fn inline_blocks_count_distinct_lines_and_report_each_crossing_once() {
        let mut stats = CommentStats::default();
        let mut report = Vec::new();
        let thresholds = SlopThresholds {
            max_inline_comment_block: 2,
            ..SlopThresholds::default()
        };
        for (start, end, trailing, total, block) in [
            (3, 4, false, 2, 2),
            (5, 5, false, 3, 3),
            (6, 6, false, 4, 4),
            (6, 6, true, 4, 0),
            (7, 7, false, 5, 1),
            (10, 12, false, 8, 3),
            (15, 17, false, 11, 3),
        ] {
            stats.record(
                &Comment {
                    text: "",
                    start_byte: 0,
                    line: start,
                    end_line: end,
                    trailing,
                    doc: false,
                },
                &Lexed::default(),
                0,
                &thresholds,
                &mut report,
            );
            assert_eq!((stats.lines, stats.block), (total, block), "line {start}");
            if start == 7 {
                assert_eq!(stats.block_start, 7);
            }
        }
        assert_eq!(
            report
                .iter()
                .map(|region| region.start_line)
                .collect::<Vec<_>>(),
            [3, 10, 15]
        );
    }

    #[test]
    fn alternating_count_excludes_trailing_comments_multiline_comments_and_gaps() {
        for (source, expected) in [
            ("// a\nrun();\n// b\nrun();\n// c\nrun();\n// d\nrun();", 4),
            ("// a\nrun();\n// b\nrun();\n// c\nrun();", 3),
            (
                "x(); // a\nrun();\n// b\nrun();\n// c\nrun();\n// d\nrun();",
                3,
            ),
            (
                "/* a\n*/\nrun();\n// b\nrun();\n// c\nrun();\n// d\nrun();",
                3,
            ),
            (
                "// a\n\nrun();\n// b\nrun();\n// c\nrun();\n// d\nrun();",
                3,
            ),
            (
                "// a\nrun();\n\n// b\nrun();\n// c\nrun();\n// d\nrun();",
                3,
            ),
        ] {
            let lexed = lex(source, Language::Node);
            let mut stats = CommentStats::default();
            for comment in &lexed.comments {
                let offset = lexed
                    .tokens
                    .partition_point(|token| token.line <= comment.end_line);
                stats.record(
                    comment,
                    &lexed,
                    offset,
                    &SlopThresholds::default(),
                    &mut Vec::new(),
                );
            }
            assert_eq!(stats.alternating_max, expected, "{source}");
        }
    }

    #[test]
    fn detects_every_comment_rule() {
        let source = concat!(
            "fn f() {\n",
            "// ╔══ WORKFLOW ══╗\n// 🚀\n// Step 1: run\n// Business logic\n// TODO: improve this\n// Finally run it\n",
            "go();\n",
            "// Validate user\nlet validate_user = true;\n",
            "// Initialize count\nlet count = 0;\n",
            "// We rely on the upstream clock\nwait();\n",
            "// The adapter uses a shared fixture\nfinish();\n",
            "} // end processOrder\n",
        );
        let got = rules(source, Language::Rust);
        for rule in [
            "banner",
            "emoji",
            "narration",
            "end-marker",
            "empty-label",
            "vague-todo",
            "over-explained",
            "density",
            "obvious",
        ] {
            assert!(
                got.contains(&format!("slop/comment-{rule}")),
                "Missing {rule}: {got:?}"
            );
        }
    }

    #[test]
    fn ignores_documentation_license_and_reasoning() {
        let rust = "// ==== LICENSE ====\n// Copyright 2026 🚀\n\n//! Step 1: required\n/// Main logic ✅\nfn f() {\n    // Validate user because this cache trusts the key\n    validate_user();\n    // TODO: DA-125 replace the staging route\n    // A first generation client sends no timestamp\n    read();\n}\n";
        let node = "/** Step 1: read this 🚀 */\nfunction fetch() {\n  // Return early to avoid retrying a stale credential\n  return credentials;\n}\n";
        let python = "\"\"\"Step 1: Main logic 🚀\"\"\"\ndef f():\n    \"\"\"TODO: improve this\"\"\"\n    pass\n";
        for (source, language) in [
            (rust, Language::Rust),
            (node, Language::Node),
            (python, Language::Python),
        ] {
            assert!(
                rules(source, language).is_empty(),
                "{language:?}: {:?}",
                rules(source, language)
            );
        }
    }

    #[test]
    fn recognizes_sequential_narration_and_density_by_ratio() {
        let source = concat!(
            "def f():\n    # First load data\n    load()\n    # Next validate data\n    validate()\n",
            "    # Finally save it\n    save()\n    # Reason one\n    # Reason two\n    # Reason three\n",
            "    a()\n    b()\n    c()\n    d()\n    e()\n    return 1\n",
        );
        let got = rules(source, Language::Python);
        assert_eq!(
            got.iter()
                .filter(|rule| *rule == "slop/comment-narration")
                .count(),
            3
        );
        assert!(got.iter().any(|rule| rule == "slop/comment-density"));
    }
}
