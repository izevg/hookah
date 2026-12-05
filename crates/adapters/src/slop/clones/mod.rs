mod detect;
mod groups;

use std::path::Path;

use hookah_domain::slop::{AnalysisState, CloneGroup, SlopThresholds};

use super::lexer::Token;

pub(super) struct Source {
    codes: Vec<u32>,
    lines: Vec<(u32, u32)>,
    cuts: Vec<usize>,
}

impl Source {
    pub fn from_tokens(tokens: &[Token<'_>], cuts: Vec<usize>) -> Self {
        let mut codes = Vec::with_capacity(tokens.len());
        let mut lines = Vec::with_capacity(tokens.len());
        for token in tokens {
            codes.push(token.clone_code());
            lines.push((token.line, token.end_line));
        }
        Self { codes, lines, cuts }
    }

    pub fn len(&self) -> usize {
        self.codes.len()
    }
}

#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub path: &'a Path,
    pub source: &'a Source,
}

pub(super) struct Clones {
    pub groups: Vec<CloneGroup>,
    pub duplicated_lines: Vec<u32>,
    pub state: AnalysisState,
}

pub(super) fn find(
    inputs: &[Input<'_>],
    thresholds: &SlopThresholds,
    remaining_work: &mut usize,
) -> Clones {
    let mut empty = Clones {
        groups: Vec::new(),
        duplicated_lines: Vec::new(),
        state: AnalysisState::Complete,
    };
    if inputs
        .iter()
        .try_fold(thresholds.max_tokens_budget, |remaining, file| {
            remaining.checked_sub(file.source.len())
        })
        .is_none()
    {
        empty.state = token_budget_exhausted();
        return empty;
    }
    let result = detect::matches(inputs, thresholds, remaining_work)
        .and_then(|groups| groups::finalize(groups, inputs, thresholds, remaining_work));
    match result {
        Ok(clones) => clones,
        Err(Exhausted) => {
            empty.state = AnalysisState::Incomplete("Clone match work budget exhausted".into());
            empty
        }
    }
}

pub(super) fn token_budget_exhausted() -> AnalysisState {
    AnalysisState::Incomplete("Clone token budget exhausted".into())
}

#[derive(Debug)]
struct Exhausted;

fn spend(remaining: &mut usize, cost: usize) -> Result<(), Exhausted> {
    if let Some(left) = remaining.checked_sub(cost) {
        *remaining = left;
        Ok(())
    } else {
        *remaining = 0;
        Err(Exhausted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Member {
    file: usize,
    start: usize,
}

#[derive(Debug)]
struct Group {
    length: usize,
    members: Vec<Member>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slop::lexer::{Language, lex};

    fn source(code: &str) -> Source {
        Source::from_tokens(&lex(code, Language::Node).tokens, Vec::new())
    }

    fn detect(files: &[(&str, &Source)], config: &SlopThresholds) -> Clones {
        let inputs: Vec<_> = files
            .iter()
            .map(|(name, source)| Input {
                path: Path::new(name),
                source,
            })
            .collect();
        let mut budget = config.max_match_work_budget;
        find(&inputs, config, &mut budget)
    }

    #[test]
    fn cloning_distinguishes_token_and_work_budget_exhaustion() {
        let code = source("let a = 1;\nlet b = 2;\nlet c = 3;");
        let inputs = ["a.ts", "b.ts"].map(|name| Input {
            path: Path::new(name),
            source: &code,
        });
        let mut thresholds = SlopThresholds {
            min_clone_tokens: code.len(),
            max_tokens_budget: code.len() * 2 - 1,
            ..SlopThresholds::default()
        };
        let mut budget = 5;

        let token_limited = find(&inputs, &thresholds, &mut budget);
        assert_eq!(
            token_limited.state,
            AnalysisState::Incomplete("Clone token budget exhausted".into())
        );
        assert_eq!(budget, 5);

        thresholds.max_tokens_budget += 1;
        let work_limited = find(&inputs, &thresholds, &mut budget);
        assert_eq!(
            work_limited.state,
            AnalysisState::Incomplete("Clone match work budget exhausted".into())
        );
        assert_eq!(budget, 0);
    }

    #[test]
    fn exact_and_renamed_content_share_one_maximal_group() {
        let template = |name: &str, number| {
            format!(
                "function {name}() {{\n{}\nreturn x;\n}}",
                format!("  let x = {number}; x += {number};\n").repeat(12)
            )
        };
        let original = source(&template("first", 12));
        let exact = source(&template("first", 12));
        let renamed = source(&template("second", 42).replace(" x", " y"));
        let clones = detect(
            &[("a.ts", &original), ("b.ts", &exact), ("c.ts", &renamed)],
            &SlopThresholds::default(),
        );
        assert_eq!(clones.state, AnalysisState::Complete);
        let full = &clones.groups[0];
        assert_eq!(full.id, "clone-group-1");
        assert_eq!(full.token_count, original.len());
        assert_eq!(full.members.len(), 3);
        assert_eq!(clones.groups.len(), 1);
        assert_eq!(clones.duplicated_lines, [16, 16, 16]);
    }

    #[test]
    fn a_single_short_repetitive_run_does_not_self_overlap() {
        let repetitive = source(&"let value = 42;\n".repeat(30));
        let report = detect(&[("single.ts", &repetitive)], &SlopThresholds::default());
        assert_eq!(report.state, AnalysisState::Complete);
        assert!(report.groups.is_empty());
        assert_eq!(report.duplicated_lines, [0]);
    }

    #[test]
    fn disjoint_repeats_in_one_file_are_detected() {
        let fragment = format!(
            "function run() {{\n{}return value;\n}}\n",
            "let value = 42;\n".repeat(23)
        );
        let repeated = source(&format!(
            "{fragment}export const separator = <Thing />;\n{fragment}"
        ));
        let report = detect(&[("double.ts", &repeated)], &SlopThresholds::default());
        assert_eq!(report.state, AnalysisState::Complete);
        assert_eq!(report.groups.len(), 1);
        let members = &report.groups[0].members;
        assert_eq!(members.len(), 2);
        assert!(members[0].end_line < members[1].start_line);
        assert_eq!(report.duplicated_lines, [52]);
    }

    #[test]
    fn prunes_overlapping_occurrences_in_cross_file_groups() {
        let source = source(&"let value = 42;\n".repeat(45));
        let inputs = ["a.ts", "b.ts"].map(|name| Input {
            path: Path::new(name),
            source: &source,
        });
        let groups = vec![Group {
            length: 100,
            members: vec![
                Member { file: 0, start: 99 },
                Member { file: 0, start: 10 },
                Member {
                    file: 0,
                    start: 110,
                },
                Member { file: 1, start: 0 },
            ],
        }];
        let thresholds = SlopThresholds::default();
        let mut budget = thresholds.max_match_work_budget;
        let result = groups::finalize(groups, &inputs, &thresholds, &mut budget);
        let Ok(result) = result else {
            panic!("Clone work budget was exhausted")
        };
        assert_eq!(result.groups.len(), 1);
        assert_eq!(
            result.groups[0]
                .members
                .iter()
                .map(|member| member.start_line)
                .collect::<Vec<_>>(),
            [3, 23, 1]
        );
        assert_eq!(result.duplicated_lines, [40, 20]);
    }

    #[test]
    fn minimum_and_file_boundaries_are_enforced() {
        let short = source(&"foo(foo + 1);\n".repeat(9));
        assert!(short.len() < 100);
        assert!(
            detect(
                &[("a.ts", &short), ("b.ts", &short), ("c.ts", &short)],
                &SlopThresholds::default()
            )
            .groups
            .is_empty()
        );
    }

    #[test]
    fn budget_exhaustion_reports_incomplete() {
        let code = source(&"foo(foo + 1);\n".repeat(30));
        for thresholds in [
            SlopThresholds {
                max_match_work_budget: 1,
                ..Default::default()
            },
            SlopThresholds {
                max_tokens_budget: 1,
                ..Default::default()
            },
        ] {
            let clones = detect(&[("a.ts", &code), ("b.ts", &code)], &thresholds);
            assert!(matches!(clones.state, AnalysisState::Incomplete(_)));
            assert!(clones.groups.is_empty());
        }
    }
}
